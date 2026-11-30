//! Parametric part generators: gears, bolts, nuts, springs, print-in-place hinges, boxes
//! with lids, honeycomb panels, rounded boxes and countersunk holes. Each one builds a
//! closed, outward-facing mesh in millimetres from a few numbers, so it stays editable.

use crate::csg;
use crate::mesh::{Mesh, Tri, Vertex};
use crate::outline::{extrude_rings, Ring};
use glam::{Mat4, Vec3};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::f32::consts::{PI, TAU};
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub enum GenKind {
    Gear,
    Bolt,
    Nut,
    Spring,
    Hinge,
    LidBox,
    Honeycomb,
    RoundedBox,
    Countersink,
}

pub struct ParamDef {
    pub key: &'static str,
    pub label: &'static str,
    pub default: f32,
    pub min: f32,
    pub max: f32,
    pub int: bool,
}

const fn pd(key: &'static str, label: &'static str, default: f32, min: f32, max: f32, int: bool) -> ParamDef {
    ParamDef { key, label, default, min, max, int }
}

const GEAR: &[ParamDef] = &[
    pd("teeth", "Teeth", 20.0, 6.0, 100.0, true),
    pd("module", "Module (tooth size)", 2.0, 0.5, 6.0, false),
    pd("thickness", "Thickness", 6.0, 1.0, 50.0, false),
    pd("bore", "Bore diameter", 5.0, 0.0, 60.0, false),
];
const BOLT: &[ParamDef] = &[
    pd("diameter", "Diameter (M)", 8.0, 3.0, 30.0, false),
    pd("length", "Shaft length", 20.0, 4.0, 150.0, false),
    pd("pitch", "Thread pitch", 1.25, 0.5, 4.0, false),
    pd("head_height", "Head height", 5.5, 2.0, 20.0, false),
    pd("head_width", "Head width (flats)", 13.0, 5.0, 50.0, false),
];
const NUT: &[ParamDef] = &[
    pd("diameter", "Diameter (M)", 8.0, 3.0, 30.0, false),
    pd("pitch", "Thread pitch", 1.25, 0.5, 4.0, false),
    pd("height", "Height", 6.5, 2.0, 30.0, false),
    pd("width", "Width (flats)", 13.0, 5.0, 50.0, false),
    pd("clearance", "Print clearance", 0.3, 0.0, 1.0, false),
];
const SPRING: &[ParamDef] = &[
    pd("coil_diameter", "Coil diameter", 20.0, 4.0, 100.0, false),
    pd("wire", "Wire thickness", 2.0, 0.5, 10.0, false),
    pd("pitch", "Pitch (per turn)", 5.0, 1.0, 30.0, false),
    pd("turns", "Turns", 5.0, 1.0, 30.0, false),
];
const HINGE: &[ParamDef] = &[
    pd("length", "Length", 40.0, 10.0, 200.0, false),
    pd("leaf_width", "Leaf width", 15.0, 5.0, 80.0, false),
    pd("thickness", "Leaf thickness", 2.0, 1.0, 10.0, false),
    pd("knuckles", "Knuckles (odd)", 5.0, 3.0, 15.0, true),
    pd("pin", "Pin diameter", 3.0, 1.0, 15.0, false),
    pd("clearance", "Print clearance", 0.4, 0.1, 1.5, false),
];
const LIDBOX: &[ParamDef] = &[
    pd("width", "Width", 60.0, 10.0, 300.0, false),
    pd("depth", "Depth", 40.0, 10.0, 300.0, false),
    pd("height", "Height", 30.0, 5.0, 200.0, false),
    pd("wall", "Wall", 2.0, 0.8, 10.0, false),
    pd("lip", "Lid lip height", 4.0, 1.0, 20.0, false),
    pd("clearance", "Lid clearance", 0.3, 0.0, 1.0, false),
];
const HONEYCOMB: &[ParamDef] = &[
    pd("width", "Width", 80.0, 10.0, 400.0, false),
    pd("depth", "Depth", 60.0, 10.0, 400.0, false),
    pd("thickness", "Thickness", 3.0, 0.5, 30.0, false),
    pd("cell", "Cell size", 8.0, 2.0, 50.0, false),
    pd("wall", "Wall", 1.5, 0.4, 10.0, false),
];
const ROUNDED: &[ParamDef] = &[
    pd("width", "Width", 30.0, 1.0, 400.0, false),
    pd("depth", "Depth", 30.0, 1.0, 400.0, false),
    pd("height", "Height", 20.0, 1.0, 400.0, false),
    pd("radius", "Edge radius", 4.0, 0.0, 100.0, false),
    pd("smooth", "Smoothness", 6.0, 1.0, 16.0, true),
];
const COUNTERSINK: &[ParamDef] = &[
    pd("diameter", "Screw diameter", 3.5, 1.0, 20.0, false),
    pd("depth", "Hole depth", 10.0, 1.0, 100.0, false),
    pd("head", "Head diameter", 7.0, 2.0, 40.0, false),
];

