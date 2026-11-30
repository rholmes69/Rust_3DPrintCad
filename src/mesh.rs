//! Triangle mesh type shared by the renderer, CSG engine and exporters.

use glam::{Mat3, Mat4, Vec3};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_MESH_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug)]
pub struct Vertex {
    pub pos: Vec3,
    pub normal: Vec3,
}

#[derive(Clone, Copy, Debug)]
pub struct Tri {
    pub v: [Vertex; 3],
    pub color: [f32; 3],
}

impl Tri {
    pub fn face_normal(&self) -> Vec3 {
        (self.v[1].pos - self.v[0].pos)
            .cross(self.v[2].pos - self.v[0].pos)
            .normalize_or_zero()
    }
}

/// Immutable triangle mesh. Every mesh gets a unique id so the GPU cache can
/// key uploaded buffers by it.
#[derive(Debug)]
pub struct Mesh {
    pub id: u64,
    pub tris: Vec<Tri>,
    pub bmin: Vec3,
    pub bmax: Vec3,
}

impl Mesh {
    pub fn new(tris: Vec<Tri>) -> Self {
        let (bmin, bmax) = bbox_iter(tris.iter().flat_map(|t| t.v.iter().map(|v| v.pos)))
            .unwrap_or((Vec3::ZERO, Vec3::ZERO));
        Self {
            id: NEXT_MESH_ID.fetch_add(1, Ordering::Relaxed),
            tris,
            bmin,
            bmax,
        }
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.tris.is_empty()
    }

    /// Apply an affine transform. Normals use the inverse-transpose and the
    /// winding is flipped for mirroring transforms so faces stay outward.
    pub fn transformed(&self, m: Mat4) -> Mesh {
        let nm = Mat3::from_mat4(m).inverse().transpose();
        let flip = m.determinant() < 0.0;
        let tris = self
            .tris
            .iter()
            .map(|t| {
                let mut v = t.v.map(|v| Vertex {
                    pos: m.transform_point3(v.pos),
                    normal: (nm * v.normal).normalize_or_zero(),
                });
                if flip {
                    v.swap(1, 2);
                }
                Tri { v, color: t.color }
            })
            .collect();
        Mesh::new(tris)
    }

    pub fn bbox(&self) -> Option<(Vec3, Vec3)> {
        if self.tris.is_empty() {
            None
        } else {
            Some((self.bmin, self.bmax))
        }
    }

    pub fn bbox_transformed(&self, m: Mat4) -> Option<(Vec3, Vec3)> {
        bbox_iter(
            self.tris
                .iter()
                .flat_map(|t| t.v.iter().map(move |v| m.transform_point3(v.pos))),
        )
    }

    /// Nearest ray hit parameter (both faces count). `d` need not be unit length.
    pub fn raycast(&self, o: Vec3, d: Vec3) -> Option<f32> {
        self.raycast_face(o, d).map(|(t, _)| t)
    }

    /// Nearest hit parameter plus the face normal of the triangle that was hit.
    pub fn raycast_face(&self, o: Vec3, d: Vec3) -> Option<(f32, Vec3)> {
        if !ray_box(o, d, self.bmin - Vec3::splat(1e-4), self.bmax + Vec3::splat(1e-4)) {
            return None;
        }
        let mut best: Option<(f32, Vec3)> = None;
        for t in &self.tris {
            if let Some(h) = ray_tri(o, d, t.v[0].pos, t.v[1].pos, t.v[2].pos) {
                if best.map_or(true, |b| h < b.0) {
                    best = Some((h, t.face_normal()));
                }
            }
        }
        best
    }

    /// Signed volume (positive for a closed, outward-facing mesh).
    #[allow(dead_code)]
    pub fn volume(&self) -> f32 {
        self.tris
            .iter()
            .map(|t| t.v[0].pos.dot(t.v[1].pos.cross(t.v[2].pos)) / 6.0)
            .sum()
    }
}

pub fn bbox_iter(it: impl Iterator<Item = Vec3>) -> Option<(Vec3, Vec3)> {
    let mut r: Option<(Vec3, Vec3)> = None;
    for p in it {
        r = Some(match r {
            None => (p, p),
            Some((a, b)) => (a.min(p), b.max(p)),
        });
    }
    r
}

pub fn bbox_union(a: Option<(Vec3, Vec3)>, b: (Vec3, Vec3)) -> (Vec3, Vec3) {
    match a {
        None => b,
        Some((mn, mx)) => (mn.min(b.0), mx.max(b.1)),
    }
}

fn ray_box(o: Vec3, d: Vec3, mn: Vec3, mx: Vec3) -> bool {
    let mut tmin = f32::NEG_INFINITY;
    let mut tmax = f32::INFINITY;
    for k in 0..3 {
        if d[k].abs() < 1e-12 {
            if o[k] < mn[k] || o[k] > mx[k] {
                return false;
            }
        } else {
            let inv = 1.0 / d[k];
            let mut t0 = (mn[k] - o[k]) * inv;
            let mut t1 = (mx[k] - o[k]) * inv;
            if t0 > t1 {
                std::mem::swap(&mut t0, &mut t1);
            }
            tmin = tmin.max(t0);
            tmax = tmax.min(t1);
            if tmin > tmax {
                return false;
            }
        }
    }
    tmax >= 0.0
}

/// Möller–Trumbore, two-sided.
fn ray_tri(o: Vec3, d: Vec3, a: Vec3, b: Vec3, c: Vec3) -> Option<f32> {
    let e1 = b - a;
    let e2 = c - a;
    let p = d.cross(e2);
    let det = e1.dot(p);
    if det.abs() < 1e-12 {
        return None;
    }
    let inv = 1.0 / det;
    let s = o - a;
    let u = s.dot(p) * inv;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = s.cross(e1);
    let v = d.dot(q) * inv;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = e2.dot(q) * inv;
    (t > 1e-6).then_some(t)
}

/// Build a flat-shaded mesh from a flat list of xyz triples (9 floats / triangle).
pub fn mesh_from_flat(verts: &[f32]) -> Mesh {
    let tris = verts
        .chunks_exact(9)
        .filter_map(|c| {
            let a = Vec3::new(c[0], c[1], c[2]);
            let b = Vec3::new(c[3], c[4], c[5]);
            let d = Vec3::new(c[6], c[7], c[8]);
            let n = (b - a).cross(d - a);
            if n.length_squared() < 1e-20 {
                return None;
            }
            let n = n.normalize();
            Some(Tri {
                v: [
                    Vertex { pos: a, normal: n },
                    Vertex { pos: b, normal: n },
                    Vertex { pos: d, normal: n },
                ],
                color: [1.0; 3],
            })
        })
        .collect();
    Mesh::new(tris)
}
