//! Print history: one entry per print started from TinkerRust (date, design, plate, file, the
//! slicer's estimate, how it ended, camera snapshots), kept next to the settings in
//! `%APPDATA%\TinkerRust\print_history.json`.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    /// Seconds since 1970 (UTC) when the print was started.
    pub when: u64,
    /// The design's file name without extension ("design" when unsaved).
    pub design: String,
    /// Plate number, from 1 (0 = not from a plate).
    pub plate: usize,
    /// The file name on the printer.
    pub file: String,
    /// The slicer's time (s) and filament (g).
    pub estimate_s: f64,
    pub grams: f64,
    /// "printing", "finished", "failed", "stopped" or "not started".
    pub result: String,
    /// When it ended (0 = not yet).
    pub ended: u64,
    /// Camera snapshots taken during it (full paths).
    pub snapshots: Vec<String>,
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn path() -> PathBuf {
    crate::settings::path().with_file_name("print_history.json")
}

/// Where camera snapshots for a design go.
pub fn snapshot_dir(design: &str) -> PathBuf {
    let safe: String = design.chars().map(|c| if c.is_alphanumeric() || c == ' ' || c == '-' || c == '_' { c } else { '_' }).collect();
    crate::settings::path().with_file_name("snapshots").join(if safe.trim().is_empty() { "design".into() } else { safe })
}

pub fn load() -> Vec<Entry> {
    std::fs::read_to_string(path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

pub fn save(list: &[Entry]) -> Result<(), String> {
    let p = path();
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("could not create {}: {e}", d.display()))?;
    }
    let text = serde_json::to_string_pretty(list).map_err(|e| e.to_string())?;
    std::fs::write(&p, text.as_bytes()).map_err(|e| format!("could not save the print history: {e}"))
}

pub fn add(e: Entry) -> Result<(), String> {
    let mut list = load();
    list.push(e);
    save(&list)
}

/// Marks the newest unfinished print of `file` (or the newest unfinished one, when `file` is
/// empty) with how it ended. Returns false when there was none.
pub fn finish(list: &mut [Entry], file: &str, result: &str) -> bool {
    let hit = list.iter_mut().rev().find(|e| e.result == "printing" && (file.is_empty() || e.file == file || file.ends_with(&e.file)));
    match hit {
        Some(e) => {
            e.result = result.to_string();
            e.ended = now();
            true
        }
        None => false,
    }
}

/// Attaches a snapshot to the newest print of `design` (started in the last two days).
pub fn attach(list: &mut [Entry], design: &str, snapshot: &str) -> bool {
    let since = now().saturating_sub(2 * 86_400);
    match list.iter_mut().rev().find(|e| e.design == design && e.when >= since) {
        Some(e) => {
            e.snapshots.push(snapshot.to_string());
            true
        }
        None => false,
    }
}

/// "2026-12-08 14:05 UTC".
pub fn when_text(t: u64) -> String {
    let days = (t / 86_400) as i64;
    let secs = t % 86_400;
    // civil date from days since 1970 (Howard Hinnant's algorithm)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02} UTC", secs / 3600, secs % 3600 / 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_results() {
        assert_eq!(when_text(0), "1970-01-01 00:00 UTC");
        assert_eq!(when_text(1_796_731_800), "2026-12-08 12:10 UTC");
        let mut l = vec![
            Entry { file: "a.gcode".into(), result: "finished".into(), ..Default::default() },
            Entry { file: "a.gcode".into(), result: "printing".into(), design: "arm".into(), when: now(), ..Default::default() },
        ];
        assert!(finish(&mut l, "a.gcode", "failed"));
        assert_eq!(l[1].result, "failed");
        assert_eq!(l[0].result, "finished");
        assert!(!finish(&mut l, "a.gcode", "stopped"), "nothing left printing");
        assert!(attach(&mut l, "arm", "C:/x.jpg"));
        assert_eq!(l[1].snapshots, vec!["C:/x.jpg".to_string()]);
        assert!(!attach(&mut l, "other", "C:/y.jpg"));
    }
}
