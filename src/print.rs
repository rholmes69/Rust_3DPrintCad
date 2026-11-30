//! Printability toolkit: printer beds, mesh repair (vertex welding, T-junctions),
//! manifold checks, overhang and thin-wall detection, auto-orient, plane split and
//! 3MF export with per-part colours.

use crate::scene::Document;
use glam::{Quat, Vec3};
use std::collections::HashMap;
use std::io::Write;
use std::path::Path;

// ------------------------------------------------------------------ printers

pub struct Printer {
    pub name: &'static str,
    /// Build volume in mm (x, y, z); the bed is centred on the origin.
    pub bed: [f32; 3],
}

pub const PRINTERS: &[Printer] = &[
    Printer { name: "Bambu Lab X1 / P1S / P1P", bed: [256.0, 256.0, 256.0] },
    Printer { name: "Bambu Lab A1", bed: [256.0, 256.0, 256.0] },
    Printer { name: "Bambu Lab A1 mini", bed: [180.0, 180.0, 180.0] },
    Printer { name: "Prusa MK4 / MK3S+", bed: [250.0, 210.0, 220.0] },
    Printer { name: "Prusa MINI", bed: [180.0, 180.0, 180.0] },
    Printer { name: "Prusa XL", bed: [360.0, 360.0, 360.0] },
    Printer { name: "Creality Ender 3 / V2 / V3", bed: [220.0, 220.0, 250.0] },
    Printer { name: "Creality K1", bed: [220.0, 220.0, 250.0] },
    Printer { name: "Anycubic Kobra 2", bed: [220.0, 220.0, 250.0] },
    Printer { name: "Elegoo Neptune 4", bed: [225.0, 225.0, 265.0] },
    Printer { name: "Voron 2.4 (350)", bed: [350.0, 350.0, 340.0] },
];

pub fn printer(name: &str) -> Option<&'static Printer> {
    PRINTERS.iter().find(|p| p.name == name)
}

/// Parts (by name) that stick out of the build volume.
pub fn out_of_bounds(parts: &[Part], bed: [f32; 3]) -> Vec<String> {
    let half = Vec3::new(bed[0] / 2.0, bed[1] / 2.0, 0.0);
    let tol = 0.01;
    parts
        .iter()
        .filter(|p| {
            let (mn, mx) = p.bbox();
            mn.x < -half.x - tol || mn.y < -half.y - tol || mx.x > half.x + tol || mx.y > half.y + tol || mn.z < -tol || mx.z > bed[2] + tol
        })
        .map(|p| p.name.clone())
        .collect()
}

// ------------------------------------------------------------------ parts

pub type T3 = [Vec3; 3];

/// One printable object in world space with a colour per triangle.
#[derive(Clone)]
pub struct Part {
    pub name: String,
    pub tris: Vec<T3>,
    pub colors: Vec<[f32; 3]>,
}

impl Part {
    pub fn bbox(&self) -> (Vec3, Vec3) {
        let mut mn = Vec3::splat(f32::INFINITY);
        let mut mx = Vec3::splat(f32::NEG_INFINITY);
        for t in &self.tris {
            for p in t {
                mn = mn.min(*p);
                mx = mx.max(*p);
            }
        }
        (mn, mx)
    }
}

/// Visible solid top-level shapes as world-space parts (holes are already cut inside groups).
pub fn parts(doc: &Document) -> Vec<Part> {
    let mut out = Vec::new();
    for s in &doc.shapes {
        if s.hidden || s.hole {
            continue;
        }
        let Some(mesh) = s.mesh.as_ref() else { continue };
        let m = s.matrix();
        let flip = m.determinant() < 0.0;
        let vc = s.uses_vertex_colors();
        let mut p = Part { name: s.name.clone(), tris: Vec::with_capacity(mesh.tris.len()), colors: Vec::new() };
        for t in &mesh.tris {
            let mut q = t.v.map(|v| m.transform_point3(v.pos));
            if flip {
                q.swap(1, 2);
            }
            p.tris.push(q);
            p.colors.push(if vc { t.color } else { s.color });
        }
        out.push(p);
    }
    out
}

// ------------------------------------------------------------------ welding and repair

const WELD: f32 = 1e-4;

fn qkey(p: Vec3) -> [i64; 3] {
    [(p.x / WELD).round() as i64, (p.y / WELD).round() as i64, (p.z / WELD).round() as i64]
}

