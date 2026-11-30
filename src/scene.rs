//! Document model: shapes, groups (CSG of solids minus holes) and their meshes.
//!
//! Every shape's mesh lives in a normalized "unit box" frame
//! (x,y in [-0.5,0.5], z in [0,1]); the shape's transform
//! `T(pos) * R(rot) * S(size * mirror)` maps it into world millimetres, so
//! `pos` is the centre of the base and `size` is the bounding box.

use crate::csg;
use crate::mesh::{bbox_union, mesh_from_flat, Mesh, Tri};
use crate::primitives as prim;
use glam::{EulerRot, Mat4, Quat, Vec3};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

pub const HOLE_COLOR: [f32; 3] = [0.6, 0.6, 0.6];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PrimKind {
    Box,
    Cylinder,
    Sphere,
    Cone,
    Pyramid,
    Roof,
    Wedge,
    HalfSphere,
    Torus,
    Tube,
    Polygon,
    Star,
}

impl PrimKind {
    pub fn sides_param(self) -> Option<(&'static str, u32, u32)> {
        use PrimKind::*;
        match self {
            Cylinder | Cone | Tube => Some(("Sides", 3, 96)),
            Sphere | HalfSphere | Torus => Some(("Segments", 6, 96)),
            Polygon => Some(("Sides", 3, 24)),
            Star => Some(("Points", 3, 24)),
            _ => None,
        }
    }

    pub fn ratio_param(self) -> Option<(&'static str, f32, f32)> {
        use PrimKind::*;
        match self {
            Cone => Some(("Top radius", 0.0, 0.95)),
            Torus => Some(("Tube", 0.1, 1.0)),
            Tube => Some(("Wall", 0.02, 0.95)),
            Star => Some(("Inner radius", 0.1, 0.95)),
            _ => None,
        }
    }
}

pub struct PrimDef {
    pub kind: PrimKind,
    pub label: &'static str,
    pub color: [f32; 3],
    pub sides: u32,
    pub ratio: f32,
    pub hole: bool,
}

const fn def(kind: PrimKind, label: &'static str, color: [f32; 3], sides: u32, ratio: f32) -> PrimDef {
    PrimDef { kind, label, color, sides, ratio, hole: false }
}

pub const PALETTE: &[PrimDef] = &[
    PrimDef { hole: true, ..def(PrimKind::Box, "Box Hole", HOLE_COLOR, 0, 0.0) },
    PrimDef { hole: true, ..def(PrimKind::Cylinder, "Cyl. Hole", HOLE_COLOR, 32, 0.0) },
    def(PrimKind::Box, "Box", [0.90, 0.22, 0.20], 0, 0.0),
    def(PrimKind::Cylinder, "Cylinder", [0.96, 0.55, 0.12], 32, 0.0),
    def(PrimKind::Sphere, "Sphere", [0.15, 0.55, 0.90], 24, 0.0),
    def(PrimKind::Roof, "Roof", [0.20, 0.70, 0.30], 0, 0.0),
    def(PrimKind::Cone, "Cone", [0.55, 0.30, 0.75], 32, 0.0),
    def(PrimKind::Pyramid, "Pyramid", [0.98, 0.80, 0.15], 0, 0.0),
    def(PrimKind::Wedge, "Wedge", [0.10, 0.62, 0.62], 0, 0.0),
    def(PrimKind::HalfSphere, "Half Sphere", [0.92, 0.35, 0.60], 32, 0.0),
    def(PrimKind::Torus, "Torus", [0.20, 0.35, 0.80], 32, 0.5),
    def(PrimKind::Tube, "Tube", [0.95, 0.45, 0.10], 32, 0.2),
    def(PrimKind::Polygon, "Polygon", [0.55, 0.75, 0.20], 6, 0.0),
    def(PrimKind::Star, "Star", [0.95, 0.70, 0.10], 5, 0.45),
];

