//! Slicing with Elegoo Slicer (or OrcaSlicer, which shares its command line): find the slicer,
//! pick the printer, quality and filament profiles for the chosen printer and material, merge each
//! profile with its parents, slice a plate's 3MF in the background and read the print time,
//! filament and cost from the G-code.
//!
//! The slicer's command line does not follow a profile's `inherits` chain, so a system profile
//! passed as is loses everything it inherits (the filament density comes out as 0 and the weight
//! as 0 g). [`Profiles::flatten`] merges a profile with its parents and the merged files are
//! passed instead.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The slicer and the profiles to slice with; empty fields are picked automatically.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SlicerSettings {
    /// Full path of `elegoo-slicer.exe` or `orca-slicer.exe`.
    pub path: String,
    /// Process (quality) profile name, e.g. "0.20mm Standard @Elegoo CC 0.4 nozzle".
    pub process: String,
    /// Filament profile name, e.g. "Elegoo PLA @ECC".
    pub filament: String,
}

/// Install folders and programs looked for under `Program Files` on every drive.
const KNOWN: [(&str, &str); 2] = [("ElegooSlicer", "elegoo-slicer.exe"), ("OrcaSlicer", "orca-slicer.exe")];

/// The slicer to use: the path in the settings, or the first one installed in `Program Files`.
pub fn find(s: &SlicerSettings) -> Option<PathBuf> {
    if !s.path.trim().is_empty() {
        let p = PathBuf::from(s.path.trim());
        return p.is_file().then_some(p);
    }
    for drive in b'C'..=b'Z' {
        let root = PathBuf::from(format!("{}:\\", drive as char));
        if !root.exists() {
            continue;
        }
        for pf in ["Program Files", "Program Files (x86)"] {
            for (folder, exe) in KNOWN {
                let p = root.join(pf).join(folder).join(exe);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    None
}

/// "Elegoo Slicer" or "OrcaSlicer", from the program's name.
pub fn slicer_name(exe: &Path) -> &'static str {
    let n = exe.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if n.contains("orca") { "OrcaSlicer" } else { "Elegoo Slicer" }
}

/// What a plate is sliced for: the printer preset's name, its nozzle and the material id.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub printer: String,
    pub nozzle: f32,
    pub material: String,
}

impl Target {
    pub fn from_settings(s: &crate::settings::Settings) -> Target {
        let nozzle = crate::print::printer(&s.printer).map_or(0.4, |p| p.nozzle);
        Target { printer: s.printer.clone(), nozzle, material: s.material.clone() }
    }
}

impl Default for Target {
    fn default() -> Self {
        Target { printer: crate::print::DEFAULT_PRINTER.into(), nozzle: 0.4, material: crate::printer::DEFAULT_MATERIAL.into() }
    }
}

/// The profile folder for a TinkerRust printer: (vendor, subfolder).
pub fn vendor_folder(printer: &str) -> Option<(&'static str, &'static str)> {
    Some(match printer {
        "Elegoo Centauri Carbon" => ("Elegoo", "ECC"),
        "Elegoo Centauri Carbon 2" => ("Elegoo", "ECC2"),
        "Elegoo Centauri" => ("Elegoo", "EC"),
        "Elegoo Centauri 2" => ("Elegoo", "EC2"),
        _ => return None,
    })
}

/// Filament profile names for a TinkerRust material, best first (the subfolder is appended).
fn filament_prefixes(material: &str) -> &'static [&'static str] {
    match material {
        "petg" => &["Elegoo PETG @"],
        "abs" => &["Elegoo ABS @"],
        "asa" => &["Elegoo ASA @"],
        "tpu" => &["Elegoo TPU 95A @", "Elegoo Rapid TPU 95A @"],
        "pet_cf" => &["Elegoo PET-CF @", "Elegoo PETG-CF @"],
        "pa_cf" => &["Elegoo PAHT-CF @"],
        _ => &["Elegoo PLA @", "Elegoo PLA Basic @"],
    }
}

fn read_json(p: &Path) -> Option<Map<String, Value>> {
    let text = std::fs::read_to_string(p).ok()?;
    match serde_json::from_str::<Value>(&text).ok()? {
        Value::Object(m) => Some(m),
        _ => None,
    }
}