impl GenKind {
    pub const ALL: [GenKind; 9] = [
        GenKind::Gear,
        GenKind::Bolt,
        GenKind::Nut,
        GenKind::Spring,
        GenKind::Hinge,
        GenKind::LidBox,
        GenKind::Honeycomb,
        GenKind::RoundedBox,
        GenKind::Countersink,
    ];

    pub fn label(self) -> &'static str {
        match self {
            GenKind::Gear => "Gear",
            GenKind::Bolt => "Bolt",
            GenKind::Nut => "Nut",
            GenKind::Spring => "Spring",
            GenKind::Hinge => "Hinge",
            GenKind::LidBox => "Box + Lid",
            GenKind::Honeycomb => "Honeycomb",
            GenKind::RoundedBox => "Rounded Box",
            GenKind::Countersink => "Countersink",
        }
    }

    /// Name used by the AI copilot and in scene descriptions.
    pub fn key(self) -> &'static str {
        match self {
            GenKind::Gear => "gear",
            GenKind::Bolt => "bolt",
            GenKind::Nut => "nut",
            GenKind::Spring => "spring",
            GenKind::Hinge => "hinge",
            GenKind::LidBox => "box_with_lid",
            GenKind::Honeycomb => "honeycomb",
            GenKind::RoundedBox => "rounded_box",
            GenKind::Countersink => "countersink",
        }
    }

    pub fn tip(self) -> &'static str {
        match self {
            GenKind::Gear => "Spur gear with involute teeth and a bore",
            GenKind::Bolt => "Hex bolt with a real ISO-style thread",
            GenKind::Nut => "Hex nut with a threaded hole (with print clearance)",
            GenKind::Spring => "Coil spring",
            GenKind::Hinge => "Print-in-place hinge: two leaves on a captive pin",
            GenKind::LidBox => "Hollow box plus a lid with a snug lip",
            GenKind::Honeycomb => "Plate with a hexagonal hole pattern",
            GenKind::RoundedBox => "Box with all edges rounded",
            GenKind::Countersink => "Countersunk screw hole (a hole shape)",
        }
    }

    pub fn from_key(s: &str) -> Option<GenKind> {
        let s = s.trim().to_lowercase().replace([' ', '-', '+'], "_");
        let s = s.split('_').filter(|w| !w.is_empty()).collect::<Vec<_>>().join("_");
        Some(match s.trim_end_matches('s') {
            "gear" | "spur_gear" | "cog" => GenKind::Gear,
            "bolt" | "screw" | "threaded_bolt" | "hex_bolt" => GenKind::Bolt,
            "nut" | "hex_nut" => GenKind::Nut,
            "spring" | "coil" | "coil_spring" => GenKind::Spring,
            "hinge" | "print_in_place_hinge" => GenKind::Hinge,
            "box_with_lid" | "lid_box" | "box_lid" | "box__lid" | "enclosure" | "lidded_box" => GenKind::LidBox,
            "honeycomb" | "hex_grid" | "honeycomb_panel" => GenKind::Honeycomb,
            "rounded_box" | "rounded_cube" | "roundbox" | "round_box" => GenKind::RoundedBox,
            "countersink" | "countersunk_hole" | "countersunk" | "countersink_hole" => GenKind::Countersink,
            _ => return None,
        })
    }

    pub fn params(self) -> &'static [ParamDef] {
        match self {
            GenKind::Gear => GEAR,
            GenKind::Bolt => BOLT,
            GenKind::Nut => NUT,
            GenKind::Spring => SPRING,
            GenKind::Hinge => HINGE,
            GenKind::LidBox => LIDBOX,
            GenKind::Honeycomb => HONEYCOMB,
            GenKind::RoundedBox => ROUNDED,
            GenKind::Countersink => COUNTERSINK,
        }
    }

    pub fn defaults(self) -> Vec<f32> {
        self.params().iter().map(|d| d.default).collect()
    }

    pub fn is_hole(self) -> bool {
        self == GenKind::Countersink
    }

    pub fn color(self) -> [f32; 3] {
        match self {
            GenKind::Gear => [0.95, 0.60, 0.10],
            GenKind::Bolt | GenKind::Nut => [0.55, 0.60, 0.68],
            GenKind::Spring => [0.85, 0.20, 0.25],
            GenKind::Hinge => [0.25, 0.55, 0.85],
            GenKind::LidBox => [0.30, 0.70, 0.35],
            GenKind::Honeycomb => [0.95, 0.78, 0.15],
            GenKind::RoundedBox => [0.55, 0.35, 0.80],
            GenKind::Countersink => [0.6, 0.6, 0.6],
        }
    }

    /// "teeth=20, module=2, ..." for prompts and scene descriptions.
    pub fn summary(self, p: &[f32]) -> String {
        self.params()
            .iter()
            .enumerate()
            .map(|(i, d)| format!("{}={}", d.key, fmt_num(get(self, p, i))))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Build parameters from defaults plus a JSON object of overrides (keys or labels).
    pub fn params_from_json(self, v: Option<&serde_json::Value>) -> Vec<f32> {
        let mut out = self.defaults();
        if let Some(obj) = v.and_then(|v| v.as_object()) {
            for (k, val) in obj {
                let k = k.trim().to_lowercase().replace([' ', '-'], "_");
                let num = val.as_f64().or_else(|| val.as_str().and_then(|s| s.trim().parse().ok()));
                if let (Some(i), Some(n)) = (
                    self.params().iter().position(|d| d.key == k || d.label.to_lowercase().replace(' ', "_") == k),
                    num,
                ) {
                    out[i] = n as f32;
                }
            }
        }
        self.params().iter().zip(out).map(|(d, v)| clamp_param(d, v)).collect()
    }
}