fn prim_raw(kind: PrimKind, sides: u32, ratio: f32) -> Vec<Tri> {
    use PrimKind::*;
    match kind {
        Box => prim::cube(),
        Cylinder => prim::cylinder(sides),
        Sphere => prim::sphere(sides),
        Cone => prim::cone(sides, ratio),
        Pyramid => prim::pyramid(),
        Roof => prim::roof(),
        Wedge => prim::wedge(),
        HalfSphere => prim::half_sphere(sides),
        Torus => prim::torus(sides, ratio),
        Tube => prim::tube(sides, ratio),
        Polygon => prim::polygon(sides),
        Star => prim::star(sides, ratio),
    }
}

type PrimCache = Mutex<HashMap<(PrimKind, u32, u32), (Arc<Mesh>, Vec3)>>;

/// Normalized primitive mesh plus its natural (pre-normalization) extents.
pub fn prim_mesh(kind: PrimKind, sides: u32, ratio: f32) -> (Arc<Mesh>, Vec3) {
    static CACHE: OnceLock<PrimCache> = OnceLock::new();
    let key = (kind, sides, ratio.to_bits());
    let mut cache = CACHE.get_or_init(Default::default).lock().unwrap();
    if let Some(e) = cache.get(&key) {
        return e.clone();
    }
    let raw = Mesh::new(prim_raw(kind, sides, ratio));
    let (mn, mx) = (raw.bmin, raw.bmax);
    let ext = (mx - mn).max(Vec3::splat(1e-6));
    let center = Vec3::new((mn.x + mx.x) * 0.5, (mn.y + mx.y) * 0.5, mn.z);
    let m = Mat4::from_scale(1.0 / ext) * Mat4::from_translation(-center);
    let entry = (Arc::new(raw.transformed(m)), ext);
    cache.insert(key, entry.clone());
    entry
}

pub fn euler_quat(rot_deg: Vec3) -> Quat {
    Quat::from_euler(
        EulerRot::ZYX,
        rot_deg.z.to_radians(),
        rot_deg.y.to_radians(),
        rot_deg.x.to_radians(),
    )
}

pub fn quat_euler(q: Quat) -> Vec3 {
    let (z, y, x) = q.normalize().to_euler(EulerRot::ZYX);
    let clean = |a: f32| {
        let d = (a.to_degrees() * 1000.0).round() / 1000.0;
        if d == 0.0 {
            0.0
        } else {
            d
        }
    };
    Vec3::new(clean(x), clean(y), clean(z))
}

#[derive(Clone, Serialize, Deserialize)]
pub enum ShapeKind {
    Prim { kind: PrimKind, sides: u32, ratio: f32 },
    /// Children keep their own data; `mats[i]` places child i inside the
    /// group's unit frame.
    Group { children: Vec<Shape>, mats: Vec<[f32; 16]> },
    /// Imported mesh, normalized into the unit box (9 floats per triangle).
    Imported { verts: Vec<f32> },
    /// Extruded text in a TrueType font (file name in the system font folder).
    Text { text: String, font: String },
    /// Extruded 2D outline (SVG import or sketch): closed rings in mm; nesting makes holes.
    Outline { rings: Vec<Vec<[f32; 2]>> },
    /// Parametric part (gear, bolt, hinge, ...) rebuilt from its numbers.
    Gen { gen: crate::generators::GenKind, params: Vec<f32> },
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Shape {
    pub id: u64,
    pub name: String,
    pub kind: ShapeKind,
    pub pos: Vec3,
    /// Euler angles in degrees, applied X then Y then Z.
    pub rot: Vec3,
    pub size: Vec3,
    #[serde(default)]
    pub mirror: [bool; 3],
    pub color: [f32; 3],
    pub hole: bool,
    #[serde(default)]
    pub multicolor: bool,
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub hidden: bool,
    #[serde(skip)]
    pub mesh: Option<Arc<Mesh>>,
}

impl Shape {
    pub fn new_prim(id: u64, d: &PrimDef) -> Shape {
        let (mesh, ext) = prim_mesh(d.kind, d.sides, d.ratio);
        Shape {
            id,
            name: d.label.replace("Cyl.", "Cylinder"),
            kind: ShapeKind::Prim { kind: d.kind, sides: d.sides, ratio: d.ratio },
            pos: Vec3::ZERO,
            rot: Vec3::ZERO,
            size: (ext * 20.0).max(Vec3::splat(0.1)),
            mirror: [false; 3],
            color: d.color,
            hole: d.hole,
            multicolor: false,
            locked: false,
            hidden: false,
            mesh: Some(mesh),
        }
    }