fn index_dir(dir: &Path, index: &mut HashMap<(String, String), PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            index_dir(&p, index);
        } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("json")) {
            if let Some(m) = read_json(&p) {
                if let (Some(t), Some(n)) = (m.get("type").and_then(Value::as_str), m.get("name").and_then(Value::as_str)) {
                    index.entry((t.to_string(), n.to_string())).or_insert(p);
                }
            }
        }
    }
}

/// The slicer's system profiles, by type ("machine", "process", "filament") and name.
pub struct Profiles {
    root: PathBuf,
    vendor: PathBuf,
    index: HashMap<(String, String), PathBuf>,
    whole_tree: bool,
}

impl Profiles {
    /// Reads the profiles of one vendor (`resources\profiles\<vendor>` next to the slicer).
    pub fn open(exe: &Path, vendor: &str) -> Result<Profiles, String> {
        let root = exe.parent().map(|d| d.join("resources").join("profiles")).ok_or("no slicer folder")?;
        Profiles::open_dir(&root, vendor)
    }

    pub fn open_dir(root: &Path, vendor: &str) -> Result<Profiles, String> {
        let vendor_dir = root.join(vendor);
        if !vendor_dir.is_dir() {
            return Err(format!("the slicer has no {vendor} profiles ({} is missing)", vendor_dir.display()));
        }
        let mut index = HashMap::new();
        index_dir(&vendor_dir, &mut index);
        Ok(Profiles { root: root.to_path_buf(), vendor: vendor_dir, index, whole_tree: false })
    }

    fn path(&mut self, ty: &str, name: &str) -> Option<PathBuf> {
        let key = (ty.to_string(), name.to_string());
        if !self.index.contains_key(&key) && !self.whole_tree {
            // a parent from another vendor folder (OrcaSlicer's shared filament library)
            self.whole_tree = true;
            let mut all = HashMap::new();
            index_dir(&self.root, &mut all);
            for (k, v) in all {
                self.index.entry(k).or_insert(v);
            }
        }
        self.index.get(&key).cloned()
    }

    /// Profiles that can be picked (`instantiation` true) in `<vendor>\<ty>\<folder>`, sorted.
    pub fn names(&self, ty: &str, folder: &str) -> Vec<String> {
        let dir = self.vendor.join(ty).join(folder);
        let mut out: Vec<String> = self
            .index
            .iter()
            .filter(|((t, _), p)| t == ty && p.parent() == Some(dir.as_path()))
            .filter(|(_, p)| read_json(p).is_some_and(|m| m.get("instantiation").and_then(Value::as_str) != Some("false")))
            .map(|((_, n), _)| n.clone())
            .collect();
        out.sort();
        out
    }

    /// A profile merged with its parents (the child's values win), with no `inherits` left.
    pub fn flatten(&mut self, ty: &str, name: &str) -> Result<Map<String, Value>, String> {
        let mut chain = vec![];
        let mut cur = name.to_string();
        while !cur.is_empty() {
            if chain.len() > 16 {
                return Err(format!("the {ty} profile '{name}' inherits in a loop"));
            }
            let p = self.path(ty, &cur).ok_or_else(|| format!("the slicer has no {ty} profile called '{cur}'"))?;
            let m = read_json(&p).ok_or_else(|| format!("could not read {}", p.display()))?;
            cur = m.get("inherits").and_then(Value::as_str).unwrap_or("").to_string();
            chain.push(m);
        }
        let mut out = Map::new();
        for m in chain.into_iter().rev() {
            out.extend(m);
        }
        out.remove("inherits");
        out.insert("name".into(), Value::String(name.into()));
        Ok(out)
    }
}

/// The three profiles a slice uses.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Choice {
    pub machine: String,
    pub process: String,
    pub filament: String,
}

/// "0.4 nozzle" for a 0.4 mm nozzle.
fn nozzle_tag(nozzle: f32) -> String {
    format!("{} nozzle", (nozzle * 100.0).round() / 100.0)
}