fn fmt_num(v: f32) -> String {
    if (v - v.round()).abs() < 1e-3 {
        format!("{}", v.round() as i64)
    } else {
        format!("{:.2}", v).trim_end_matches('0').to_string()
    }
}

pub fn clamp_param(d: &ParamDef, v: f32) -> f32 {
    let v = if v.is_finite() { v.clamp(d.min, d.max) } else { d.default };
    if d.int {
        v.round()
    } else {
        v
    }
}

fn get(k: GenKind, p: &[f32], i: usize) -> f32 {
    let d = &k.params()[i];
    clamp_param(d, p.get(i).copied().unwrap_or(d.default))
}

/// One line per generator for the AI prompt.
pub fn prompt_help() -> String {
    GenKind::ALL
        .iter()
        .map(|g| format!("  {} ({}): params {{{}}}", g.key(), g.tip(), g.summary(&g.defaults())))
        .collect::<Vec<_>>()
        .join("\n")
}

// ------------------------------------------------------------------ mesh building

#[derive(Default)]
struct B {
    tris: Vec<Tri>,
}

impl B {
    fn tri(&mut self, a: Vec3, b: Vec3, c: Vec3) {
        let n = (b - a).cross(c - a);
        if n.length_squared() < 1e-12 {
            return;
        }
        let n = n.normalize();
        self.tris.push(Tri {
            v: [Vertex { pos: a, normal: n }, Vertex { pos: b, normal: n }, Vertex { pos: c, normal: n }],
            color: [1.0; 3],
        });
    }

    fn quad(&mut self, a: Vec3, b: Vec3, c: Vec3, d: Vec3) {
        self.tri(a, b, c);
        self.tri(a, c, d);
    }

    /// Surface through closed rings (each counter-clockwise around the direction of travel).
    /// Faces point away from the axis, or towards it when `inward`.
    fn loft(&mut self, rows: &[Vec<Vec3>], inward: bool) {
        for w in rows.windows(2) {
            let (r0, r1) = (&w[0], &w[1]);
            let n = r0.len();
            for j in 0..n {
                let k = (j + 1) % n;
                if inward {
                    self.quad(r0[j], r1[j], r1[k], r0[k]);
                } else {
                    self.quad(r0[j], r0[k], r1[k], r1[j]);
                }
            }
        }
    }

    /// Close a ring with a fan; `forward` = facing the direction of travel (a top cap).
    fn fan(&mut self, c: Vec3, ring: &[Vec3], forward: bool) {
        let n = ring.len();
        for j in 0..n {
            let k = (j + 1) % n;
            if forward {
                self.tri(c, ring[j], ring[k]);
            } else {
                self.tri(c, ring[k], ring[j]);
            }
        }
    }

    /// Flat horizontal face: outer polygon minus holes (all at one z), facing up or down.
    fn cap(&mut self, outer: &[Vec3], holes: &[&[Vec3]], up: bool) -> Result<(), String> {
        let mut data: Vec<f64> = Vec::new();
        let mut all: Vec<Vec3> = Vec::new();
        let mut idx_h = Vec::new();
        for (i, ring) in std::iter::once(outer).chain(holes.iter().copied()).enumerate() {
            if i > 0 {
                idx_h.push(all.len());
            }
            for p in ring {
                data.push(p.x as f64);
                data.push(p.y as f64);
                all.push(*p);
            }
        }
        let idx = earcutr::earcut(&data, &idx_h, 2).map_err(|e| format!("couldn't triangulate a face: {e:?}"))?;
        for t in idx.chunks_exact(3) {
            let (a, b, c) = (all[t[0]], all[t[1]], all[t[2]]);
            let ccw = (b - a).truncate().perp_dot((c - a).truncate()) > 0.0;
            if ccw == up {
                self.tri(a, b, c);
            } else {
                self.tri(a, c, b);
            }
        }
        Ok(())
    }
}