    fn blank(id: u64, name: &str, kind: ShapeKind, size: Vec3, color: [f32; 3]) -> Shape {
        Shape {
            id,
            name: name.into(),
            kind,
            pos: Vec3::ZERO,
            rot: Vec3::ZERO,
            size,
            mirror: [false; 3],
            color,
            hole: false,
            multicolor: false,
            locked: false,
            hidden: false,
            mesh: None,
        }
    }

    /// Extruded text with letters `cap_height` mm tall (capitals) and `depth` mm thick.
    pub fn new_text(id: u64, text: &str, font: &str, cap_height: f32, depth: f32) -> Result<Shape, String> {
        let (mesh, ext) = crate::outline::text_mesh(text, font)?;
        let k = cap_height / 10.0;
        let mut s = Shape::blank(
            id,
            "Text",
            ShapeKind::Text { text: text.into(), font: font.into() },
            Vec3::new(ext.x * k, ext.y * k, depth).max(Vec3::splat(0.1)),
            [0.20, 0.35, 0.80],
        );
        s.mesh = Some(mesh);
        Ok(s)
    }

    /// Extruded outline at its natural size (rings in mm), `height` mm tall.
    pub fn new_outline(id: u64, name: &str, rings: Vec<Vec<[f32; 2]>>, height: f32) -> Result<Shape, String> {
        let (mesh, ext) = crate::outline::outline_mesh(&rings)?;
        let mut s = Shape::blank(
            id,
            name,
            ShapeKind::Outline { rings },
            Vec3::new(ext.x, ext.y, height).max(Vec3::splat(0.1)),
            [0.10, 0.62, 0.62],
        );
        s.mesh = Some(mesh);
        Ok(s)
    }

    /// Parametric part at its natural size in mm.
    pub fn new_gen(id: u64, gen: crate::generators::GenKind, params: Vec<f32>) -> Result<Shape, String> {
        let (mesh, ext) = crate::generators::gen_mesh(gen, &params)?;
        let mut s = Shape::blank(id, gen.label(), ShapeKind::Gen { gen, params }, ext.max(Vec3::splat(0.1)), gen.color());
        s.hole = gen.is_hole();
        if s.hole {
            s.color = HOLE_COLOR;
        }
        s.mesh = Some(mesh);
        Ok(s)
    }

    /// Natural width/height ratio of a text shape (for keeping letter proportions).
    pub fn text_aspect(&self) -> Option<f32> {
        match &self.kind {
            ShapeKind::Text { text, font } => crate::outline::text_mesh(text, font).ok().map(|(_, e)| e.x / e.y.max(1e-3)),
            _ => None,
        }
    }

    pub fn quat(&self) -> Quat {
        euler_quat(self.rot)
    }

    pub fn set_quat(&mut self, q: Quat) {
        self.rot = quat_euler(q);
    }

    pub fn scale(&self) -> Vec3 {
        let s = |m: bool| if m { -1.0 } else { 1.0 };
        self.size * Vec3::new(s(self.mirror[0]), s(self.mirror[1]), s(self.mirror[2]))
    }

    pub fn matrix(&self) -> Mat4 {
        Mat4::from_scale_rotation_translation(self.scale(), self.quat(), self.pos)
    }

    /// Rotation + translation only (millimetre local frame, origin at base centre).
    pub fn local_frame(&self) -> Mat4 {
        Mat4::from_rotation_translation(self.quat(), self.pos)
    }

    pub fn set_from_matrix(&mut self, m: Mat4) {
        let (s, q, t) = m.to_scale_rotation_translation();
        self.pos = t;
        self.size = s.abs().max(Vec3::splat(0.01));
        self.mirror = [s.x < 0.0, s.y < 0.0, s.z < 0.0];
        self.set_quat(q);
    }