/// Quality profiles for the chosen printer and nozzle (for the settings picker).
pub fn processes(p: &Profiles, s: &Target) -> Vec<String> {
    let Some((_, folder)) = vendor_folder(&s.printer) else { return vec![] };
    let tag = nozzle_tag(s.nozzle);
    p.names("process", folder).into_iter().filter(|n| n.ends_with(&tag)).collect()
}

/// Filament profiles for the chosen printer (for the settings picker).
pub fn filaments(p: &Profiles, s: &Target) -> Vec<String> {
    let Some((_, folder)) = vendor_folder(&s.printer) else { return vec![] };
    p.names("filament", folder)
}

/// The printer, quality and filament profiles for the chosen printer and material.
pub fn choose(p: &Profiles, s: &Target, sl: &SlicerSettings) -> Result<Choice, String> {
    let (_, folder) = vendor_folder(&s.printer).ok_or("slicing needs one of the Elegoo Centauri printers chosen under Print > Printer (the other printers have no Elegoo Slicer profile)")?;
    let tag = nozzle_tag(s.nozzle);
    let machine = p.names("machine", folder).into_iter().find(|n| n.ends_with(&tag)).ok_or_else(|| format!("the slicer has no {} profile for a {tag}", s.printer))?;
    let procs = processes(p, s);
    let process = if procs.contains(&sl.process) {
        sl.process.clone()
    } else {
        procs.iter().find(|n| n.starts_with("0.20mm Standard")).or_else(|| procs.first()).cloned().ok_or_else(|| format!("the slicer has no quality profile for the {machine}"))?
    };
    let fils = filaments(p, s);
    let filament = if fils.contains(&sl.filament) {
        sl.filament.clone()
    } else {
        filament_prefixes(&s.material)
            .iter()
            .find_map(|pre| fils.iter().find(|n| **n == format!("{pre}{folder}")).cloned())
            .ok_or_else(|| format!("the slicer has no {} profile for the {machine}; pick one under Slicer settings", crate::printer::material(&s.material).name))?
    };
    Ok(Choice { machine, process, filament })
}

/// What the slicer worked out for a plate.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stats {
    pub seconds: f64,
    pub filament_mm: f64,
    pub filament_cm3: f64,
    pub grams: f64,
    /// In the currency of the filament profile's price.
    pub cost: f64,
    pub layers: u32,
}

/// "1d 2h 3m 4s" (any part may be missing) in seconds.
pub fn parse_duration(s: &str) -> Option<f64> {
    let mut total = 0.0;
    let mut any = false;
    for part in s.split_whitespace() {
        let (num, unit) = part.split_at(part.find(|c: char| c.is_ascii_alphabetic())?);
        let n: f64 = num.parse().ok()?;
        total += n * match unit {
            "d" => 86400.0,
            "h" => 3600.0,
            "m" => 60.0,
            "s" => 1.0,
            _ => return None,
        };
        any = true;
    }
    any.then_some(total)
}

/// "17m 15s", "1h 03m", "2d 4h".
pub fn format_duration(secs: f64) -> String {
    let s = secs.max(0.0).round() as u64;
    let (d, h, m) = (s / 86400, s % 86400 / 3600, s % 3600 / 60);
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m:02}m")
    } else {
        format!("{m}m {:02}s", s % 60)
    }
}

