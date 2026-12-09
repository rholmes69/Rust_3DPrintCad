//! Starter designs for File > New from template.

use crate::generators::GenKind;
use crate::scene::{Document, PrimKind, Shape, PALETTE};
use glam::Vec3;

pub struct Template {
    pub name: &'static str,
    pub about: &'static str,
    pub build: fn() -> Document,
}

pub const TEMPLATES: &[Template] = &[
    Template { name: "Keychain tag", about: "Rounded tag with a ring hole and raised name", build: keychain },
    Template { name: "Phone stand", about: "Base, tilted back rest and a front lip", build: phone_stand },
    Template { name: "Cable clip", about: "Screw-down clip that holds a 10 mm cable", build: cable_clip },
    Template { name: "Box with lid", about: "Hollow box and a lid with a snug lip", build: lid_box },
    Template { name: "Gear pair", about: "20- and 10-tooth gears that mesh (2:1)", build: gear_pair },
    Template { name: "Fit calibration coupon", about: "M3 screw holes and 5 mm peg holes at stepped clearances; enter the results under Print > Fit calibration", build: fit_coupon },
];

fn prim(doc: &mut Document, kind: PrimKind, hole: bool, name: &str, size: [f32; 3], pos: [f32; 3], rot: [f32; 3], color: [f32; 3]) -> u64 {
    let d = PALETTE
        .iter()
        .find(|d| d.kind == kind && d.hole == hole)
        .or_else(|| PALETTE.iter().find(|d| d.kind == kind))
        .expect("palette entry");
    let id = doc.alloc_id();
    let mut s = Shape::new_prim(id, d);
    s.hole = hole;
    s.name = name.into();
    s.size = Vec3::from(size);
    s.pos = Vec3::from(pos);
    s.rot = Vec3::from(rot);
    if !hole {
        s.color = color;
    }
    s.invalidate();
    s.ensure_mesh();
    doc.shapes.push(s);
    id
}

fn gen(doc: &mut Document, g: GenKind, params: &[f32], name: &str, pos: [f32; 3], rot_z: f32) -> u64 {
    let id = doc.alloc_id();
    let mut s = Shape::new_gen(id, g, params.to_vec()).expect("template generator");
    s.name = name.into();
    s.pos = Vec3::from(pos);
    s.rot = Vec3::new(0.0, 0.0, rot_z);
    doc.shapes.push(s);
    id
}

fn group(doc: &mut Document, ids: &[u64], name: &str) {
    if let Some(g) = doc.group(ids) {
        if let Some(s) = doc.find_mut(g) {
            s.name = name.into();
        }
    }
}

fn keychain() -> Document {
    let mut d = Document::default();
    let plate = gen(&mut d, GenKind::RoundedBox, &[50.0, 25.0, 3.0, 1.4, 4.0], "Plate", [0.0, 0.0, 0.0], 0.0);
    let ring = prim(&mut d, PrimKind::Cylinder, true, "Ring hole", [5.0, 5.0, 5.0], [-19.0, 0.0, -1.0], [0.0; 3], [0.0; 3]);
    group(&mut d, &[plate, ring], "Tag");
    let id = d.alloc_id();
    if let Ok(mut t) = Shape::new_text(id, "NAME", crate::outline::DEFAULT_FONT, 9.0, 1.5) {
        t.name = "Name".into();
        t.pos = Vec3::new(4.0, 0.0, 3.0);
        t.color = [0.95, 0.95, 0.95];
        d.shapes.push(t);
    }
    d
}

fn phone_stand() -> Document {
    let mut d = Document::default();
    let c = [0.20, 0.35, 0.80];
    let base = prim(&mut d, PrimKind::Box, false, "Base", [80.0, 70.0, 5.0], [0.0, 0.0, 0.0], [0.0; 3], c);
    let lip = prim(&mut d, PrimKind::Box, false, "Front lip", [80.0, 6.0, 14.0], [0.0, -32.0, 0.0], [0.0; 3], c);
    let back = prim(&mut d, PrimKind::Box, false, "Back rest", [80.0, 6.0, 90.0], [0.0, 8.0, 1.5], [-20.0, 0.0, 0.0], c);
    group(&mut d, &[base, lip, back], "Phone stand");
    d
}

fn cable_clip() -> Document {
    let mut d = Document::default();
    let c = [0.85, 0.20, 0.25];
    let plate = prim(&mut d, PrimKind::Box, false, "Plate", [34.0, 14.0, 3.0], [0.0, 0.0, 0.0], [0.0; 3], c);
    let tube = prim(&mut d, PrimKind::Tube, false, "Clip", [14.0, 14.0, 10.0], [-1.0, 0.0, 9.5], [0.0, 90.0, 0.0], c);
    let slot = prim(&mut d, PrimKind::Box, true, "Cable slot", [12.0, 6.0, 8.0], [4.0, 0.0, 13.0], [0.0; 3], c);
    let screw = gen(&mut d, GenKind::Countersink, &[3.5, 3.0, 7.0], "Screw hole", [-11.0, 0.0, 0.0], 0.0);
    group(&mut d, &[plate, tube, slot, screw], "Cable clip");
    d
}

fn lid_box() -> Document {
    let mut d = Document::default();
    gen(&mut d, GenKind::LidBox, &GenKind::LidBox.defaults(), "Box with lid", [0.0; 3], 0.0);
    d
}

fn gear_pair() -> Document {
    let mut d = Document::default();
    gen(&mut d, GenKind::Gear, &[20.0, 2.0, 6.0, 5.0], "Big gear", [0.0, 0.0, 0.0], 0.0);
    // centre distance = module * (20 + 10) / 2; turn half a tooth so the teeth interleave
    gen(&mut d, GenKind::Gear, &[10.0, 2.0, 6.0, 4.0], "Small gear", [30.0, 0.0, 0.0], 18.0);
    d
}