/// Make the whole mesh face outward (positive volume).
fn orient(mut tris: Vec<Tri>) -> Vec<Tri> {
    let vol: f32 = tris.iter().map(|t| t.v[0].pos.dot(t.v[1].pos.cross(t.v[2].pos))).sum();
    if vol < 0.0 {
        for t in &mut tris {
            t.v.swap(1, 2);
            for v in &mut t.v {
                v.normal = -v.normal;
            }
        }
    }
    tris
}

fn polar(r: f32, a: f32) -> [f32; 2] {
    [r * a.cos(), r * a.sin()]
}

fn circle(r: f32, n: usize) -> Ring {
    (0..n).map(|i| polar(r, i as f32 * TAU / n as f32)).collect()
}

fn hex(width_flats: f32, z: f32) -> Vec<Vec3> {
    let r = width_flats / 3f32.sqrt();
    (0..6).map(|i| {
        let a = (i as f32 * 60.0 + 30.0).to_radians();
        Vec3::new(r * a.cos(), r * a.sin(), z)
    })
    .collect()
}

/// Extrude rings and stretch to `height`.
fn extrude(rings: &[Ring], height: f32) -> Result<Vec<Tri>, String> {
    let mut t = extrude_rings(rings)?;
    for tri in &mut t {
        for v in &mut tri.v {
            v.pos.z *= height;
        }
    }
    Ok(t)
}

/// Solid of revolution around Z from a profile (r, z) that starts and ends on the axis.
fn revolve(profile: &[(f32, f32)], n: usize) -> Vec<Tri> {
    let rows: Vec<Vec<Vec3>> = profile
        .iter()
        .map(|&(r, z)| (0..n).map(|j| {
            if r == 0.0 {
                return Vec3::new(0.0, 0.0, z); // one exact point on the axis (no -0.0)
            }
            let a = j as f32 * TAU / n as f32;
            Vec3::new(r * a.cos(), r * a.sin(), z)
        }).collect())
        .collect();
    let mut b = B::default();
    b.loft(&rows, false);
    orient(b.tris)
}

/// Box from `min` to `max`.
fn cuboid(min: Vec3, max: Vec3) -> Vec<Tri> {
    let mut b = B::default();
    let p = |i: usize| Vec3::new(
        if i & 1 == 0 { min.x } else { max.x },
        if i & 2 == 0 { min.y } else { max.y },
        if i & 4 == 0 { min.z } else { max.z },
    );
    for (a, bb, c, d) in [(0, 2, 3, 1), (4, 5, 7, 6), (0, 1, 5, 4), (2, 6, 7, 3), (0, 4, 6, 2), (1, 3, 7, 5)] {
        b.quad(p(a), p(bb), p(c), p(d));
    }
    orient(b.tris)
}

/// Cylinder along X from x0 to x1, axis through (y, z).
fn cyl_x(r: f32, x0: f32, x1: f32, y: f32, z: f32, n: usize) -> Vec<Tri> {
    let t = revolve(&[(0.0, 0.0), (r, 0.0), (r, x1 - x0), (0.0, x1 - x0)], n);
    // rotate Z onto X: (x, y, z) -> (z, y, -x)  (a proper rotation), then move into place
    let m = Mat4::from_translation(Vec3::new(x0, y, z)) * Mat4::from_cols((-Vec3::Z).extend(0.0), Vec3::Y.extend(0.0), Vec3::X.extend(0.0), glam::Vec4::W);
    Mesh::new(t).transformed(m).tris
}

fn csg_union(parts: Vec<Vec<Tri>>) -> Vec<Tri> {
    csg::run_big_stack(move || {
        let mut it = parts.into_iter();
        let mut acc = csg::from_tris(&it.next().unwrap_or_default());
        for p in it {
            acc = csg::union(acc, csg::from_tris(&p));
        }
        csg::to_tris(&acc)
    })
}

fn csg_subtract(a: Vec<Tri>, b: Vec<Tri>) -> Vec<Tri> {
    csg::run_big_stack(move || csg::to_tris(&csg::subtract(csg::from_tris(&a), csg::from_tris(&b))))
}

// ------------------------------------------------------------------ generators