/// Reads the estimates the slicer writes as G-code comments.
pub fn parse_stats(gcode: &str) -> Stats {
    let mut st = Stats::default();
    for line in gcode.lines() {
        let Some(c) = line.strip_prefix(';') else { continue };
        let Some((k, v)) = c.split_once('=') else {
            if let Some(n) = c.trim().strip_prefix("total layer number:") {
                st.layers = n.trim().parse().unwrap_or(st.layers);
            }
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        // multi-filament plates list one value per filament: add them up
        let sum = || v.split(',').filter_map(|x| x.trim().parse::<f64>().ok()).sum::<f64>();
        match k {
            "estimated printing time (normal mode)" => st.seconds = parse_duration(v).unwrap_or(st.seconds),
            "filament used [mm]" => st.filament_mm = sum(),
            "filament used [cm3]" => st.filament_cm3 = sum(),
            "total filament used [g]" => st.grams = sum(),
            "filament used [g]" if st.grams == 0.0 => st.grams = sum(),
            "total filament cost" => st.cost = sum(),
            "filament cost" if st.cost == 0.0 => st.cost = sum(),
            "total layers count" => st.layers = v.parse().unwrap_or(st.layers),
            _ => {}
        }
    }
    st
}

/// A plate to slice.
#[derive(Clone, Debug)]
pub struct Job {
    pub exe: PathBuf,
    /// The plate as a 3MF, parts already where they print.
    pub model: PathBuf,
    /// Where the merged profiles, the log and the G-code go (old G-code there is removed).
    pub out_dir: PathBuf,
    pub print: Target,
    pub slicer: SlicerSettings,
}

/// A sliced plate.
#[derive(Clone, Debug)]
pub struct Sliced {
    pub gcode: PathBuf,
    pub stats: Stats,
    pub profiles: Choice,
    pub slicer: &'static str,
    /// How long slicing took (s).
    pub took: f64,
}

const SLICE_TIMEOUT: Duration = Duration::from_secs(20 * 60);

/// Slices one plate with the slicer's command line. Blocks until it finishes (about 30–90 s);
/// setting `cancel` stops the slicer.
pub fn slice(job: &Job, cancel: &AtomicBool) -> Result<Sliced, String> {
    let start = Instant::now();
    let (vendor, _) = vendor_folder(&job.print.printer).ok_or("slicing needs one of the Elegoo Centauri printers chosen under Print > Printer")?;
    let mut prof = Profiles::open(&job.exe, vendor)?;
    let choice = choose(&prof, &job.print, &job.slicer)?;
    let pdir = job.out_dir.join("profiles");
    std::fs::create_dir_all(&pdir).map_err(|e| format!("could not create {}: {e}", pdir.display()))?;
    if let Ok(rd) = std::fs::read_dir(&job.out_dir) {
        for e in rd.flatten() {
            if e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("gcode")) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let mut files = vec![];
    for (ty, name) in [("machine", &choice.machine), ("process", &choice.process), ("filament", &choice.filament)] {
        let m = prof.flatten(ty, name)?;
        let p = pdir.join(format!("{ty}.json"));
        let text = serde_json::to_string_pretty(&Value::Object(m)).map_err(|e| e.to_string())?;
        std::fs::write(&p, text.as_bytes()).map_err(|e| format!("could not write {}: {e}", p.display()))?;
        files.push(p);
    }
    let log = job.out_dir.join("slicer log.txt");
    let out = std::fs::File::create(&log).map_err(|e| format!("could not write {}: {e}", log.display()))?;
    let err = out.try_clone().map_err(|e| e.to_string())?;
    let mut cmd = std::process::Command::new(&job.exe);
    cmd.arg("--slice")
        .arg("0")
        .arg("--arrange")
        .arg("0")
        .arg("--load-settings")
        .arg(format!("{};{}", files[0].display(), files[1].display()))
        .arg("--load-filaments")
        .arg(&files[2])
        .arg("--outputdir")
        .arg(&job.out_dir)
        .arg(&job.model)
        .stdin(std::process::Stdio::null())
        .stdout(out)
        .stderr(err);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn().map_err(|e| format!("could not start {}: {e}", job.exe.display()))?;
    loop {
        if child.try_wait().map_err(|e| e.to_string())?.is_some() {
            break;
        }
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("slicing cancelled".into());
        }
        if start.elapsed() > SLICE_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("the slicer took longer than {} minutes and was stopped", SLICE_TIMEOUT.as_secs() / 60));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    // the exit code is not reliable: the G-code appearing is what counts
    let gcode = std::fs::read_dir(&job.out_dir)
        .ok()
        .and_then(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("gcode"))).max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok()));
    let Some(gcode) = gcode else {
        return Err(failure_reason(&std::fs::read_to_string(&log).unwrap_or_default()).unwrap_or_else(|| format!("the slicer wrote no G-code; see {}", log.display())));
    };
    let text = std::fs::read_to_string(&gcode).map_err(|e| format!("could not read {}: {e}", gcode.display()))?;
    Ok(Sliced { gcode, stats: parse_stats(&text), profiles: choice, slicer: slicer_name(&job.exe), took: start.elapsed().as_secs_f64() })
}