    pub fn is_group(&self) -> bool {
        matches!(self.kind, ShapeKind::Group { .. })
    }

    pub fn uses_vertex_colors(&self) -> bool {
        self.is_group() && self.multicolor
    }

    pub fn invalidate(&mut self) {
        self.mesh = None;
    }

    pub fn ensure_mesh(&mut self) -> Arc<Mesh> {
        if let Some(m) = &self.mesh {
            return m.clone();
        }
        let g = self.matrix();
        let m = match &mut self.kind {
            ShapeKind::Prim { kind, sides, ratio } => prim_mesh(*kind, *sides, *ratio).0,
            ShapeKind::Imported { verts } => Arc::new(mesh_from_flat(verts)),
            ShapeKind::Text { text, font } => crate::outline::text_mesh(text, font)
                .or_else(|_| crate::outline::text_mesh(text, crate::outline::DEFAULT_FONT))
                .map(|r| r.0)
                .unwrap_or_else(|_| prim_mesh(PrimKind::Box, 0, 0.0).0),
            ShapeKind::Outline { rings } => crate::outline::outline_mesh(rings)
                .map(|r| r.0)
                .unwrap_or_else(|_| prim_mesh(PrimKind::Box, 0, 0.0).0),
            ShapeKind::Gen { gen, params } => crate::generators::gen_mesh(*gen, params)
                .or_else(|_| crate::generators::gen_mesh(*gen, &gen.defaults()))
                .map(|r| r.0)
                .unwrap_or_else(|_| prim_mesh(PrimKind::Box, 0, 0.0).0),
            ShapeKind::Group { children, mats } => {
                let worlds: Vec<Mat4> = mats.iter().map(|m| g * Mat4::from_cols_array(m)).collect();
                let (tris, _) = csg_children(children, &worlds);
                Arc::new(Mesh::new(tris).transformed(g.inverse()))
            }
        };
        self.mesh = Some(m.clone());
        m
    }

    /// The cached mesh; call `ensure_mesh` (or `Document::ensure_meshes`) first.
    pub fn mesh(&self) -> &Arc<Mesh> {
        self.mesh.as_ref().expect("shape mesh not built")
    }

    pub fn world_bbox(&self) -> (Vec3, Vec3) {
        self.mesh()
            .bbox_transformed(self.matrix())
            .unwrap_or((self.pos, self.pos))
    }

    pub fn reassign_ids(&mut self, next: &mut u64) {
        *next += 1;
        self.id = *next;
        if let ShapeKind::Group { children, .. } = &mut self.kind {
            for c in children {
                c.reassign_ids(next);
            }
        }
    }

    pub fn max_id(&self) -> u64 {
        let mut m = self.id;
        if let ShapeKind::Group { children, .. } = &self.kind {
            for c in children {
                m = m.max(c.max_id());
            }
        }
        m
    }
}

/// Union all solid children, union all holes, subtract. Returns world-space
/// triangles and whether every child was a hole (then the result is a hole).
pub fn csg_children(children: &mut [Shape], worlds: &[Mat4]) -> (Vec<Tri>, bool) {
    let mut solids: Vec<Vec<Tri>> = Vec::new();
    let mut holes: Vec<Vec<Tri>> = Vec::new();
    let mut first_color = None;
    for (c, w) in children.iter_mut().zip(worlds) {
        if c.hidden {
            continue;
        }
        let wm = c.ensure_mesh().transformed(*w);
        let vc = c.uses_vertex_colors();
        let col = c.color;
        let tris: Vec<Tri> = wm
            .tris
            .iter()
            .map(|t| {
                let mut t = *t;
                if !vc {
                    t.color = col;
                }
                t
            })
            .collect();
        if c.hole {
            holes.push(tris);
        } else {
            first_color.get_or_insert(col);
            solids.push(tris);
        }
    }
    csg::run_big_stack(move || {
        let mut acc = Vec::new();
        for s in solids {
            acc = csg::union(acc, csg::from_tris(&s));
        }
        let mut h = Vec::new();
        for s in holes {
            h = csg::union(h, csg::from_tris(&s));
        }
        match first_color {
            None => (csg::to_tris(&h), true),
            Some(c) => {
                // cut faces take the colour of the solid
                for p in &mut h {
                    p.color = c;
                }
                (csg::to_tris(&csg::subtract(acc, h)), false)
            }
        }
    })
}

#[derive(Clone, Serialize, Deserialize, Default)]
pub struct Document {
    pub shapes: Vec<Shape>,
    pub next_id: u64,
}

impl Document {
    pub fn alloc_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    pub fn find(&self, id: u64) -> Option<&Shape> {
        self.shapes.iter().find(|s| s.id == id)
    }