/// Indexed mesh with near-identical vertices merged and degenerate triangles dropped.
pub struct Welded {
    pub verts: Vec<Vec3>,
    pub tris: Vec<[u32; 3]>,
    /// Which input triangle each output triangle came from.
    pub src: Vec<usize>,
}

pub fn weld(tris: &[T3]) -> Welded {
    let mut map: HashMap<[i64; 3], u32> = HashMap::new();
    let mut w = Welded { verts: Vec::new(), tris: Vec::new(), src: Vec::new() };
    for (i, t) in tris.iter().enumerate() {
        let idx = t.map(|p| {
            *map.entry(qkey(p)).or_insert_with(|| {
                w.verts.push(p);
                (w.verts.len() - 1) as u32
            })
        });
        if idx[0] == idx[1] || idx[1] == idx[2] || idx[0] == idx[2] {
            continue;
        }
        let (a, b, c) = (w.verts[idx[0] as usize], w.verts[idx[1] as usize], w.verts[idx[2] as usize]);
        if (b - a).cross(c - a).length_squared() < 1e-14 {
            continue;
        }
        w.tris.push(idx);
        w.src.push(i);
    }
    w
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct ManifoldReport {
    /// Edges used by only one triangle (holes in the surface).
    pub open_edges: usize,
    /// Edges shared by more than two triangles, or with clashing winding.
    pub bad_edges: usize,
}

impl ManifoldReport {
    pub fn ok(&self) -> bool {
        self.open_edges == 0 && self.bad_edges == 0
    }
}

fn edge_counts(w: &Welded) -> HashMap<(u32, u32), (u32, u32)> {
    // undirected edge -> (count a->b, count b->a)
    let mut e: HashMap<(u32, u32), (u32, u32)> = HashMap::new();
    for t in &w.tris {
        for i in 0..3 {
            let (a, b) = (t[i], t[(i + 1) % 3]);
            let ent = e.entry((a.min(b), a.max(b))).or_default();
            if a < b {
                ent.0 += 1;
            } else {
                ent.1 += 1;
            }
        }
    }
    e
}

pub fn manifold_report(w: &Welded) -> ManifoldReport {
    let mut r = ManifoldReport::default();
    for (f, b) in edge_counts(w).values() {
        match (f, b) {
            (1, 1) => {}
            (1, 0) | (0, 1) => r.open_edges += 1,
            _ => r.bad_edges += 1,
        }
    }
    r
}

/// Close cracks from T-junctions: split triangle edges at open-edge vertices that lie on them.
fn fix_t_junctions(w: &mut Welded) -> usize {
    let mut fixed = 0;
    for _round in 0..3 {
        let counts = edge_counts(w);
        let open: Vec<(u32, u32)> = counts
            .iter()
            .filter(|(_, c)| matches!(c, (1, 0) | (0, 1)))
            .map(|(k, _)| *k)
            .collect();
        if open.is_empty() || open.len() > 20_000 {
            break;
        }
        let mut bverts: Vec<u32> = open.iter().flat_map(|e| [e.0, e.1]).collect();
        bverts.sort_unstable();
        bverts.dedup();
        // for each open edge, the boundary vertices lying strictly inside it
        let mut splits: HashMap<(u32, u32), Vec<(f32, u32)>> = HashMap::new();
        for &(a, b) in &open {
            let (pa, pb) = (w.verts[a as usize], w.verts[b as usize]);
            let d = pb - pa;
            let len2 = d.length_squared();
            if len2 < 1e-12 {
                continue;
            }
            for &v in &bverts {
                if v == a || v == b {
                    continue;
                }
                let pv = w.verts[v as usize];
                let t = (pv - pa).dot(d) / len2;
                if t <= 1e-4 || t >= 1.0 - 1e-4 {
                    continue;
                }
                if (pa + d * t - pv).length_squared() < (WELD * 20.0).powi(2) {
                    splits.entry((a, b)).or_default().push((t, v));
                }
            }
        }
        if splits.is_empty() {
            break;
        }
        let mut new_tris = Vec::with_capacity(w.tris.len());
        let mut new_src = Vec::with_capacity(w.tris.len());
        for (t, &src) in w.tris.iter().zip(&w.src) {
            // split at most one edge per triangle per round
            let mut done = false;
            for i in 0..3 {
                let (a, b, c) = (t[i], t[(i + 1) % 3], t[(i + 2) % 3]);
                if let Some(list) = splits.get(&(a.min(b), a.max(b))) {
                    let mut pts = list.clone();
                    if a > b {
                        for p in &mut pts {
                            p.0 = 1.0 - p.0;
                        }
                    }
                    pts.sort_by(|x, y| x.0.total_cmp(&y.0));
                    let mut prev = a;
                    for (_, v) in pts.iter().chain(std::iter::once(&(1.0, b))) {
                        new_tris.push([prev, *v, c]);
                        new_src.push(src);
                        prev = *v;
                    }
                    fixed += 1;
                    done = true;
                    break;
                }
            }
            if !done {
                new_tris.push(*t);
                new_src.push(src);
            }
        }
        w.tris = new_tris;
        w.src = new_src;
    }
    fixed
}

/// Weld, drop degenerate and duplicate triangles, and close T-junction cracks.
pub fn repair(tris: &[T3]) -> (Welded, ManifoldReport, ManifoldReport) {
    let mut w = weld(tris);
    let before = manifold_report(&w);
    // drop exact duplicate triangles (same vertex set)
    let mut seen = std::collections::HashSet::new();
    let mut keep_t = Vec::with_capacity(w.tris.len());
    let mut keep_s = Vec::with_capacity(w.tris.len());
    for (t, s) in w.tris.iter().zip(&w.src) {
        let mut k = *t;
        k.sort_unstable();
        if seen.insert(k) {
            keep_t.push(*t);
            keep_s.push(*s);
        }
    }
    w.tris = keep_t;
    w.src = keep_s;
    if !before.ok() {
        fix_t_junctions(&mut w);
    }
    let after = manifold_report(&w);
    (w, before, after)
}

pub fn welded_tris(w: &Welded) -> Vec<T3> {
    w.tris.iter().map(|t| t.map(|i| w.verts[i as usize])).collect()
}

// ------------------------------------------------------------------ analysis

pub fn normal(t: &T3) -> Vec3 {
    (t[1] - t[0]).cross(t[2] - t[0]).normalize_or_zero()
}

pub fn area(t: &T3) -> f32 {
    (t[1] - t[0]).cross(t[2] - t[0]).length() * 0.5
}

/// Indices of downward faces steeper than `max_deg` from vertical that are not on the bed.
pub fn overhangs(tris: &[T3], max_deg: f32, bed_z: f32) -> Vec<usize> {
    let lim = -(90.0 - max_deg).to_radians().sin(); // normal.z below this = overhang
    tris.iter()
        .enumerate()
        .filter(|(_, t)| {
            let n = normal(t);
            let max_z = t[0].z.max(t[1].z).max(t[2].z);
            n.z < lim && max_z > bed_z + 0.2
        })
        .map(|(i, _)| i)
        .collect()
}

pub fn overhang_area(tris: &[T3], max_deg: f32) -> f32 {
    let bed = tris.iter().flat_map(|t| t.iter().map(|p| p.z)).fold(f32::INFINITY, f32::min);
    overhangs(tris, max_deg, bed).iter().map(|&i| area(&tris[i])).sum()
}

fn ray_tri(o: Vec3, d: Vec3, t: &T3) -> Option<f32> {
    let (e1, e2) = (t[1] - t[0], t[2] - t[0]);
    let p = d.cross(e2);
    let det = e1.dot(p);
    if det.abs() < 1e-9 {
        return None;
    }
    let inv = 1.0 / det;
    let s = o - t[0];
    let u = s.dot(p) * inv;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = s.cross(e1);
    let v = d.dot(q) * inv;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let dist = e2.dot(q) * inv;
    (dist > 1e-4).then_some(dist)
}

/// Triangles (sampled) where the material behind the face is thinner than `min_wall`.
pub fn thin_walls(tris: &[T3], min_wall: f32, max_samples: usize) -> Vec<usize> {
    if tris.is_empty() {
        return vec![];
    }
    let step = (tris.len() / max_samples.max(1)).max(1);
    let boxes: Vec<(Vec3, Vec3)> = tris.iter().map(|t| (t[0].min(t[1]).min(t[2]), t[0].max(t[1]).max(t[2]))).collect();
    let mut out = Vec::new();
    for i in (0..tris.len()).step_by(step) {
        let t = &tris[i];
        if area(t) < 1e-3 {
            continue;
        }
        let n = normal(t);
        let c = (t[0] + t[1] + t[2]) / 3.0;
        let (o, d) = (c - n * 1e-3, -n);
        // only faces within min_wall along the ray can matter
        let reach_min = o.min(o + d * min_wall) - Vec3::splat(1e-3);
        let reach_max = o.max(o + d * min_wall) + Vec3::splat(1e-3);
        let hit = tris.iter().enumerate().any(|(j, u)| {
            j != i
                && boxes[j].0.cmple(reach_max).all()
                && boxes[j].1.cmpge(reach_min).all()
                && normal(u).dot(n) < -0.5 // the opposite wall faces the other way
                && ray_tri(o, d, u).is_some_and(|dist| dist < min_wall)
        });
        if hit {
            out.push(i);
        }
    }
    out
}

/// Rotation that puts the part in the orientation needing the least support (then lowest).
pub fn auto_orient(tris: &[T3]) -> Quat {
    let mut cands: Vec<Vec3> = vec![Vec3::Z, -Vec3::Z, Vec3::X, -Vec3::X, Vec3::Y, -Vec3::Y];
    // the biggest flat faces are good candidates to lie on
    let mut by_normal: HashMap<[i32; 3], f32> = HashMap::new();
    for t in tris {
        let n = normal(t);
        if n != Vec3::ZERO {
            *by_normal.entry([(n.x * 50.0) as i32, (n.y * 50.0) as i32, (n.z * 50.0) as i32]).or_default() += area(t);
        }
    }
    let mut faces: Vec<([i32; 3], f32)> = by_normal.into_iter().collect();
    faces.sort_by(|a, b| b.1.total_cmp(&a.1));
    for (k, _) in faces.iter().take(12) {
        let n = Vec3::new(k[0] as f32, k[1] as f32, k[2] as f32).normalize_or_zero();
        if n != Vec3::ZERO {
            cands.push(n);
        }
    }
    let mut best = (f32::INFINITY, Quat::IDENTITY);
    for down in cands {
        // rotate `down` onto -Z
        let q = Quat::from_rotation_arc(down.normalize(), -Vec3::Z);
        let rt: Vec<T3> = tris.iter().map(|t| t.map(|p| q * p)).collect();
        let (mut zmin, mut zmax) = (f32::INFINITY, f32::NEG_INFINITY);
        for p in rt.iter().flatten() {
            zmin = zmin.min(p.z);
            zmax = zmax.max(p.z);
        }
        let support = overhang_area(&rt, 45.0);
        // contact area on the bed helps adhesion
        let contact: f32 = rt
            .iter()
            .filter(|t| normal(t).z < -0.99 && t.iter().all(|p| p.z < zmin + 0.05))
            .map(area)
            .sum();
        let score = support + (zmax - zmin) * 0.5 - contact * 0.05;
        if score < best.0 - 1e-3 {
            best = (score, q);
        }
    }
    best.1
}

// ------------------------------------------------------------------ 3MF export

fn crc32(data: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, e) in t.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
            *e = c;
        }
        t
    });
    let mut c = 0xFFFF_FFFFu32;
    for b in data {
        c = table[((c ^ *b as u32) & 0xFF) as usize] ^ (c >> 8);
    }
    !c
}