fn gear(teeth: f32, m: f32, thick: f32, bore: f32) -> Result<Vec<Tri>, String> {
    let n = teeth as usize;
    let rp = m * n as f32 / 2.0;
    let ra = rp + m;
    let rf = (rp - 1.25 * m).max(0.5);
    let alpha = 20f32.to_radians();
    let rb = rp * alpha.cos();
    let inv = |r: f32| {
        let t = ((r.max(rb) / rb).powi(2) - 1.0).max(0.0).sqrt();
        t - t.atan()
    };
    // angle from tooth centre to the flank on the base circle
    let half = PI / (2.0 * n as f32) + inv(rp);
    let r0 = rb.max(rf);
    let steps = 6;
    let mut ring = Vec::new();
    for i in 0..n {
        let c = i as f32 * TAU / n as f32;
        ring.push(polar(rf, c - half));
        for s in 0..=steps {
            let r = r0 + (ra - r0) * s as f32 / steps as f32;
            ring.push(polar(r, c - (half - inv(r)).max(0.002)));
        }
        for s in (0..=steps).rev() {
            let r = r0 + (ra - r0) * s as f32 / steps as f32;
            ring.push(polar(r, c + (half - inv(r)).max(0.002)));
        }
        ring.push(polar(rf, c + half));
        ring.push(polar(rf, c + PI / n as f32));
    }
    let mut rings = vec![ring];
    if bore > 0.0 {
        if bore / 2.0 > rf - 0.8 {
            return Err(format!("the bore ({bore:.1} mm) is too big for this gear (max {:.1} mm)", (rf - 0.8) * 2.0));
        }
        rings.push(circle(bore / 2.0, 48));
    }
    extrude(&rings, thick)
}

fn honeycomb(w: f32, d: f32, t: f32, cell: f32, wall: f32) -> Result<Vec<Tri>, String> {
    let rect: Ring = vec![[-w / 2.0, -d / 2.0], [w / 2.0, -d / 2.0], [w / 2.0, d / 2.0], [-w / 2.0, d / 2.0]];
    let pitch = cell + wall;
    let r_hole = cell / 3f32.sqrt(); // flat-topped hexes: flat-to-flat = cell
    let dx = 1.5 * pitch / 3f32.sqrt();
    let dy = pitch;
    let (nx, ny) = ((w / dx) as i32 + 2, (d / dy) as i32 + 2);
    let mut rings = vec![rect];
    for i in -nx..=nx {
        for j in -ny..=ny {
            let x = i as f32 * dx;
            let y = j as f32 * dy + if i.rem_euclid(2) == 1 { dy / 2.0 } else { 0.0 };
            if x.abs() + r_hole <= w / 2.0 - wall && y.abs() + cell / 2.0 <= d / 2.0 - wall {
                rings.push((0..6).map(|k| polar(r_hole, k as f32 * PI / 3.0)).map(|p| [p[0] + x, p[1] + y]).collect());
            }
        }
    }
    if rings.len() > 2500 {
        return Err(format!("{} cells is too many: make the cells bigger", rings.len() - 1));
    }
    extrude(&rings, t)
}

fn rounded_box(w: f32, d: f32, h: f32, r: f32, k: f32) -> Vec<Tri> {
    let he = Vec3::new(w, d, h) / 2.0;
    let r = r.min(he.min_element() * 0.999).max(0.0);
    let k = k as usize;
    let inner = he - Vec3::splat(r);
    let samples = |a: usize| -> Vec<f32> {
        if r <= 1e-4 {
            return vec![-he[a], he[a]];
        }
        let tan = |j: usize| r * (j as f32 * PI / 4.0 / k as f32).tan();
        let mut v: Vec<f32> = (1..=k).rev().map(|j| -inner[a] - tan(j)).collect();
        v.push(-inner[a]);
        v.push(inner[a]);
        v.extend((1..=k).map(|j| inner[a] + tan(j)));
        v
    };
    let map = |p: Vec3| {
        let q = p.clamp(-inner, inner);
        let dv = p - q;
        if dv.length_squared() > 1e-12 {
            q + dv.normalize() * r
        } else {
            p
        }
    };
    let mut bld = B::default();
    for a in 0..3 {
        let (b, c) = ((a + 1) % 3, (a + 2) % 3);
        let (sb, sc) = (samples(b), samples(c));
        for s in [1.0f32, -1.0] {
            let pt = |i: usize, j: usize| {
                let mut p = Vec3::ZERO;
                p[a] = s * he[a];
                p[b] = sb[i];
                p[c] = sc[j];
                map(p) + Vec3::new(0.0, 0.0, he.z)
            };
            for i in 0..sb.len() - 1 {
                for j in 0..sc.len() - 1 {
                    let (p0, p1, p2, p3) = (pt(i, j), pt(i + 1, j), pt(i + 1, j + 1), pt(i, j + 1));
                    if s > 0.0 {
                        bld.quad(p0, p1, p2, p3);
                    } else {
                        bld.quad(p0, p3, p2, p1);
                    }
                }
            }
        }
    }
    orient(bld.tris)
}

fn countersink(dia: f32, depth: f32, head: f32) -> Vec<Tri> {
    let (rs, rh) = (dia / 2.0, (head / 2.0).max(dia / 2.0 + 0.1));
    let cone_start = (depth - (rh - rs)).max(0.0);
    revolve(
        &[(0.0, 0.0), (rs, 0.0), (rs, cone_start), (rh, depth), (rh, depth + 1.0), (0.0, depth + 1.0)],
        48,
    )
}

