//! Material presets and the fit calibration that measures how holes and pegs come out on a
//! particular printer with a particular filament.
//!
//! The Elegoo Centauri family (Centauri, Centauri 2, Centauri Carbon, Centauri Carbon 2) all have
//! a 256 x 256 x 256 mm build volume, a 0.4 mm hardened-steel nozzle and an enclosure (from Elegoo
//! Slicer's own printer profiles); they are in `print::PRINTERS` with the other bed presets.

use crate::print::{self, Printer};
use serde::{Deserialize, Serialize};

pub const DEFAULT_MATERIAL: &str = "pla";

pub struct Material {
    pub id: &'static str,
    pub name: &'static str,
    /// Steepest overhang without support, from vertical (degrees).
    pub overhang_deg: f32,
    /// Longest bridge without support (mm).
    pub bridge_max: f32,
    /// Thinnest reliable wall, in nozzle widths.
    pub walls: f32,
    /// Abrasive filament: needs a hardened nozzle.
    pub abrasive: bool,
    /// Warps in open air: an enclosed printer is recommended.
    pub warps: bool,
    /// Strain a snap-fit arm can take again and again without cracking (fraction).
    pub snap_strain: f32,
}

pub const MATERIALS: [Material; 7] = [
    Material { id: "pla", name: "PLA", overhang_deg: 45.0, bridge_max: 10.0, walls: 2.0, abrasive: false, warps: false, snap_strain: 0.015 },
    Material { id: "petg", name: "PETG", overhang_deg: 45.0, bridge_max: 8.0, walls: 2.0, abrasive: false, warps: false, snap_strain: 0.03 },
    Material { id: "abs", name: "ABS", overhang_deg: 45.0, bridge_max: 8.0, walls: 2.0, abrasive: false, warps: true, snap_strain: 0.025 },
    Material { id: "asa", name: "ASA", overhang_deg: 45.0, bridge_max: 8.0, walls: 2.0, abrasive: false, warps: true, snap_strain: 0.025 },
    Material { id: "tpu", name: "TPU (flexible)", overhang_deg: 35.0, bridge_max: 4.0, walls: 3.0, abrasive: false, warps: false, snap_strain: 0.15 },
    Material { id: "pet_cf", name: "PET-CF (carbon fibre)", overhang_deg: 45.0, bridge_max: 10.0, walls: 2.5, abrasive: true, warps: false, snap_strain: 0.012 },
    Material { id: "pa_cf", name: "PA-CF (nylon carbon fibre)", overhang_deg: 45.0, bridge_max: 8.0, walls: 2.5, abrasive: true, warps: true, snap_strain: 0.02 },
];

pub fn material(id: &str) -> &'static Material {
    MATERIALS.iter().find(|m| m.id == id).unwrap_or(&MATERIALS[0])
}

/// What the checks hold a design to: from the printer (nozzle) and the material.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    pub overhang_deg: f32,
    pub bridge_max: f32,
    pub min_wall: f32,
}

pub fn limits(printer: Option<&Printer>, material_id: &str) -> Limits {
    let m = material(material_id);
    let nozzle = printer.map_or(0.4, |p| p.nozzle);
    Limits { overhang_deg: m.overhang_deg, bridge_max: m.bridge_max, min_wall: ((nozzle * m.walls) * 100.0).round() / 100.0 }
}

/// Whether the printer can run the material well: (ok, message).
pub fn notes(printer: Option<&Printer>, material_id: &str) -> Vec<(bool, String)> {
    let mut out = vec![];
    let m = material(material_id);
    if m.abrasive {
        match printer {
            Some(p) if p.hardened => out.push((true, format!("{} has a hardened-steel nozzle, so {} is fine", p.name, m.name))),
            Some(p) => out.push((false, format!("{} is abrasive and wears out the brass nozzle of the {}; use a hardened nozzle", m.name, p.name))),
            None => out.push((false, format!("{} is abrasive: it needs a hardened-steel nozzle", m.name))),
        }
    }
    if m.warps {
        match printer {
            Some(p) if p.enclosed => out.push((true, format!("The {} is enclosed, which keeps {} from warping; keep the lid and door shut", p.name, m.name))),
            _ => out.push((false, format!("{} warps in open air: an enclosed printer is recommended", m.name))),
        }
    }
    out
}