/// Minimal ZIP writer (stored, no compression): enough for 3MF packages.
pub fn zip_stored(files: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in files {
        let crc = crc32(data);
        let off = out.len() as u32;
        let n = name.as_bytes();
        let le16 = |v: u16| v.to_le_bytes();
        let le32 = |v: u32| v.to_le_bytes();
        // local header
        out.extend_from_slice(&le32(0x0403_4b50));
        out.extend_from_slice(&le16(20));
        out.extend_from_slice(&le16(0));
        out.extend_from_slice(&le16(0)); // stored
        out.extend_from_slice(&le16(0));
        out.extend_from_slice(&le16(0x21)); // 1980-01-01
        out.extend_from_slice(&le32(crc));
        out.extend_from_slice(&le32(data.len() as u32));
        out.extend_from_slice(&le32(data.len() as u32));
        out.extend_from_slice(&le16(n.len() as u16));
        out.extend_from_slice(&le16(0));
        out.extend_from_slice(n);
        out.extend_from_slice(data);
        // central directory entry
        central.extend_from_slice(&le32(0x0201_4b50));
        central.extend_from_slice(&le16(20));
        central.extend_from_slice(&le16(20));
        central.extend_from_slice(&le16(0));
        central.extend_from_slice(&le16(0));
        central.extend_from_slice(&le16(0));
        central.extend_from_slice(&le16(0x21));
        central.extend_from_slice(&le32(crc));
        central.extend_from_slice(&le32(data.len() as u32));
        central.extend_from_slice(&le32(data.len() as u32));
        central.extend_from_slice(&le16(n.len() as u16));
        central.extend_from_slice(&[0; 12]); // extra, comment, disk, int attr
        central.extend_from_slice(&le32(0)); // ext attr
        central.extend_from_slice(&le32(off));
        central.extend_from_slice(n);
    }
    let cd_off = out.len() as u32;
    let cd_len = central.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_len.to_le_bytes());
    out.extend_from_slice(&cd_off.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn hex_color(c: [f32; 3]) -> String {
    let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02X}{:02X}{:02X}", b(c[0]), b(c[1]), b(c[2]))
}