/// Radius of an ISO-style 60° thread at height z and angle th (flat crests).
fn thread_r(r_major: f32, pitch: f32, z: f32, th: f32) -> f32 {
    let depth = 0.6134 * pitch;
    let f = (z / pitch - th / TAU).rem_euclid(1.0);
    let tri = 1.0 - (2.0 * f - 1.0).abs();
    r_major - depth + depth * (tri * 1.25).min(1.0)
}

/// Rings of a threaded cylinder from z0 to z1; `chamfer` > 0 bevels the top end.
fn thread_rows(r_major: f32, pitch: f32, z0: f32, z1: f32, n: usize, chamfer_top: bool) -> Vec<Vec<Vec3>> {
    let rows = (((z1 - z0) / (pitch / 8.0)).ceil() as usize).clamp(2, 1500);
    let r_minor = r_major - 0.6134 * pitch;
    (0..=rows)
        .map(|i| {
            let z = z0 + (z1 - z0) * i as f32 / rows as f32;
            (0..n)
                .map(|j| {
                    let th = j as f32 * TAU / n as f32;
                    let mut r = thread_r(r_major, pitch, z, th);
                    if chamfer_top {
                        r = r.min(r_minor + (z1 - z)).max(r_minor * 0.8);
                    }
                    Vec3::new(r * th.cos(), r * th.sin(), z)
                })
                .collect()
        })
        .collect()
}

fn bolt(dia: f32, len: f32, pitch: f32, hh: f32, hw: f32) -> Result<Vec<Tri>, String> {
    let hw = hw.max(dia * 1.3);
    let mut b = B::default();
    let (h0, h1) = (hex(hw, 0.0), hex(hw, hh));
    b.loft(&[h0.clone(), h1.clone()], false);
    b.cap(&h0, &[], false)?;
    let rows = thread_rows(dia / 2.0, pitch, hh, hh + len, 48, true);
    b.cap(&h1, &[&rows[0]], true)?;
    b.loft(&rows, false);
    b.fan(Vec3::new(0.0, 0.0, hh + len), rows.last().unwrap(), true);
    Ok(orient(b.tris))
}

fn nut(dia: f32, pitch: f32, h: f32, w: f32, clearance: f32) -> Result<Vec<Tri>, String> {
    let w = w.max(dia * 1.3 + 2.0 * clearance);
    let mut b = B::default();
    let (h0, h1) = (hex(w, 0.0), hex(w, h));
    b.loft(&[h0.clone(), h1.clone()], false);
    let rows = thread_rows(dia / 2.0 + clearance, pitch, 0.0, h, 48, false);
    b.loft(&rows, true);
    b.cap(&h0, &[&rows[0]], false)?;
    b.cap(&h1, &[rows.last().unwrap()], true)?;
    Ok(orient(b.tris))
}

fn spring(coil: f32, wire: f32, pitch: f32, turns: f32) -> Vec<Tri> {
    let rc = coil / 2.0;
    let rw = (wire / 2.0).min(rc * 0.9);
    let pitch = pitch.max(wire * 1.05);
    let per_turn = 48;
    let steps = (turns * per_turn as f32).round().max(4.0) as usize;
    let seg = 12;
    let mut rows = Vec::new();
    let mut centres = Vec::new();
    for i in 0..=steps {
        let th = i as f32 * TAU / per_turn as f32;
        let c = Vec3::new(rc * th.cos(), rc * th.sin(), rw + pitch * th / TAU);
        let t = Vec3::new(-rc * th.sin(), rc * th.cos(), pitch / TAU).normalize();
        let radial = Vec3::new(th.cos(), th.sin(), 0.0);
        let n = (radial - t * t.dot(radial)).normalize();
        let bn = t.cross(n);
        rows.push((0..seg).map(|j| {
            let a = j as f32 * TAU / seg as f32;
            c + rw * (a.cos() * n + a.sin() * bn)
        }).collect::<Vec<_>>());
        centres.push(c);
    }
    let mut b = B::default();
    b.loft(&rows, false);
    b.fan(centres[0], &rows[0], false);
    b.fan(*centres.last().unwrap(), rows.last().unwrap(), true);
    orient(b.tris)
}