    pub fn find_mut(&mut self, id: u64) -> Option<&mut Shape> {
        self.shapes.iter_mut().find(|s| s.id == id)
    }

    pub fn ensure_meshes(&mut self) {
        for s in &mut self.shapes {
            s.ensure_mesh();
        }
    }

    /// Fix up ids after loading a file.
    pub fn normalize_ids(&mut self) {
        let m = self.shapes.iter().map(|s| s.max_id()).max().unwrap_or(0);
        self.next_id = self.next_id.max(m);
    }

    /// Group the given top-level shapes. Returns the new group's id.
    pub fn group(&mut self, ids: &[u64]) -> Option<u64> {
        let mut children = Vec::new();
        let mut insert_at = usize::MAX;
        let mut i = 0;
        while i < self.shapes.len() {
            if ids.contains(&self.shapes[i].id) {
                insert_at = insert_at.min(i);
                children.push(self.shapes.remove(i));
            } else {
                i += 1;
            }
        }
        if children.len() < 2 {
            // put them back untouched
            for (k, c) in children.into_iter().enumerate() {
                self.shapes.insert(insert_at + k, c);
            }
            return None;
        }
        let worlds: Vec<Mat4> = children.iter().map(|c| c.matrix()).collect();
        let (tris, all_holes) = csg_children(&mut children, &worlds);
        let mesh = Mesh::new(tris);
        let (mn, mx) = mesh.bbox().unwrap_or_else(|| {
            let mut b = None;
            for c in &children {
                b = Some(bbox_union(b, c.world_bbox()));
            }
            b.unwrap()
        });
        let size = (mx - mn).max(Vec3::splat(0.01));
        let pos = Vec3::new((mn.x + mx.x) * 0.5, (mn.y + mx.y) * 0.5, mn.z);
        let g = Mat4::from_scale_rotation_translation(size, Quat::IDENTITY, pos);
        let gi = g.inverse();
        let mats = worlds.iter().map(|w| (gi * *w).to_cols_array()).collect();
        let color = children
            .iter()
            .find(|c| !c.hole)
            .map(|c| c.color)
            .unwrap_or(HOLE_COLOR);
        let multicolor = children
            .iter()
            .filter(|c| !c.hole)
            .any(|c| c.color != color || c.uses_vertex_colors());
        let id = self.alloc_id();
        let shape = Shape {
            id,
            name: "Group".into(),
            kind: ShapeKind::Group { children, mats },
            pos,
            rot: Vec3::ZERO,
            size,
            mirror: [false; 3],
            color,
            hole: all_holes,
            multicolor,
            locked: false,
            hidden: false,
            mesh: Some(Arc::new(mesh.transformed(gi))),
        };
        self.shapes.insert(insert_at.min(self.shapes.len()), shape);
        Some(id)
    }

    /// Ungroup a top-level group; returns the ids of the released children.
    pub fn ungroup(&mut self, id: u64) -> Vec<u64> {
        let Some(idx) = self.shapes.iter().position(|s| s.id == id) else {
            return vec![];
        };
        if !self.shapes[idx].is_group() {
            return vec![id];
        }
        let group = self.shapes.remove(idx);
        let g = group.matrix();
        let mut out = Vec::new();
        if let ShapeKind::Group { children, mats } = group.kind {
            for (k, (mut c, m)) in children.into_iter().zip(mats).enumerate() {
                c.set_from_matrix(g * Mat4::from_cols_array(&m));
                out.push(c.id);
                self.shapes.insert(idx + k, c);
            }
        }
        out
    }

