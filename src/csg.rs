//! Constructive solid geometry on polygon soups using BSP trees
//! (the classic csg.js algorithm by Evan Wallace, ported to Rust, f64 precision).

use crate::mesh::{Tri, Vertex};
use glam::DVec3;

const EPS: f64 = 1e-5;
const COPLANAR: u8 = 0;
const FRONT: u8 = 1;
const BACK: u8 = 2;
const SPANNING: u8 = 3;

#[derive(Clone, Copy, Debug)]
pub struct CVert {
    pub pos: DVec3,
    pub normal: DVec3,
}

impl CVert {
    fn lerp(&self, o: &CVert, t: f64) -> CVert {
        CVert {
            pos: self.pos.lerp(o.pos, t),
            normal: self.normal.lerp(o.normal, t),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Plane {
    pub n: DVec3,
    pub w: f64,
}

impl Plane {
    fn from_points(a: DVec3, b: DVec3, c: DVec3) -> Option<Plane> {
        let n = (b - a).cross(c - a);
        let l = n.length();
        if l < 1e-12 {
            return None;
        }
        let n = n / l;
        Some(Plane { n, w: n.dot(a) })
    }
    fn flip(&mut self) {
        self.n = -self.n;
        self.w = -self.w;
    }
}

#[derive(Clone, Debug)]
pub struct Poly {
    pub verts: Vec<CVert>,
    pub plane: Plane,
    pub color: [f32; 3],
}

impl Poly {
    pub fn new(verts: Vec<CVert>, color: [f32; 3]) -> Option<Poly> {
        let plane = Plane::from_points(verts[0].pos, verts[1].pos, verts[2].pos)?;
        Some(Poly { verts, plane, color })
    }
    fn flip(&mut self) {
        self.verts.reverse();
        for v in &mut self.verts {
            v.normal = -v.normal;
        }
        self.plane.flip();
    }
}

fn split(
    plane: &Plane,
    poly: Poly,
    cf: &mut Vec<Poly>,
    cb: &mut Vec<Poly>,
    f: &mut Vec<Poly>,
    b: &mut Vec<Poly>,
) {
    let mut ptype = 0u8;
    let types: Vec<u8> = poly
        .verts
        .iter()
        .map(|v| {
            let t = plane.n.dot(v.pos) - plane.w;
            let ty = if t < -EPS {
                BACK
            } else if t > EPS {
                FRONT
            } else {
                COPLANAR
            };
            ptype |= ty;
            ty
        })
        .collect();
    match ptype {
        COPLANAR => {
            if plane.n.dot(poly.plane.n) > 0.0 {
                cf.push(poly)
            } else {
                cb.push(poly)
            }
        }
        FRONT => f.push(poly),
        BACK => b.push(poly),
        _ => {
            let n = poly.verts.len();
            let mut fv = Vec::with_capacity(n + 1);
            let mut bv = Vec::with_capacity(n + 1);
            for i in 0..n {
                let j = (i + 1) % n;
                let (ti, tj) = (types[i], types[j]);
                let (vi, vj) = (&poly.verts[i], &poly.verts[j]);
                if ti != BACK {
                    fv.push(*vi);
                }
                if ti != FRONT {
                    bv.push(*vi);
                }
                if (ti | tj) == SPANNING {
                    let t = (plane.w - plane.n.dot(vi.pos)) / plane.n.dot(vj.pos - vi.pos);
                    let v = vi.lerp(vj, t);
                    fv.push(v);
                    bv.push(v);
                }
            }
            if fv.len() >= 3 {
                f.push(Poly { verts: fv, plane: poly.plane, color: poly.color });
            }
            if bv.len() >= 3 {
                b.push(Poly { verts: bv, plane: poly.plane, color: poly.color });
            }
        }
    }
}

#[derive(Default)]
struct Node {
    plane: Option<Plane>,
    front: Option<Box<Node>>,
    back: Option<Box<Node>>,
    polys: Vec<Poly>,
}

impl Node {
    fn new(polys: Vec<Poly>) -> Node {
        let mut n = Node::default();
        n.build(polys);
        n
    }

    fn invert(&mut self) {
        for p in &mut self.polys {
            p.flip();
        }
        if let Some(pl) = &mut self.plane {
            pl.flip();
        }
        if let Some(f) = &mut self.front {
            f.invert();
        }
        if let Some(b) = &mut self.back {
            b.invert();
        }
        std::mem::swap(&mut self.front, &mut self.back);
    }

    fn clip_polygons(&self, polys: Vec<Poly>) -> Vec<Poly> {
        let Some(plane) = self.plane else { return polys };
        let (mut f, mut b) = (Vec::new(), Vec::new());
        let (mut cf, mut cb) = (Vec::new(), Vec::new());
        for p in polys {
            split(&plane, p, &mut cf, &mut cb, &mut f, &mut b);
            f.append(&mut cf);
            b.append(&mut cb);
        }
        let mut f = match &self.front {
            Some(n) => n.clip_polygons(f),
            None => f,
        };
        if let Some(n) = &self.back {
            f.extend(n.clip_polygons(b));
        }
        f
    }

    fn clip_to(&mut self, bsp: &Node) {
        self.polys = bsp.clip_polygons(std::mem::take(&mut self.polys));
        if let Some(f) = &mut self.front {
            f.clip_to(bsp);
        }
        if let Some(b) = &mut self.back {
            b.clip_to(bsp);
        }
    }

    fn all_polygons(&self, out: &mut Vec<Poly>) {
        out.extend(self.polys.iter().cloned());
        if let Some(f) = &self.front {
            f.all_polygons(out);
        }
        if let Some(b) = &self.back {
            b.all_polygons(out);
        }
    }

    fn into_polygons(self) -> Vec<Poly> {
        let mut v = Vec::new();
        self.all_polygons(&mut v);
        v
    }

    fn build(&mut self, polys: Vec<Poly>) {
        if polys.is_empty() {
            return;
        }
        let plane = *self.plane.get_or_insert(polys[0].plane);
        let (mut f, mut b) = (Vec::new(), Vec::new());
        let (mut cf, mut cb) = (Vec::new(), Vec::new());
        for p in polys {
            split(&plane, p, &mut cf, &mut cb, &mut f, &mut b);
        }
        self.polys.append(&mut cf);
        self.polys.append(&mut cb);
        if !f.is_empty() {
            self.front.get_or_insert_with(Default::default).build(f);
        }
        if !b.is_empty() {
            self.back.get_or_insert_with(Default::default).build(b);
        }
    }
}

fn bbox(polys: &[Poly]) -> (DVec3, DVec3) {
    let mut mn = DVec3::splat(f64::INFINITY);
    let mut mx = DVec3::splat(f64::NEG_INFINITY);
    for p in polys {
        for v in &p.verts {
            mn = mn.min(v.pos);
            mx = mx.max(v.pos);
        }
    }
    (mn, mx)
}

fn overlap(a: &[Poly], b: &[Poly]) -> bool {
    let (amn, amx) = bbox(a);
    let (bmn, bmx) = bbox(b);
    (0..3).all(|k| amn[k] <= bmx[k] + EPS && bmn[k] <= amx[k] + EPS)
}

pub fn union(a: Vec<Poly>, b: Vec<Poly>) -> Vec<Poly> {
    if a.is_empty() {
        return b;
    }
    if b.is_empty() {
        return a;
    }
    if !overlap(&a, &b) {
        let mut a = a;
        a.extend(b);
        return a;
    }
    let mut a = Node::new(a);
    let mut b = Node::new(b);
    a.clip_to(&b);
    b.clip_to(&a);
    b.invert();
    b.clip_to(&a);
    b.invert();
    let bp = b.into_polygons();
    a.build(bp);
    a.into_polygons()
}

pub fn subtract(a: Vec<Poly>, b: Vec<Poly>) -> Vec<Poly> {
    if a.is_empty() || b.is_empty() || !overlap(&a, &b) {
        return a;
    }
    let mut a = Node::new(a);
    let mut b = Node::new(b);
    a.invert();
    a.clip_to(&b);
    b.clip_to(&a);
    b.invert();
    b.clip_to(&a);
    b.invert();
    let bp = b.into_polygons();
    a.build(bp);
    a.invert();
    a.into_polygons()
}

#[allow(dead_code)]
pub fn intersect(a: Vec<Poly>, b: Vec<Poly>) -> Vec<Poly> {
    if a.is_empty() || b.is_empty() || !overlap(&a, &b) {
        return Vec::new();
    }
    let mut a = Node::new(a);
    let mut b = Node::new(b);
    a.invert();
    b.clip_to(&a);
    b.invert();
    a.clip_to(&b);
    b.clip_to(&a);
    let bp = b.into_polygons();
    a.build(bp);
    a.invert();
    a.into_polygons()
}

pub fn from_tris(tris: &[Tri]) -> Vec<Poly> {
    tris.iter()
        .filter_map(|t| {
            Poly::new(
                t.v.iter()
                    .map(|v| CVert { pos: v.pos.as_dvec3(), normal: v.normal.as_dvec3() })
                    .collect(),
                t.color,
            )
        })
        .collect()
}

pub fn to_tris(polys: &[Poly]) -> Vec<Tri> {
    let mut out = Vec::new();
    for p in polys {
        let vt = |v: &CVert| Vertex { pos: v.pos.as_vec3(), normal: v.normal.as_vec3() };
        for i in 1..p.verts.len().saturating_sub(1) {
            let (a, b, c) = (&p.verts[0], &p.verts[i], &p.verts[i + 1]);
            if (b.pos - a.pos).cross(c.pos - a.pos).length_squared() < 1e-18 {
                continue;
            }
            out.push(Tri { v: [vt(a), vt(b), vt(c)], color: p.color });
        }
    }
    out
}

/// BSP recursion can get deep; run CSG work on a thread with a big stack.
pub fn run_big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .name("csg".into())
        .stack_size(256 << 20)
        .spawn(f)
        .expect("spawn csg thread")
        .join()
        .expect("csg thread panicked")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::Mesh;
    use crate::primitives;
    use glam::{Mat4, Vec3};

    fn cube_at(offset: Vec3, size: f32) -> Vec<Poly> {
        let m = Mat4::from_translation(offset) * Mat4::from_scale(Vec3::splat(size));
        from_tris(&Mesh::new(primitives::cube()).transformed(m).tris)
    }

    fn vol(p: &[Poly]) -> f32 {
        Mesh::new(to_tris(p)).volume()
    }

    #[test]
    fn subtract_half_overlap() {
        let a = cube_at(Vec3::ZERO, 2.0);
        let b = cube_at(Vec3::new(1.0, 0.0, 0.0), 2.0);
        let r = run_big_stack(move || subtract(a, b));
        assert!((vol(&r) - 4.0).abs() < 1e-3, "volume {}", vol(&r));
    }

    #[test]
    fn union_overlap() {
        let a = cube_at(Vec3::ZERO, 2.0);
        let b = cube_at(Vec3::new(1.0, 0.0, 0.0), 2.0);
        let r = run_big_stack(move || union(a, b));
        assert!((vol(&r) - 12.0).abs() < 1e-3, "volume {}", vol(&r));
    }

    #[test]
    fn intersect_overlap() {
        let a = cube_at(Vec3::ZERO, 2.0);
        let b = cube_at(Vec3::new(1.0, 0.0, 0.0), 2.0);
        let r = run_big_stack(move || intersect(a, b));
        assert!((vol(&r) - 4.0).abs() < 1e-3, "volume {}", vol(&r));
    }

    #[test]
    fn primitives_are_closed_and_outward() {
        let shapes: Vec<(&str, Vec<Tri>)> = vec![
            ("cube", primitives::cube()),
            ("cylinder", primitives::cylinder(32)),
            ("polygon", primitives::polygon(6)),
            ("star", primitives::star(5, 0.45)),
            ("roof", primitives::roof()),
            ("wedge", primitives::wedge()),
            ("pyramid", primitives::pyramid()),
            ("cone", primitives::cone(32, 0.0)),
            ("frustum", primitives::cone(32, 0.5)),
            ("sphere", primitives::sphere(24)),
            ("half_sphere", primitives::half_sphere(24)),
            ("torus", primitives::torus(32, 0.5)),
            ("tube", primitives::tube(32, 0.2)),
        ];
        for (name, t) in shapes {
            let v = Mesh::new(t).volume();
            assert!(v > 0.01, "{name} volume {v}");
        }
        assert!((Mesh::new(primitives::cube()).volume() - 1.0).abs() < 1e-5);
        assert!((Mesh::new(primitives::roof()).volume() - 0.5).abs() < 1e-5);
        assert!((Mesh::new(primitives::pyramid()).volume() - 1.0 / 3.0).abs() < 1e-5);
    }
}