/// How holes and pegs print on one printer with one material, measured with the fit coupon.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fit {
    /// Added to the diameter of screw holes so that they come out at their true size (mm).
    pub hole_offset: f32,
    /// Gap between a printed peg and hole that gives a press fit (mm on the diameter).
    pub press: f32,
    /// Gap that gives a free sliding fit (mm on the diameter).
    pub slide: f32,
}

/// Fits used before the coupon is printed: typical for a 0.4 mm nozzle.
pub const DEFAULT_FIT: Fit = Fit { hole_offset: 0.0, press: 0.1, slide: 0.3 };

impl Default for Fit {
    fn default() -> Self {
        DEFAULT_FIT
    }
}

/// The key a fit is stored under in the settings: printer name and material.
pub fn fit_key(printer: &str, material_id: &str) -> String {
    format!("{}/{}", if printer.is_empty() { "any printer" } else { printer }, material_id)
}

/// The coupon's top row: holes for an M3 screw, designed at these diameters.
pub const SCREW_HOLES: [f32; 6] = [3.0, 3.1, 3.2, 3.3, 3.4, 3.5];
/// The coupon's bottom row: 5 mm holes with these gaps, for the coupon's 5 mm peg.
pub const PEG_GAPS: [f32; 6] = [-0.1, 0.0, 0.1, 0.2, 0.3, 0.4];
pub const PEG_D: f32 = 5.0;

/// Works out the fit from what you found on the printed coupon (hole numbers 1-6, as embossed):
/// the smallest top-row hole an M3 screw goes through, the bottom-row hole the peg presses into,
/// and the first one it slides in freely.
pub fn fit_from_coupon(screw_hole: usize, press_hole: usize, slide_hole: usize) -> Result<Fit, String> {
    let pick = |n: usize, what: &str| if (1..=6).contains(&n) { Ok(n - 1) } else { Err(format!("{what}: choose a hole from 1 to 6")) };
    let (a, b, c) = (pick(screw_hole, "screw")?, pick(press_hole, "press fit")?, pick(slide_hole, "sliding fit")?);
    if c < b {
        return Err("the sliding-fit hole must be the same as or after the press-fit hole".into());
    }
    let r = |v: f32| (v * 100.0).round() / 100.0;
    // a 3.0 mm screw just passes a hole that prints at about 3.0 mm, so whatever the design
    // needed above 3.0 is what the printer takes off a hole's diameter
    Ok(Fit { hole_offset: r(SCREW_HOLES[a] - 3.0), press: r(PEG_GAPS[b]), slide: r(PEG_GAPS[c]) })
}

/// Sets a generator's clearance numbers from the measured fit. Returns true when anything changed.
pub fn apply_fit(gen: crate::generators::GenKind, params: &mut [f32], fit: Fit) -> bool {
    use crate::generators::GenKind;
    let key = |k: &str| gen.params().iter().position(|p| p.key == k);
    let want: Vec<(usize, f32)> = match gen {
        // a hinge pin turns inside its knuckle: a sliding fit plus room for the layers' sag
        GenKind::Hinge => key("clearance").map(|i| (i, fit.slide + 0.2)).into_iter().collect(),
        GenKind::Nut | GenKind::LidBox => key("clearance").map(|i| (i, fit.slide)).into_iter().collect(),
        GenKind::InsertBoss | GenKind::NutPocket | GenKind::TeardropHole => key("hole_offset").map(|i| (i, fit.hole_offset)).into_iter().collect(),
        _ => vec![],
    };
    let mut changed = false;
    for (i, v) in want {
        let d = &gen.params()[i];
        let v = (v.clamp(d.min, d.max) * 100.0).round() / 100.0;
        if let Some(p) = params.get_mut(i) {
            if (*p - v).abs() > 1e-4 {
                *p = v;
                changed = true;
            }
        }
    }
    changed
}

