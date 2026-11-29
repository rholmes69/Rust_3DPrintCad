//! Raw geometry generators for the basic shapes. Each returns a closed,
//! outward-facing triangle soup; `scene::prim_mesh` normalizes it into the unit
//! box (x,y in [-0.5,0.5], z in [0,1]).

use crate::mesh::{Tri, Vertex};
use glam::{Vec2, Vec3};
use std::f32::consts::{FRAC_PI_2, PI, TAU};

struct B {
    tris: Vec<Tri>,
    /// For convex solids: a point inside, used to force outward winding.
    interior: Option<Vec3>,
}

impl B {
    fn new(interior: Option<Vec3>) -> Self {
        Self { tris: Vec::new(), interior }
    }

    fn push(&mut self, mut v: [Vertex; 3]) -> bool {
        let n = (v[1].pos - v[0].pos).cross(v[2].pos - v[0].pos);
        if n.length_squared() < 1e-14 {
            return false;
        }
        if let Some(ip) = self.interior {
            let c = (v[0].pos + v[1].pos + v[2].pos) / 3.0;
            if n.dot(c - ip) < 0.0 {
                v.swap(1, 2);
            }
        }
        self.tris.push(Tri { v, color: [1.0; 3] });
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn tri(&mut self, a: Vec3, na: Vec3, b: Vec3, nb: Vec3, c: Vec3, nc: Vec3) {
        self.push([
            Vertex { pos: a, normal: na },
            Vertex { pos: b, normal: nb },
            Vertex { pos: c, normal: nc },
        ]);
    }

    fn flat(&mut self, a: Vec3, b: Vec3, c: Vec3) {
        let z = Vec3::ZERO;
        if self.push([
            Vertex { pos: a, normal: z },
            Vertex { pos: b, normal: z },
            Vertex { pos: c, normal: z },
        ]) {
            let t = self.tris.last_mut().unwrap();
            let n = t.face_normal();
            for v in &mut t.v {
                v.normal = n;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn quad(&mut self, a: Vec3, na: Vec3, b: Vec3, nb: Vec3, c: Vec3, nc: Vec3, d: Vec3, nd: Vec3) {
        self.tri(a, na, b, nb, c, nc);
        self.tri(a, na, c, nc, d, nd);
    }

    fn quad_flat(&mut self, a: Vec3, b: Vec3, c: Vec3, d: Vec3) {
        self.flat(a, b, c);
        self.flat(a, c, d);
    }
}

fn v3(x: f32, y: f32, z: f32) -> Vec3 {
    Vec3::new(x, y, z)
}

pub fn cube() -> Vec<Tri> {
    let mut b = B::new(Some(v3(0.0, 0.0, 0.5)));
    let p = |x: f32, y: f32, z: f32| v3(x - 0.5, y - 0.5, z);
    b.quad_flat(p(0., 0., 0.), p(0., 1., 0.), p(1., 1., 0.), p(1., 0., 0.));
    b.quad_flat(p(0., 0., 1.), p(1., 0., 1.), p(1., 1., 1.), p(0., 1., 1.));
    b.quad_flat(p(0., 0., 0.), p(1., 0., 0.), p(1., 0., 1.), p(0., 0., 1.));
    b.quad_flat(p(1., 1., 0.), p(0., 1., 0.), p(0., 1., 1.), p(1., 1., 1.));
    b.quad_flat(p(1., 0., 0.), p(1., 1., 0.), p(1., 1., 1.), p(1., 0., 1.));
    b.quad_flat(p(0., 1., 0.), p(0., 0., 0.), p(0., 0., 1.), p(0., 1., 1.));
    b.tris
}

/// Extrude a CCW, star-shaped (about its vertex centroid) polygon from z=0 to z=1.
/// `smooth` gives radial normals (for circles centered at the origin).
pub fn extrude(poly: &[Vec2], smooth: bool) -> Vec<Tri> {
    let mut b = B::new(None);
    let n = poly.len();
    let c2 = poly.iter().copied().sum::<Vec2>() / n as f32;
    let (ct, cb) = (c2.extend(1.0), c2.extend(0.0));
    for i in 0..n {
        let (p, q) = (poly[i], poly[(i + 1) % n]);
        let (a, bb, c, d) = (p.extend(0.0), q.extend(0.0), q.extend(1.0), p.extend(1.0));
        if smooth {
            let np = p.normalize_or_zero().extend(0.0);
            let nq = q.normalize_or_zero().extend(0.0);
            b.quad(a, np, bb, nq, c, nq, d, np);
        } else {
            b.quad_flat(a, bb, c, d);
        }
        b.flat(ct, d, c);
        b.flat(cb, bb, a);
    }
    b.tris
}

fn circle(n: u32, r: f32, start: f32) -> Vec<Vec2> {
    (0..n)
        .map(|i| {
            let a = start + TAU * i as f32 / n as f32;
            Vec2::new(a.cos(), a.sin()) * r
        })
        .collect()
}

pub fn cylinder(n: u32) -> Vec<Tri> {
    extrude(&circle(n.max(3), 0.5, 0.0), true)
}

pub fn polygon(n: u32) -> Vec<Tri> {
    let n = n.max(3);
    extrude(&circle(n, 0.5, -FRAC_PI_2 + PI / n as f32), false)
}

pub fn star(points: u32, inner: f32) -> Vec<Tri> {
    let points = points.max(3);
    let pts: Vec<Vec2> = (0..points * 2)
        .map(|i| {
            let a = FRAC_PI_2 + PI * i as f32 / points as f32;
            let r = if i % 2 == 0 { 0.5 } else { 0.5 * inner.clamp(0.05, 0.99) };
            Vec2::new(a.cos(), a.sin()) * r
        })
        .collect();
    extrude(&pts, false)
}

/// Map an XY extrusion (z in [0,1]) so the profile lies in XZ and the depth runs along Y.
fn profile_to_xz(tris: Vec<Tri>) -> Vec<Tri> {
    let m = |p: Vec3| v3(p.x, 0.5 - p.z, p.y);
    let mn = |n: Vec3| v3(n.x, -n.z, n.y);
    tris.into_iter()
        .map(|t| Tri {
            v: t.v.map(|v| Vertex { pos: m(v.pos), normal: mn(v.normal) }),
            color: t.color,
        })
        .collect()
}

pub fn roof() -> Vec<Tri> {
    profile_to_xz(extrude(
        &[Vec2::new(-0.5, 0.0), Vec2::new(0.5, 0.0), Vec2::new(0.0, 1.0)],
        false,
    ))
}

pub fn wedge() -> Vec<Tri> {
    profile_to_xz(extrude(
        &[Vec2::new(-0.5, 0.0), Vec2::new(0.5, 0.0), Vec2::new(-0.5, 1.0)],
        false,
    ))
}

pub fn pyramid() -> Vec<Tri> {
    let mut b = B::new(Some(v3(0.0, 0.0, 0.25)));
    let c = [v3(-0.5, -0.5, 0.), v3(0.5, -0.5, 0.), v3(0.5, 0.5, 0.), v3(-0.5, 0.5, 0.)];
    let apex = v3(0.0, 0.0, 1.0);
    b.quad_flat(c[0], c[1], c[2], c[3]);
    for i in 0..4 {
        b.flat(c[i], c[(i + 1) % 4], apex);
    }
    b.tris
}

pub fn cone(n: u32, top_ratio: f32) -> Vec<Tri> {
    let n = n.max(3);
    let mut b = B::new(Some(v3(0.0, 0.0, 0.3)));
    let r0 = 0.5;
    let r1 = 0.5 * top_ratio.clamp(0.0, 1.0);
    let ang = |i: u32| TAU * i as f32 / n as f32;
    let nrm = |a: f32| v3(a.cos(), a.sin(), r0 - r1).normalize();
    for i in 0..n {
        let (a0, a1) = (ang(i), ang(i + 1));
        let p0 = v3(a0.cos() * r0, a0.sin() * r0, 0.0);
        let p1 = v3(a1.cos() * r0, a1.sin() * r0, 0.0);
        if r1 < 1e-4 {
            let apex = v3(0.0, 0.0, 1.0);
            b.tri(p0, nrm(a0), p1, nrm(a1), apex, nrm((a0 + a1) * 0.5));
        } else {
            let q0 = v3(a0.cos() * r1, a0.sin() * r1, 1.0);
            let q1 = v3(a1.cos() * r1, a1.sin() * r1, 1.0);
            b.quad(p0, nrm(a0), p1, nrm(a1), q1, nrm(a1), q0, nrm(a0));
            b.flat(v3(0.0, 0.0, 1.0), q0, q1);
        }
        b.flat(v3(0.0, 0.0, 0.0), p1, p0);
    }
    b.tris
}

pub fn sphere(n: u32) -> Vec<Tri> {
    let segs = n.max(6);
    let rings = (segs / 2).max(3);
    let center = v3(0.0, 0.0, 0.5);
    let mut b = B::new(Some(center));
    let p = |th: f32, ph: f32| {
        let nrm = v3(th.sin() * ph.cos(), th.sin() * ph.sin(), th.cos());
        (center + nrm * 0.5, nrm)
    };
    for r in 0..rings {
        let (t0, t1) = (PI * r as f32 / rings as f32, PI * (r + 1) as f32 / rings as f32);
        for s in 0..segs {
            let (f0, f1) = (TAU * s as f32 / segs as f32, TAU * (s + 1) as f32 / segs as f32);
            let (a, na) = p(t0, f0);
            let (bb, nb) = p(t1, f0);
            let (c, nc) = p(t1, f1);
            let (d, nd) = p(t0, f1);
            b.quad(a, na, bb, nb, c, nc, d, nd);
        }
    }
    b.tris
}

pub fn half_sphere(n: u32) -> Vec<Tri> {
    let segs = n.max(8);
    let rings = (segs / 4).max(2);
    let mut b = B::new(Some(v3(0.0, 0.0, 0.2)));
    let p = |th: f32, ph: f32| {
        let nrm = v3(th.sin() * ph.cos(), th.sin() * ph.sin(), th.cos());
        (nrm * 0.5, nrm)
    };
    for r in 0..rings {
        let t0 = FRAC_PI_2 * r as f32 / rings as f32;
        let t1 = FRAC_PI_2 * (r + 1) as f32 / rings as f32;
        for s in 0..segs {
            let (f0, f1) = (TAU * s as f32 / segs as f32, TAU * (s + 1) as f32 / segs as f32);
            let (a, na) = p(t0, f0);
            let (bb, nb) = p(t1, f0);
            let (c, nc) = p(t1, f1);
            let (d, nd) = p(t0, f1);
            b.quad(a, na, bb, nb, c, nc, d, nd);
            if r == rings - 1 {
                b.flat(Vec3::ZERO, c, bb);
            }
        }
    }
    b.tris
}

/// `ratio` in [0.1, 1]: tube radius relative to a quarter of the outer diameter.
pub fn torus(n: u32, ratio: f32) -> Vec<Tri> {
    let nu = n.max(6);
    let nv = (n / 2).max(8);
    let t = 0.25 * ratio.clamp(0.05, 1.0);
    let rr = 0.5 - t;
    let mut b = B::new(None);
    let p = |u: f32, v: f32| {
        let nrm = v3(v.cos() * u.cos(), v.cos() * u.sin(), v.sin());
        let pos = v3((rr + t * v.cos()) * u.cos(), (rr + t * v.cos()) * u.sin(), t * v.sin());
        (pos, nrm)
    };
    for i in 0..nu {
        let (u0, u1) = (TAU * i as f32 / nu as f32, TAU * (i + 1) as f32 / nu as f32);
        for j in 0..nv {
            let (w0, w1) = (TAU * j as f32 / nv as f32, TAU * (j + 1) as f32 / nv as f32);
            let (a, na) = p(u0, w0);
            let (bb, nb) = p(u1, w0);
            let (c, nc) = p(u1, w1);
            let (d, nd) = p(u0, w1);
            b.quad(a, na, bb, nb, c, nc, d, nd);
        }
    }
    b.tris
}

/// `wall` in (0,1): wall thickness as a fraction of the outer radius.
pub fn tube(n: u32, wall: f32) -> Vec<Tri> {
    let n = n.max(3);
    let ro = 0.5;
    let ri = 0.5 * (1.0 - wall.clamp(0.02, 0.98));
    let mut b = B::new(None);
    for i in 0..n {
        let (a0, a1) = (TAU * i as f32 / n as f32, TAU * (i + 1) as f32 / n as f32);
        let (c0, s0, c1, s1) = (a0.cos(), a0.sin(), a1.cos(), a1.sin());
        let n0 = v3(c0, s0, 0.0);
        let n1 = v3(c1, s1, 0.0);
        let o = |c: f32, s: f32, z: f32| v3(c * ro, s * ro, z);
        let q = |c: f32, s: f32, z: f32| v3(c * ri, s * ri, z);
        // outer wall
        b.quad(o(c0, s0, 0.), n0, o(c1, s1, 0.), n1, o(c1, s1, 1.), n1, o(c0, s0, 1.), n0);
        // inner wall (faces the axis)
        b.quad(q(c1, s1, 0.), -n1, q(c0, s0, 0.), -n0, q(c0, s0, 1.), -n0, q(c1, s1, 1.), -n1);
        // top and bottom rings
        b.quad_flat(o(c0, s0, 1.), o(c1, s1, 1.), q(c1, s1, 1.), q(c0, s0, 1.));
        b.quad_flat(o(c1, s1, 0.), o(c0, s0, 0.), q(c0, s0, 0.), q(c1, s1, 0.));
    }
    b.tris
}