/// A plate with a row of M3 screw holes (3.0-3.5 mm) and a row of 5 mm peg holes with gaps from
/// -0.1 to +0.4 mm, numbered 1-6, and the 5 mm peg to try in them.
fn fit_coupon() -> Document {
    use crate::printer::{PEG_D, PEG_GAPS, SCREW_HOLES};
    let mut d = Document::default();
    let c = [0.20, 0.70, 0.30];
    let mut ids = vec![prim(&mut d, PrimKind::Box, false, "Coupon", [78.0, 34.0, 4.0], [0.0, 0.0, 0.0], [0.0; 3], c)];
    let x = |i: usize| -30.0 + 12.0 * i as f32;
    let mut round_hole = |d: &mut Document, name: String, dia: f32, pos: [f32; 3]| {
        let id = prim(d, PrimKind::Cylinder, true, &name, [dia, dia, 6.0], pos, [0.0; 3], c);
        if let Some(s) = d.find_mut(id) {
            // many sides, so the hole is its true diameter rather than a polygon inside it
            s.kind = crate::scene::ShapeKind::Prim { kind: PrimKind::Cylinder, sides: 96, ratio: 0.0 };
            s.invalidate();
            s.ensure_mesh();
        }
        ids.push(id);
    };
    for (i, dia) in SCREW_HOLES.iter().enumerate() {
        round_hole(&mut d, format!("M3 hole {} ({dia:.1} mm)", i + 1), *dia, [x(i), 9.0, -1.0]);
    }
    for (i, gap) in PEG_GAPS.iter().enumerate() {
        round_hole(&mut d, format!("Peg hole {} ({:+.1} mm)", i + 1, gap), PEG_D + gap, [x(i), -7.0, -1.0]);
    }
    // raised hole numbers, part of the coupon so they print with it
    for i in 0..6 {
        let id = d.alloc_id();
        if let Ok(mut t) = Shape::new_text(id, &(i + 1).to_string(), crate::outline::DEFAULT_FONT, 4.0, 0.6) {
            t.name = format!("Label {}", i + 1);
            t.pos = Vec3::new(x(i), 1.0, 4.0);
            t.color = [0.95, 0.95, 0.95];
            d.shapes.push(t);
            ids.push(id);
        }
    }
    group(&mut d, &ids, "Fit coupon");
    let peg = prim(&mut d, PrimKind::Cylinder, false, "Peg (5 mm)", [PEG_D, PEG_D, 12.0], [50.0, 0.0, 0.0], [0.0; 3], c);
    if let Some(s) = d.find_mut(peg) {
        s.kind = crate::scene::ShapeKind::Prim { kind: PrimKind::Cylinder, sides: 96, ratio: 0.0 };
        s.invalidate();
        s.ensure_mesh();
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `TR_TEMPLATE_OUT=<dir> cargo test dump_templates -- --ignored` writes every template as a .trd.
    #[test]
    #[ignore]
    fn dump_templates() {
        let dir = std::path::PathBuf::from(std::env::var("TR_TEMPLATE_OUT").expect("TR_TEMPLATE_OUT"));
        let mut all = Document::default();
        let mut x = 0.0;
        for t in TEMPLATES {
            let mut d = (t.build)();
            d.ensure_meshes();
            let (mut mn, mut mx) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
            for s in &d.shapes {
                let b = s.world_bbox();
                mn = mn.min(b.0);
                mx = mx.max(b.1);
            }
            for mut s in d.shapes {
                s.pos.x += x - mn.x;
                s.reassign_ids(&mut all.next_id);
                all.shapes.push(s);
            }
            x += mx.x - mn.x + 15.0;
        }
        crate::io::save(&dir.join("templates.trd"), &all).unwrap();
    }

    /// `TR_TEMPLATE_OUT=<dir> cargo test dump_print_ready -- --ignored` writes the print-ready
    /// parts and a 300 mm bar (too long for a 256 mm bed) as print_ready.trd.
    #[test]
    #[ignore]
    fn dump_print_ready() {
        let dir = std::path::PathBuf::from(std::env::var("TR_TEMPLATE_OUT").expect("TR_TEMPLATE_OUT"));
        let mut d = Document::default();
        for (i, g) in [GenKind::InsertBoss, GenKind::NutPocket, GenKind::TeardropHole, GenKind::SnapFit].into_iter().enumerate() {
            gen(&mut d, g, &g.defaults(), g.label(), [-45.0 + 30.0 * i as f32, -30.0, 0.0], 0.0);
        }
        prim(&mut d, PrimKind::Box, false, "Arm link", [300.0, 20.0, 12.0], [0.0, 20.0, 0.0], [0.0; 3], [0.2, 0.5, 0.9]);
        d.ensure_meshes();
        crate::io::save(&dir.join("print_ready.trd"), &d).unwrap();
    }

    #[test]
    fn templates_build_printable_parts() {
        for t in TEMPLATES {
            let mut d = (t.build)();
            d.ensure_meshes();
            assert!(!d.shapes.is_empty(), "{}", t.name);
            for s in &d.shapes {
                let (mn, mx) = s.world_bbox();
                assert!(mn.z > -0.01, "{}: {} below the workplane ({})", t.name, s.name, mn.z);
                assert!((mx - mn).min_element() > 0.5, "{}: {} is degenerate", t.name, s.name);
                assert!(!s.hole, "{}: loose hole {}", t.name, s.name);
            }
        }
    }
}