/// The 3MF model XML: one repaired object per part, colours as base materials.
pub fn model_xml(parts: &[Part]) -> (String, usize) {
    let mut colors: Vec<String> = Vec::new();
    let mut objects = String::new();
    let mut items = String::new();
    let mut total = 0;
    for (oi, p) in parts.iter().enumerate() {
        let (w, _, _) = repair(&p.tris);
        if w.tris.is_empty() {
            continue;
        }
        let id = oi + 2; // 1 is the material group
        let mut col_idx = |c: [f32; 3]| {
            let h = hex_color(c);
            colors.iter().position(|x| *x == h).unwrap_or_else(|| {
                colors.push(h);
                colors.len() - 1
            })
        };
        let first = col_idx(p.colors.first().copied().unwrap_or([0.8; 3]));
        objects.push_str(&format!(
            "  <object id=\"{id}\" name=\"{}\" type=\"model\" pid=\"1\" pindex=\"{first}\">\n   <mesh>\n    <vertices>\n",
            xml_escape(&p.name)
        ));
        for v in &w.verts {
            objects.push_str(&format!("     <vertex x=\"{}\" y=\"{}\" z=\"{}\"/>\n", v.x, v.y, v.z));
        }
        objects.push_str("    </vertices>\n    <triangles>\n");
        for (t, &src) in w.tris.iter().zip(&w.src) {
            let ci = col_idx(p.colors.get(src).copied().unwrap_or([0.8; 3]));
            if ci == first {
                objects.push_str(&format!("     <triangle v1=\"{}\" v2=\"{}\" v3=\"{}\"/>\n", t[0], t[1], t[2]));
            } else {
                objects.push_str(&format!("     <triangle v1=\"{}\" v2=\"{}\" v3=\"{}\" pid=\"1\" p1=\"{ci}\"/>\n", t[0], t[1], t[2]));
            }
        }
        total += w.tris.len();
        objects.push_str("    </triangles>\n   </mesh>\n  </object>\n");
        items.push_str(&format!("  <item objectid=\"{id}\"/>\n"));
    }
    let mats: String = colors
        .iter()
        .enumerate()
        .map(|(i, c)| format!("   <base name=\"Color {}\" displaycolor=\"{c}\"/>\n", i + 1))
        .collect();
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<model unit=\"millimeter\" xml:lang=\"en-US\" xmlns=\"http://schemas.microsoft.com/3dmanufacturing/core/2015/02\">\n <metadata name=\"Application\">TinkerRust 3D</metadata>\n <resources>\n  <basematerials id=\"1\">\n{mats}  </basematerials>\n{objects} </resources>\n <build>\n{items} </build>\n</model>\n"
    );
    (xml, total)
}