fn hinge(len: f32, leaf: f32, t: f32, knuckles: f32, pin: f32, c: f32) -> Result<Vec<Tri>, String> {
    let mut k = knuckles as usize;
    if k % 2 == 0 {
        k += 1;
    }
    let rpin = pin / 2.0;
    let r = (rpin + c + 0.8).max(t);
    let seg = (len - (k - 1) as f32 * c) / k as f32;
    if seg < 1.0 {
        return Err("the hinge is too short for that many knuckles".into());
    }
    if leaf <= r + c + 1.0 {
        return Err(format!("leaf width must be more than {:.1} mm", r + c + 1.0));
    }
    let n = 32;
    let (mut a_parts, mut b_parts) = (Vec::new(), Vec::new());
    a_parts.push(cuboid(Vec3::new(0.0, -leaf, 0.0), Vec3::new(len, -(r + c), t)));
    b_parts.push(cuboid(Vec3::new(0.0, r + c, 0.0), Vec3::new(len, leaf, t)));
    for i in 0..k {
        let x0 = i as f32 * (seg + c);
        let x1 = x0 + seg;
        let knuckle = cyl_x(r, x0, x1, 0.0, r, n);
        if i % 2 == 0 {
            a_parts.push(knuckle);
            a_parts.push(cuboid(Vec3::new(x0, -(r + c) - 0.5, 0.0), Vec3::new(x1, 0.0, r)));
        } else {
            b_parts.push(knuckle);
            b_parts.push(cuboid(Vec3::new(x0, 0.0, 0.0), Vec3::new(x1, r + c + 0.5, r)));
        }
    }
    // captive pin: part of leaf A, running through B's knuckles with clearance
    a_parts.push(cyl_x(rpin, 0.0, len, 0.0, r, n));
    let a = csg_union(a_parts);
    let b = csg_subtract(csg_union(b_parts), cyl_x(rpin + c, -1.0, len + 1.0, 0.0, r, n));
    let mut out = orient(a);
    out.extend(orient(b));
    Ok(out)
}

fn lid_box(w: f32, d: f32, h: f32, wall: f32, lip: f32, c: f32) -> Result<Vec<Tri>, String> {
    let (iw, id) = (w - 2.0 * wall, d - 2.0 * wall);
    let (lw, ld) = (iw - 2.0 * c, id - 2.0 * c);
    if lw - 2.0 * wall < 1.0 || ld - 2.0 * wall < 1.0 || h <= wall + 1.0 {
        return Err("the walls are too thick for a box this small".into());
    }
    let gap = 8.0;
    let bx = -(w / 2.0 + gap / 2.0);
    let lx = w / 2.0 + gap / 2.0;
    let body = csg_subtract(
        cuboid(Vec3::new(bx - w / 2.0, -d / 2.0, 0.0), Vec3::new(bx + w / 2.0, d / 2.0, h)),
        cuboid(Vec3::new(bx - iw / 2.0, -id / 2.0, wall), Vec3::new(bx + iw / 2.0, id / 2.0, h + 1.0)),
    );
    // lid printed upside down: plate with a lip that fits inside the box
    let plate = cuboid(Vec3::new(lx - w / 2.0, -d / 2.0, 0.0), Vec3::new(lx + w / 2.0, d / 2.0, wall));
    let lip_solid = csg_subtract(
        cuboid(Vec3::new(lx - lw / 2.0, -ld / 2.0, wall * 0.5), Vec3::new(lx + lw / 2.0, ld / 2.0, wall + lip)),
        cuboid(
            Vec3::new(lx - lw / 2.0 + wall, -ld / 2.0 + wall, wall * 0.75),
            Vec3::new(lx + lw / 2.0 - wall, ld / 2.0 - wall, wall + lip + 1.0),
        ),
    );
    let lid = csg_union(vec![plate, lip_solid]);
    let mut out = orient(body);
    out.extend(orient(lid));
    Ok(out)
}

/// Raw mesh in millimetres, standing on z = 0.
pub fn generate(k: GenKind, p: &[f32]) -> Result<Vec<Tri>, String> {
    let g = |i| get(k, p, i);
    let tris = match k {
        GenKind::Gear => gear(g(0), g(1), g(2), g(3))?,
        GenKind::Bolt => bolt(g(0), g(1), g(2), g(3), g(4))?,
        GenKind::Nut => nut(g(0), g(1), g(2), g(3), g(4))?,
        GenKind::Spring => spring(g(0), g(1), g(2), g(3)),
        GenKind::Hinge => hinge(g(0), g(1), g(2), g(3), g(4), g(5))?,
        GenKind::LidBox => lid_box(g(0), g(1), g(2), g(3), g(4), g(5))?,
        GenKind::Honeycomb => honeycomb(g(0), g(1), g(2), g(3), g(4))?,
        GenKind::RoundedBox => rounded_box(g(0), g(1), g(2), g(3), g(4)),
        GenKind::Countersink => countersink(g(0), g(1), g(2)),
    };
    if tris.is_empty() {
        return Err("these settings produce no geometry".into());
    }
    Ok(tris)
}