/// The slicer's own explanation, from its log.
pub fn failure_reason(log: &str) -> Option<String> {
    let errors: Vec<&str> = log.lines().filter(|l| l.contains("[error]") || l.contains("found slicing or export error")).collect();
    let line = errors.iter().rev().find(|l| !l.contains("found slicing or export error")).or(errors.last())?;
    let msg = line.rsplit("]").next().unwrap_or(line).trim();
    Some(format!("the slicer failed: {msg}"))
}

/// Opens a file in the slicer's window (the slicer keeps running on its own).
pub fn open_in_slicer(exe: &Path, file: &Path) -> Result<(), String> {
    std::process::Command::new(exe).arg(file).spawn().map(|_| ()).map_err(|e| format!("could not start {}: {e}", exe.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_estimates_from_gcode() {
        let g = "; HEADER_BLOCK_START\n; total layer number: 65\n; HEADER_BLOCK_END\nG1 X1\n; filament used [mm] = 2842.75\n; filament used [cm3] = 6.84\n; filament used [g] = 8.55\n; filament cost = 0.17\n; total filament used [g] = 8.55\n; total filament cost = 0.17\n; total layers count = 65\n; estimated printing time (normal mode) = 1h 17m 15s\n";
        let s = parse_stats(g);
        assert_eq!(s.layers, 65);
        assert!((s.seconds - 4635.0).abs() < 1e-9, "{s:?}");
        assert!((s.grams - 8.55).abs() < 1e-9 && (s.cost - 0.17).abs() < 1e-9 && (s.filament_mm - 2842.75).abs() < 1e-9, "{s:?}");
        assert_eq!(parse_duration("2d 3s"), Some(172803.0));
        assert_eq!(parse_duration("soon"), None);
        assert_eq!(format_duration(1035.0), "17m 15s");
        assert_eq!(format_duration(4635.0), "1h 17m");
        assert_eq!(parse_stats("; filament used [g] = 1.5, 2.5\n").grams, 4.0);
    }

    fn write(p: &Path, v: Value) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, v.to_string()).unwrap();
    }

    #[test]
    fn flattens_profiles_and_picks_them_for_the_printer() {
        let root = std::env::temp_dir().join(format!("ff_slicer_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let e = root.join("Elegoo");
        write(&e.join("filament/fdm_filament_common.json"), serde_json::json!({"type": "filament", "name": "fdm_filament_common", "instantiation": "false", "filament_density": ["0"], "filament_cost": ["0"], "a": "common"}));
        write(&e.join("filament/fdm_filament_pla.json"), serde_json::json!({"type": "filament", "name": "fdm_filament_pla", "inherits": "fdm_filament_common", "instantiation": "false", "filament_density": ["1.24"]}));
        write(&e.join("filament/ECC/Elegoo PLA @ECC.json"), serde_json::json!({"type": "filament", "name": "Elegoo PLA @ECC", "inherits": "fdm_filament_pla", "instantiation": "true", "filament_cost": ["20"]}));
        write(&e.join("filament/ECC/Elegoo PETG @ECC.json"), serde_json::json!({"type": "filament", "name": "Elegoo PETG @ECC", "instantiation": "true"}));
        write(&e.join("machine/ECC/Elegoo Centauri Carbon 0.4 nozzle.json"), serde_json::json!({"type": "machine", "name": "Elegoo Centauri Carbon 0.4 nozzle", "instantiation": "true"}));
        write(&e.join("machine/ECC/Elegoo Centauri Carbon 0.6 nozzle.json"), serde_json::json!({"type": "machine", "name": "Elegoo Centauri Carbon 0.6 nozzle", "instantiation": "true"}));
        write(&e.join("process/ECC/0.12mm Fine @Elegoo CC 0.4 nozzle.json"), serde_json::json!({"type": "process", "name": "0.12mm Fine @Elegoo CC 0.4 nozzle", "instantiation": "true"}));
        write(&e.join("process/ECC/0.20mm Standard @Elegoo CC 0.4 nozzle.json"), serde_json::json!({"type": "process", "name": "0.20mm Standard @Elegoo CC 0.4 nozzle", "instantiation": "true"}));
        // a parent in another vendor's folder is found too
        write(&root.join("Shared/filament/fdm_x.json"), serde_json::json!({"type": "filament", "name": "fdm_x", "b": "shared"}));
        write(&e.join("filament/ECC/Odd @ECC.json"), serde_json::json!({"type": "filament", "name": "Odd @ECC", "inherits": "fdm_x", "instantiation": "true"}));

        let mut p = Profiles::open_dir(&root, "Elegoo").unwrap();
        let f = p.flatten("filament", "Elegoo PLA @ECC").unwrap();
        assert_eq!(f["filament_density"], serde_json::json!(["1.24"]), "the parent's value");
        assert_eq!(f["filament_cost"], serde_json::json!(["20"]), "the child's value wins");
        assert_eq!(f["a"], "common");
        assert!(!f.contains_key("inherits"));
        assert_eq!(p.flatten("filament", "Odd @ECC").unwrap()["b"], "shared");
        assert!(p.flatten("filament", "Nope").is_err());

        let mut s = Target::default();
        let c = choose(&p, &s, &SlicerSettings::default()).unwrap();
        assert_eq!(c, Choice { machine: "Elegoo Centauri Carbon 0.4 nozzle".into(), process: "0.20mm Standard @Elegoo CC 0.4 nozzle".into(), filament: "Elegoo PLA @ECC".into() });
        s.material = "petg".into();
        let picked = SlicerSettings { process: "0.12mm Fine @Elegoo CC 0.4 nozzle".into(), ..Default::default() };
        let c = choose(&p, &s, &picked).unwrap();
        assert_eq!((c.process.as_str(), c.filament.as_str()), ("0.12mm Fine @Elegoo CC 0.4 nozzle", "Elegoo PETG @ECC"));
        s.material = "tpu".into();
        assert!(choose(&p, &s, &SlicerSettings::default()).unwrap_err().contains("TPU"));
        s.printer = "Prusa MINI".into();
        assert!(choose(&p, &s, &SlicerSettings::default()).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn explains_a_failed_slice() {
        let log = "[info] start\n[error] Slic3r::CLI: object Cube is outside the plate\n[error] found slicing or export error for partplate 1\n";
        assert_eq!(failure_reason(log).unwrap(), "the slicer failed: Slic3r::CLI: object Cube is outside the plate");
        assert!(failure_reason("[info] ok").is_none());
    }

    /// Slices a cube with the real slicer (`TR_TEST_SLICER=1`; about a minute).
    #[test]
    #[ignore]
    fn slices_with_the_installed_slicer() {
        if std::env::var("TR_TEST_SLICER").is_err() {
            return;
        }
        let exe = find(&SlicerSettings::default()).expect("no slicer installed");
        let dir = std::env::temp_dir().join("tr_slice_live");
        let _ = std::fs::create_dir_all(&dir);
        // a 20 mm cube in the middle of the 256 mm bed
        let mut cube = crate::print::Part { id: 1, name: "Cube".into(), tris: vec![], colors: vec![] };
        let (mn, mx) = (glam::Vec3::new(118.0, 118.0, 0.0), glam::Vec3::new(138.0, 138.0, 20.0));
        let p = |i: usize| glam::Vec3::new(if i & 1 == 0 { mn.x } else { mx.x }, if i & 2 == 0 { mn.y } else { mx.y }, if i & 4 == 0 { mn.z } else { mx.z });
        for (a, b, c, d) in [(0, 2, 3, 1), (4, 5, 7, 6), (0, 1, 5, 4), (2, 6, 7, 3), (0, 4, 6, 2), (1, 3, 7, 5)] {
            cube.tris.push([p(a), p(b), p(c)]);
            cube.tris.push([p(a), p(c), p(d)]);
        }
        cube.colors = vec![[0.5; 3]; 12];
        let model = dir.join("cube.3mf");
        std::fs::write(&model, crate::print::three_mf_bytes(&[cube]).unwrap().0).unwrap();
        let r = slice(&Job { exe, model, out_dir: dir, print: Target::default(), slicer: SlicerSettings::default() }, &AtomicBool::new(false)).unwrap();
        assert!(r.stats.grams > 1.0 && r.stats.seconds > 60.0, "{:?}", r.stats);
    }
}