    /// Add a mesh given as world-space triangles (e.g. from STL import).
    pub fn add_imported(&mut self, name: &str, tris: &[[Vec3; 3]]) -> Option<u64> {
        let mut mn = Vec3::splat(f32::INFINITY);
        let mut mx = Vec3::splat(f32::NEG_INFINITY);
        for t in tris {
            for p in t {
                mn = mn.min(*p);
                mx = mx.max(*p);
            }
        }
        if tris.is_empty() || !mn.is_finite() {
            return None;
        }
        let size = (mx - mn).max(Vec3::splat(0.01));
        let base = Vec3::new((mn.x + mx.x) * 0.5, (mn.y + mx.y) * 0.5, mn.z);
        let mut verts = Vec::with_capacity(tris.len() * 9);
        for t in tris {
            for p in t {
                let q = (*p - base) / size;
                verts.extend_from_slice(&[q.x, q.y, q.z]);
            }
        }
        let id = self.alloc_id();
        let mut s = Shape {
            id,
            name: name.into(),
            kind: ShapeKind::Imported { verts },
            pos: Vec3::ZERO,
            rot: Vec3::ZERO,
            size,
            mirror: [false; 3],
            color: [0.35, 0.65, 0.85],
            hole: false,
            multicolor: false,
            locked: false,
            hidden: false,
            mesh: None,
        };
        s.ensure_mesh();
        self.shapes.push(s);
        Some(id)
    }

    /// World-space triangles of everything that would be printed.
    pub fn export_tris(&self) -> Vec<[Vec3; 3]> {
        let mut out = Vec::new();
        for s in &self.shapes {
            if s.hidden || s.hole {
                continue;
            }
            let m = s.matrix();
            let flip = m.determinant() < 0.0;
            for t in &s.mesh().tris {
                let mut p = t.v.map(|v| m.transform_point3(v.pos));
                if flip {
                    p.swap(1, 2);
                }
                out.push(p);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_box_with_hole_and_ungroup() {
        let mut doc = Document::default();
        let a = doc.alloc_id();
        let mut solid = Shape::new_prim(a, &PALETTE[2]); // Box 20^3
        solid.pos = Vec3::ZERO;
        let b = doc.alloc_id();
        let mut hole = Shape::new_prim(b, &PALETTE[0]); // Box hole
        hole.size = Vec3::new(10.0, 30.0, 30.0);
        hole.pos = Vec3::new(10.0, 0.0, -5.0); // removes x in [5,10]
        doc.shapes.push(solid);
        doc.shapes.push(hole);
        let g = doc.group(&[a, b]).unwrap();
        let gs = doc.find(g).unwrap();
        assert!(!gs.hole);
        assert!((gs.size - Vec3::new(15.0, 20.0, 20.0)).length() < 1e-3, "{:?}", gs.size);
        let vol = gs.mesh().transformed(gs.matrix()).volume();
        assert!((vol - 15.0 * 20.0 * 20.0).abs() < 0.5, "vol {vol}");
        // rebuilding from children (as after load) gives the same result
        let mut copy = gs.clone();
        copy.invalidate();
        let v2 = copy.ensure_mesh().transformed(copy.matrix()).volume();
        assert!((v2 - vol).abs() < 0.5);
        let ids = doc.ungroup(g);
        assert_eq!(ids, vec![a, b]);
        let h = doc.find(b).unwrap();
        assert!((h.pos - Vec3::new(10.0, 0.0, -5.0)).length() < 1e-3);
        assert!((h.size - Vec3::new(10.0, 30.0, 30.0)).length() < 1e-3);
    }

    #[test]
    fn serde_roundtrip() {
        let mut doc = Document::default();
        let id = doc.alloc_id();
        doc.shapes.push(Shape::new_prim(id, &PALETTE[4]));
        let s = serde_json::to_string(&doc).unwrap();
        let mut back: Document = serde_json::from_str(&s).unwrap();
        back.ensure_meshes();
        assert_eq!(back.shapes.len(), 1);
    }
}