/// Mesh normalized into the unit box plus its natural size in mm (cached).
pub fn gen_mesh(k: GenKind, p: &[f32]) -> Result<(Arc<Mesh>, Vec3), String> {
    type Cache = Mutex<HashMap<(GenKind, Vec<u32>), (Arc<Mesh>, Vec3)>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let key = (k, (0..k.params().len()).map(|i| get(k, p, i).to_bits()).collect::<Vec<_>>());
    if let Some(e) = CACHE.get_or_init(Default::default).lock().unwrap().get(&key) {
        return Ok(e.clone());
    }
    let raw = Mesh::new(generate(k, p)?);
    let (mn, mx) = (raw.bmin, raw.bmax);
    let ext = (mx - mn).max(Vec3::splat(1e-4));
    let center = Vec3::new((mn.x + mx.x) * 0.5, (mn.y + mx.y) * 0.5, mn.z);
    let m = Mat4::from_scale(1.0 / ext) * Mat4::from_translation(-center);
    let r = (Arc::new(raw.transformed(m)), ext);
    let mut c = CACHE.get_or_init(Default::default).lock().unwrap();
    if c.len() > 64 {
        c.clear(); // dragging a slider makes many variants; don't hoard them
    }
    c.insert(key, r.clone());
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn volume(t: &[Tri]) -> f32 {
        t.iter().map(|t| t.v[0].pos.dot(t.v[1].pos.cross(t.v[2].pos)) / 6.0).sum()
    }

    /// Every directed edge must be matched by its reverse (closed and consistently wound).
    fn watertight(t: &[Tri]) -> bool {
        let key = |v: Vec3| [v.x.to_bits(), v.y.to_bits(), v.z.to_bits()];
        let mut edges: HashMap<([u32; 3], [u32; 3]), i32> = HashMap::new();
        for tri in t {
            for i in 0..3 {
                let (a, b) = (key(tri.v[i].pos), key(tri.v[(i + 1) % 3].pos));
                if a < b {
                    *edges.entry((a, b)).or_default() += 1;
                } else {
                    *edges.entry((b, a)).or_default() -= 1;
                }
            }
        }
        edges.values().all(|&c| c == 0)
    }

    #[test]
    fn every_generator_builds_a_solid() {
        for k in GenKind::ALL {
            let t = generate(k, &k.defaults()).unwrap_or_else(|e| panic!("{k:?}: {e}"));
            assert!(volume(&t) > 1.0, "{k:?} volume {}", volume(&t));
            assert!(gen_mesh(k, &k.defaults()).is_ok());
        }
    }

    #[test]
    fn direct_meshes_are_watertight() {
        for k in [GenKind::Gear, GenKind::Bolt, GenKind::Nut, GenKind::Spring, GenKind::Honeycomb, GenKind::RoundedBox, GenKind::Countersink] {
            let t = generate(k, &k.defaults()).unwrap();
            assert!(watertight(&t), "{k:?} has open or flipped edges");
        }
    }

    #[test]
    fn sizes_match_the_parameters() {
        let (_, e) = gen_mesh(GenKind::RoundedBox, &[30.0, 20.0, 10.0, 3.0, 6.0]).unwrap();
        assert!((e - Vec3::new(30.0, 20.0, 10.0)).abs().max_element() < 0.01, "{e}");
        let sharp = generate(GenKind::RoundedBox, &[30.0, 20.0, 10.0, 0.0, 6.0]).unwrap();
        assert!((volume(&sharp) - 6000.0).abs() < 1.0);
        // gear outside diameter = module * (teeth + 2)
        let (_, e) = gen_mesh(GenKind::Gear, &[20.0, 2.0, 6.0, 5.0]).unwrap();
        assert!((e.x - 44.0).abs() < 0.5 && (e.z - 6.0).abs() < 1e-3, "{e}");
        // bolt: head + shaft
        let (_, e) = gen_mesh(GenKind::Bolt, &BOLT.iter().map(|d| d.default).collect::<Vec<_>>()).unwrap();
        assert!((e.z - 25.5).abs() < 0.01, "{e}");
        // hinge lies flat: total width = two leaves
        let (_, e) = gen_mesh(GenKind::Hinge, &GenKind::Hinge.defaults()).unwrap();
        assert!((e.x - 40.0).abs() < 0.01 && (e.y - 30.0).abs() < 0.01, "{e}");
    }

    #[test]
    fn json_params_and_names() {
        let p = GenKind::Gear.params_from_json(Some(&serde_json::json!({"teeth": 31.4, "bore": "8", "nonsense": 3})));
        assert_eq!(p, vec![31.0, 2.0, 6.0, 8.0]);
        assert_eq!(GenKind::from_key("Box with lid"), Some(GenKind::LidBox));
        assert_eq!(GenKind::from_key("screws"), Some(GenKind::Bolt));
        assert_eq!(GenKind::from_key("box"), None);
        assert!(prompt_help().contains("teeth=20"));
    }
}