pub fn write_3mf(path: &Path, parts: &[Part]) -> Result<usize, String> {
    let (model, total) = model_xml(parts);
    if total == 0 {
        return Err("nothing to export".into());
    }
    let content_types = r#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
 <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
 <Default Extension="model" ContentType="application/vnd.ms-package.3dmanufacturing-3dmodel+xml"/>
</Types>
"#;
    let rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
 <Relationship Target="/3D/3dmodel.model" Id="rel0" Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/>
</Relationships>
"#;
    let zip = zip_stored(&[
        ("[Content_Types].xml", content_types.as_bytes().to_vec()),
        ("_rels/.rels", rels.as_bytes().to_vec()),
        ("3D/3dmodel.model", model.into_bytes()),
    ]);
    let mut f = std::fs::File::create(path).map_err(|e| e.to_string())?;
    f.write_all(&zip).map_err(|e| e.to_string())?;
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{Shape, PALETTE};

    fn cube_tris(o: Vec3, s: f32) -> Vec<T3> {
        let p = |i: usize| o + Vec3::new((i & 1) as f32, ((i >> 1) & 1) as f32, ((i >> 2) & 1) as f32) * s;
        let mut out = Vec::new();
        for (a, b, c, d) in [(0, 2, 3, 1), (4, 5, 7, 6), (0, 1, 5, 4), (2, 6, 7, 3), (0, 4, 6, 2), (1, 3, 7, 5)] {
            out.push([p(a), p(b), p(c)]);
            out.push([p(a), p(c), p(d)]);
        }
        out
    }

    #[test]
    fn welding_and_t_junction_repair() {
        let cube = cube_tris(Vec3::ZERO, 10.0);
        assert!(manifold_report(&weld(&cube)).ok());
        // split the top face's first triangle at an edge midpoint without touching the neighbour: a T-junction
        let mut t = cube.clone();
        let top = t.remove(2); // (p4, p5, p7)
        let mid = (top[0] + top[1]) * 0.5; // on the edge p4-p5, shared with a side face
        t.push([top[0], mid, top[2]]);
        t.push([mid, top[1], top[2]]);
        let (w, before, after) = repair(&t);
        assert!(!before.ok(), "{before:?}");
        assert!(after.ok(), "{after:?}");
        assert!(w.tris.len() >= 13);
    }

    #[test]
    fn overhangs_and_orientation() {
        // an upside-down pyramid (point on the bed): every side overhangs
        let a0 = Vec3::ZERO;
        let b = [Vec3::new(-15.0, -15.0, 10.0), Vec3::new(15.0, -15.0, 10.0), Vec3::new(15.0, 15.0, 10.0), Vec3::new(-15.0, 15.0, 10.0)];
        let mut t: Vec<T3> = vec![[b[0], b[1], b[2]], [b[0], b[2], b[3]]];
        for i in 0..4 {
            t.push([a0, b[(i + 1) % 4], b[i]]);
        }
        let a = overhang_area(&t, 45.0);
        assert!(a > 900.0, "overhang {a}");
        // flipped (base on the bed) it needs no support
        let q = auto_orient(&t);
        let rt: Vec<T3> = t.iter().map(|tri| tri.map(|p| q * p)).collect();
        assert!(overhang_area(&rt, 45.0) < 1.0, "after orient {}", overhang_area(&rt, 45.0));
    }

    #[test]
    fn thin_walls_found() {
        let thin: Vec<T3> = cube_tris(Vec3::ZERO, 1.0).into_iter().map(|t| t.map(|p| Vec3::new(p.x * 20.0, p.y * 0.6, p.z * 10.0))).collect();
        assert!(!thin_walls(&thin, 1.2, 1000).is_empty());
        let thick: Vec<T3> = cube_tris(Vec3::ZERO, 1.0).into_iter().map(|t| t.map(|p| Vec3::new(p.x * 20.0, p.y * 5.0, p.z * 10.0))).collect();
        assert!(thin_walls(&thick, 1.2, 1000).is_empty());
    }

    #[test]
    fn repair_closes_real_csg_seams() {
        for i in 1..=5 {
            let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/robot-arm");
            let f = std::fs::read_dir(&dir).unwrap().flatten().find(|e| e.file_name().to_string_lossy().starts_with(&format!("{i}-"))).unwrap();
            let doc = crate::io::load(&f.path()).unwrap();
            for p in parts(&doc) {
                let (_, before, after) = repair(&p.tris);
                eprintln!("{}: {} before {:?} after {:?}", f.file_name().to_string_lossy(), p.name, before, after);
                assert!(after.ok(), "{} still has cracks", p.name);
            }
        }
    }

    #[test]
    fn bed_bounds_and_3mf() {
        let mut doc = Document::default();
        let id = doc.alloc_id();
        let mut s = Shape::new_prim(id, &PALETTE[2]);
        s.ensure_mesh();
        s.color = [1.0, 0.0, 0.0];
        doc.shapes.push(s);
        let ps = parts(&doc);
        assert!(out_of_bounds(&ps, [256.0, 256.0, 256.0]).is_empty());
        assert_eq!(out_of_bounds(&ps, [10.0, 10.0, 10.0]).len(), 1);
        let (xml, n) = model_xml(&ps);
        assert_eq!(n, 12);
        assert!(xml.contains("displaycolor=\"#FF0000\""), "{xml}");
        let z = zip_stored(&[("a.txt", b"hello".to_vec())]);
        assert_eq!(&z[0..4], b"PK\x03\x04");
        assert_eq!(crc32(b"hello"), 0x3610_A686);
    }
}