/// Metric screw sizes for the print-ready parts and bolted joints.
#[derive(Clone, Copy, Debug)]
pub struct Metric {
    pub d: f32,
    /// Hex nut (ISO 4032): across flats and height.
    pub nut_s: f32,
    pub nut_m: f32,
    /// Flat washer (ISO 7089): outside diameter and thickness.
    pub washer_d: f32,
    pub washer_h: f32,
    /// Clearance hole for the screw.
    pub clearance: f32,
    /// Hole for a brass heat-set insert in a 3D print, and the insert length.
    pub insert_d: f32,
    pub insert_l: f32,
}

const fn mt(d: f32, nut_s: f32, nut_m: f32, washer_d: f32, washer_h: f32, clearance: f32, insert_d: f32, insert_l: f32) -> Metric {
    Metric { d, nut_s, nut_m, washer_d, washer_h, clearance, insert_d, insert_l }
}

pub const METRIC: [Metric; 7] = [
    mt(2.0, 4.0, 1.6, 5.0, 0.3, 2.2, 3.2, 3.0),
    mt(2.5, 5.0, 2.0, 6.0, 0.5, 2.7, 3.6, 4.0),
    mt(3.0, 5.5, 2.4, 7.0, 0.5, 3.2, 4.0, 5.7),
    mt(4.0, 7.0, 3.2, 9.0, 0.8, 4.3, 5.6, 8.1),
    mt(5.0, 8.0, 4.7, 10.0, 1.0, 5.3, 6.4, 9.5),
    mt(6.0, 10.0, 5.2, 12.0, 1.6, 6.4, 8.0, 12.7),
    mt(8.0, 13.0, 6.8, 16.0, 1.6, 8.4, 9.6, 12.7),
];

/// The metric screw of diameter `d` (M3 = 3.0).
pub fn metric(d: f32) -> Option<Metric> {
    METRIC.iter().copied().find(|m| (m.d - d).abs() < 0.01)
}

/// The printer's name, or "No printer".
pub fn printer_label(name: &str) -> String {
    print::printer(name).map_or_else(|| "No printer".into(), |p| p.name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centauri_runs_carbon_fibre_and_a_generic_printer_warns() {
        let cc = print::printer("Elegoo Centauri Carbon").expect("preset");
        assert_eq!(cc.bed, [256.0; 3]);
        let l = limits(Some(cc), "pa_cf");
        assert!((l.min_wall - 1.0).abs() < 1e-6, "2.5 nozzle widths of 0.4 mm");
        assert_eq!(l.bridge_max, 8.0);
        assert!(notes(Some(cc), "pa_cf").iter().all(|n| n.0));
        let ender = print::printer("Creality Ender 3 / V2 / V3").unwrap();
        let n = notes(Some(ender), "pa_cf");
        assert!(n.iter().any(|(ok, m)| !ok && m.contains("hardened")), "{n:?}");
        assert!(n.iter().any(|(ok, m)| !ok && m.contains("enclosed")), "{n:?}");
        assert!(notes(None, "pla").is_empty());
    }

    #[test]
    fn coupon_results_become_offsets() {
        let f = fit_from_coupon(3, 2, 4).unwrap();
        assert!((f.hole_offset - 0.2).abs() < 1e-6, "{f:?}");
        assert!((f.press - 0.0).abs() < 1e-6 && (f.slide - 0.2).abs() < 1e-6, "{f:?}");
        assert_eq!(fit_from_coupon(1, 1, 1).unwrap().hole_offset, 0.0);
        assert!(fit_from_coupon(0, 1, 1).is_err());
        assert!(fit_from_coupon(1, 4, 2).is_err(), "sliding fit tighter than the press fit");
    }

    #[test]
    fn fits_set_generator_clearances() {
        use crate::generators::GenKind;
        let fit = Fit { hole_offset: 0.2, press: 0.05, slide: 0.25 };
        let mut p = GenKind::Hinge.defaults();
        assert!(apply_fit(GenKind::Hinge, &mut p, fit));
        let i = GenKind::Hinge.params().iter().position(|d| d.key == "clearance").unwrap();
        assert!((p[i] - 0.45).abs() < 1e-5);
        assert!(!apply_fit(GenKind::Hinge, &mut p, fit), "already set");
        let mut g = GenKind::Gear.defaults();
        assert!(!apply_fit(GenKind::Gear, &mut g, fit));
    }
}
