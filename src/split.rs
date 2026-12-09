//! Splitting a part that is too big for the printer into pieces that join again: a cut plane
//! across one axis, and a joint on the cut faces (dowel pin holes, a sliding dovetail, or bolted
//! ears). The clearances come from the measured fit (`printer::Fit`).

use crate::csg::{self, Poly};
use crate::mesh::{Tri, Vertex};
use crate::print::T3;
use crate::printer::Fit;
use glam::Vec3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Joint {
    /// Flat faces only: glue them.
    Plain,
    /// Holes for steel dowel pins in both faces.
    #[default]
    Dowels,
    /// A dovetail tenon on piece 1 that slides into a slot in piece 2.
    Dovetail,
    /// An ear on each side of each piece, bolted together.
    Bolts,
}

impl Joint {
    pub const ALL: [Joint; 4] = [Joint::Dowels, Joint::Dovetail, Joint::Bolts, Joint::Plain];

    pub fn label(self) -> &'static str {
        match self {
            Joint::Plain => "None (glue)",
            Joint::Dowels => "Dowel pins",
            Joint::Dovetail => "Dovetail",
            Joint::Bolts => "Bolted ears",
        }
    }

    /// The pin diameter or the bolt size used when none is given.
    pub fn default_size(self) -> f32 {
        match self {
            Joint::Dowels => 4.0,
            Joint::Bolts => 3.0,
            _ => 0.0,
        }
    }

    /// What the size means, if the joint has one.
    pub fn size_label(self) -> Option<&'static str> {
        match self {
            Joint::Dowels => Some("Pin diameter"),
            Joint::Bolts => Some("Bolt (M)"),
            _ => None,
        }
    }
}

const DOWEL_LENGTHS: [f32; 8] = [8.0, 10.0, 12.0, 16.0, 20.0, 24.0, 30.0, 40.0];
const SCREW_LENGTHS: [f32; 13] = [6.0, 8.0, 10.0, 12.0, 16.0, 20.0, 25.0, 30.0, 35.0, 40.0, 45.0, 50.0, 60.0];

/// The two pieces of a split and the parts to buy that join them.
pub struct Pieces {
    /// The low side of the cut (with the dovetail tenon).
    pub a: Vec<T3>,
    pub b: Vec<T3>,
    pub hardware: Vec<String>,
}

type P2 = [f32; 2];

fn bounds(tris: &[T3]) -> Option<(Vec3, Vec3)> {
    let mut it = tris.iter().flatten();
    let first = *it.next()?;
    Some(it.fold((first, first), |(lo, hi), p| (lo.min(*p), hi.max(*p))))
}

/// The outline where the plane `axis k = at` cuts the part, as segments in the axes (k+1, k+2).
fn section(tris: &[T3], k: usize, at: f32) -> Vec<[P2; 2]> {
    let (i, j) = ((k + 1) % 3, (k + 2) % 3);
    let mut out = vec![];
    for p in tris {
        let d: Vec<f32> = p.iter().map(|q| q[k] - at).collect();
        let mut hits: Vec<P2> = vec![];
        for e in 0..3 {
            let (a, b) = (e, (e + 1) % 3);
            if (d[a] < 0.0) != (d[b] < 0.0) {
                let s = d[a] / (d[a] - d[b]);
                let q = p[a] + (p[b] - p[a]) * s;
                hits.push([q[i], q[j]]);
            }
        }
        if hits.len() == 2 {
            out.push([hits[0], hits[1]]);
        }
    }
    out
}

fn inside(p: P2, segs: &[[P2; 2]]) -> bool {
    let mut n = 0;
    for [a, b] in segs {
        if (a[1] > p[1]) != (b[1] > p[1]) {
            let x = a[0] + (p[1] - a[1]) * (b[0] - a[0]) / (b[1] - a[1]);
            if x > p[0] {
                n += 1;
            }
        }
    }
    n % 2 == 1
}

fn dist_to_seg(p: P2, [a, b]: [P2; 2]) -> f32 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let l2 = dx * dx + dy * dy;
    let t = if l2 < 1e-12 { 0.0 } else { (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / l2).clamp(0.0, 1.0) };
    let (x, y) = (a[0] + dx * t - p[0], a[1] + dy * t - p[1]);
    (x * x + y * y).sqrt()
}

fn seg_bounds(segs: &[[P2; 2]]) -> (P2, P2) {
    let mut lo = [f32::MAX; 2];
    let mut hi = [f32::MIN; 2];
    for s in segs {
        for p in s {
            for c in 0..2 {
                lo[c] = lo[c].min(p[c]);
                hi[c] = hi[c].max(p[c]);
            }
        }
    }
    (lo, hi)
}

/// Places for pins of radius `clear` (hole plus wall) inside the section: two as far apart as
/// possible, or one when the section is too small for two.
fn pin_spots(segs: &[[P2; 2]], clear: f32) -> Vec<P2> {
    let (lo, hi) = seg_bounds(segs);
    let step = ((hi[0] - lo[0]).max(hi[1] - lo[1]) / 40.0).max(0.25);
    let mut ok = vec![];
    let mut y = lo[1] + step / 2.0;
    while y < hi[1] {
        let mut x = lo[0] + step / 2.0;
        while x < hi[0] {
            let p = [x, y];
            if inside(p, segs) && segs.iter().all(|s| dist_to_seg(p, *s) >= clear) {
                ok.push(p);
            }
            x += step;
        }
        y += step;
    }
    if ok.is_empty() {
        return ok;
    }
    let d2 = |a: P2, b: P2| (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2);
    let mut best = (0.0, 0, 0);
    for a in 0..ok.len() {
        for b in a + 1..ok.len() {
            let d = d2(ok[a], ok[b]);
            if d > best.0 {
                best = (d, a, b);
            }
        }
    }
    if best.0.sqrt() >= 2.0 * clear {
        return vec![ok[best.1], ok[best.2]];
    }
    // one pin, in the middle of the places it fits
    let c = ok.iter().fold([0.0, 0.0], |s, p| [s[0] + p[0], s[1] + p[1]]);
    let c = [c[0] / ok.len() as f32, c[1] / ok.len() as f32];
    let one = ok.iter().copied().min_by(|a, b| d2(*a, c).total_cmp(&d2(*b, c))).expect("not empty");
    vec![one]
}

fn to_tris(t: &[T3]) -> Vec<Tri> {
    t.iter()
        .map(|t| {
            let n = crate::print::normal(t);
            Tri { v: t.map(|p| Vertex { pos: p, normal: n }), color: [1.0; 3] }
        })
        .collect()
}

/// A prism along world axis `k` from `w0` to `w1`, its outline given in the axes (k+1, k+2).
fn along_axis(k: usize, outline: &[P2], w0: f32, w1: f32) -> Result<Vec<Poly>, String> {
    let t = crate::outline::extrude_rings(&[outline.to_vec()])?;
    let (i, j) = ((k + 1) % 3, (k + 2) % 3);
    // (u, v, w) -> axes (i, j, k) is a cyclic permutation, so the faces keep pointing outwards
    let map = |p: Vec3| {
        let mut w = Vec3::ZERO;
        w[i] = p.x;
        w[j] = p.y;
        w[k] = w0 + p.z * (w1 - w0);
        w
    };
    let out: Vec<T3> = t.iter().map(|t| t.v.map(|v| map(v.pos))).collect();
    Ok(csg::from_tris(&to_tris(&out)))
}

fn circle_at(c: P2, r: f32) -> Vec<P2> {
    let n = ((r * 8.0).ceil() as usize).clamp(24, 48);
    (0..n).map(|s| {
        let a = std::f32::consts::TAU * s as f32 / n as f32;
        [c[0] + r * a.cos(), c[1] + r * a.sin()]
    }).collect()
}

fn rect(lo: P2, hi: P2) -> Vec<P2> {
    vec![lo, [hi[0], lo[1]], hi, [lo[0], hi[1]]]
}

fn fmt(v: f32) -> String {
    let s = format!("{:.1}", v);
    s.trim_end_matches(".0").to_string()
}

/// Cuts the part (world triangles) across axis `k` (0 = X, 1 = Y, 2 = Z) at `at` mm and adds
/// the joint. `size` is the pin diameter or the bolt's M size.
pub fn split(tris: &[T3], k: usize, at: f32, joint: Joint, size: f32, fit: Fit) -> Result<Pieces, String> {
    let (lo, hi) = bounds(tris).ok_or("the part is empty")?;
    if at <= lo[k] + 1.0 || at >= hi[k] - 1.0 {
        return Err(format!("the cut must be inside the part: {} between {} and {}", ["X", "Y", "Z"][k], fmt(lo[k] + 1.0), fmt(hi[k] - 1.0)));
    }
    // the section a hair to the side, so faces lying in the cut plane are not counted
    let segs = section(tris, k, at + 1e-3);
    if segs.len() < 3 && joint != Joint::Plain {
        return Err("the cut plane does not go through the part".into());
    }
    let src = to_tris(tris);
    let fit_c = fit;
    let r = csg::run_big_stack(move || split_csg(src, segs, lo, hi, k, at, joint, size, fit_c));
    let (a, b, hardware) = r?;
    let t3 = |t: Vec<Tri>| -> Vec<T3> { t.iter().map(|t| t.v.map(|v| v.pos)).collect() };
    let (a, b) = (t3(a), t3(b));
    if a.is_empty() || b.is_empty() {
        return Err("the cut misses the part".into());
    }
    // weld the cut seams so each piece is one closed surface
    let tidy = |t: Vec<T3>| -> Vec<T3> {
        let (w, _, after) = crate::print::repair(&t);
        if after.ok() { crate::print::welded_tris(&w) } else { t }
    };
    Ok(Pieces { a: tidy(a), b: tidy(b), hardware })
}

#[allow(clippy::too_many_arguments)]
fn split_csg(src: Vec<Tri>, segs: Vec<[P2; 2]>, lo: Vec3, hi: Vec3, k: usize, at: f32, joint: Joint, size: f32, fit: Fit) -> Result<(Vec<Tri>, Vec<Tri>, Vec<String>), String> {
    let whole = csg::from_tris(&src);
    let pad = 20.0;
    let half = |low: bool| -> Result<Vec<Poly>, String> {
        let (mut a, mut b) = (lo - Vec3::splat(pad), hi + Vec3::splat(pad));
        if low {
            b[k] = at;
        } else {
            a[k] = at;
        }
        let (i, j) = ((k + 1) % 3, (k + 2) % 3);
        along_axis(k, &rect([a[i], a[j]], [b[i], b[j]]), a[k], b[k])
    };
    let mut a = csg::intersect(whole.clone(), half(true)?);
    let mut b = csg::intersect(whole.clone(), half(false)?);
    let extra = fit.hole_offset;
    let mut hardware = vec![];
    match joint {
        Joint::Plain => {}
        Joint::Dowels => {
            let d = size;
            if d <= 0.0 {
                return Err("the pin diameter must be more than 0".into());
            }
            // a steel pin presses into a hole printed at its true size
            let hole = d + extra;
            let room = (at - lo[k]).min(hi[k] - at);
            let want = DOWEL_LENGTHS.iter().copied().find(|l| *l >= 3.0 * d).unwrap_or(40.0);
            let fits: Vec<f32> = DOWEL_LENGTHS.iter().copied().filter(|l| l / 2.0 + 1.5 <= room).collect();
            let pin_l = if want / 2.0 + 1.5 <= room { want } else { *fits.last().ok_or("the pieces are too short for dowel pins")? };
            let spots = pin_spots(&segs, hole / 2.0 + (d * 0.5).max(1.6));
            if spots.is_empty() {
                return Err(format!("the section is too thin for {} mm pins: use smaller pins, a dovetail or no joint", fmt(d)));
            }
            let depth = pin_l / 2.0 + 0.5;
            for p in &spots {
                let tool = along_axis(k, &circle_at(*p, hole / 2.0), at - depth, at + depth)?;
                a = csg::subtract(a, tool.clone());
                b = csg::subtract(b, tool);
                hardware.push(format!("{} x {} mm dowel pin", fmt(d), fmt(pin_l)));
            }
        }
        Joint::Dovetail => {
            let (slo, shi) = seg_bounds(&segs);
            // the tenon runs along the longer side of the section and spans the shorter one
            let run = if shi[0] - slo[0] >= shi[1] - slo[1] { 0 } else { 1 };
            let span = 1 - run;
            let s = shi[span] - slo[span];
            let c = (shi[span] + slo[span]) / 2.0;
            let (w0, w1) = (0.35 * s, 0.5 * s);
            let h = (0.4 * s).clamp(4.0, 15.0);
            if s < 10.0 {
                return Err("the section is too small for a dovetail (under 10 mm): use dowels or no joint".into());
            }
            if hi[k] - at < h + 2.0 {
                return Err("piece 2 is too short for the dovetail".into());
            }
            let gap = (fit.slide / 2.0 + 0.1).clamp(0.1, 0.4);
            // outline in (span, axis k), extruded along the run axis
            let run_axis = (k + 1 + run) % 3;
            let span_axis = (k + 1 + span) % 3;
            let to_world = |pts: Vec<P2>| -> Vec<P2> {
                let (i, j) = ((run_axis + 1) % 3, (run_axis + 2) % 3);
                pts.into_iter().map(|[q, w]| {
                    let mut v = [0.0; 3];
                    v[span_axis] = q;
                    v[k] = w;
                    [v[i], v[j]]
                }).collect()
            };
            let ring = |pts: Vec<P2>| {
                let mut r = to_world(pts);
                // keep the outline counter-clockwise in its own plane
                let area: f32 = (0..r.len()).map(|n| {
                    let (p, q) = (r[n], r[(n + 1) % r.len()]);
                    p[0] * q[1] - q[0] * p[1]
                }).sum();
                if area < 0.0 {
                    r.reverse();
                }
                r
            };
            let (r0, r1) = (slo[run] - 1.0, shi[run] + 1.0);
            let tenon = along_axis(run_axis, &ring(vec![[c - w0 / 2.0, at - 0.5], [c + w0 / 2.0, at - 0.5], [c + w1 / 2.0, at + h], [c - w1 / 2.0, at + h]]), r0, r1)?;
            let slot = along_axis(run_axis, &ring(vec![[c - w0 / 2.0 - gap, at - 1.0], [c + w0 / 2.0 + gap, at - 1.0], [c + w1 / 2.0 + gap, at + h + gap], [c - w1 / 2.0 - gap, at + h + gap]]), r0 - 1.0, r1 + 1.0)?;
            // the tenon keeps to the part's outline
            let tenon = csg::intersect(tenon, whole.clone());
            a = csg::union(a, tenon);
            b = csg::subtract(b, slot);
        }
        Joint::Bolts => {
            let mt = crate::printer::metric(size).ok_or_else(|| format!("unknown bolt size M{} (use M2 to M8)", fmt(size)))?;
            let (m, clearance, nut_s, nut_m, washer_d, washer_h) = (mt.d, mt.clearance, mt.nut_s, mt.nut_m, mt.washer_d, mt.washer_h);
            let e = washer_d.max(nut_s * 1.2) + 3.0;
            let t = (m * 2.0).max(5.0);
            let (slo, shi) = seg_bounds(&segs);
            let p = if shi[0] - slo[0] >= shi[1] - slo[1] { 0 } else { 1 };
            let q = 1 - p;
            // an ear past each end of the section, on the outline's furthest point
            for side in [1.0f32, -1.0] {
                let far = segs.iter().flat_map(|s| s.iter()).map(|x| x[p] * side).fold(f32::MIN, f32::max) * side;
                let near: Vec<f32> = segs.iter().flat_map(|s| s.iter()).filter(|x| (x[p] - far).abs() < 0.5).map(|x| x[q]).collect();
                let mid = (near.iter().copied().fold(f32::MAX, f32::min) + near.iter().copied().fold(f32::MIN, f32::max)) / 2.0;
                let mut e0 = [0.0; 2];
                let mut e1 = [0.0; 2];
                e0[p] = far - 3.0 * side;
                e1[p] = far + e * side;
                e0[q] = mid - e / 2.0;
                e1[q] = mid + e / 2.0;
                let (lo2, hi2) = ([e0[0].min(e1[0]), e0[1].min(e1[1])], [e0[0].max(e1[0]), e0[1].max(e1[1])]);
                let mut c = [0.0; 2];
                c[p] = far + e / 2.0 * side;
                c[q] = mid;
                let hole = along_axis(k, &circle_at(c, (clearance + extra) / 2.0), at - t - 1.0, at + t + 1.0)?;
                a = csg::subtract(csg::union(a, along_axis(k, &rect(lo2, hi2), at - t, at)?), hole.clone());
                b = csg::subtract(csg::union(b, along_axis(k, &rect(lo2, hi2), at, at + t)?), hole);
            }
            let need = 2.0 * t + 2.0 * washer_h + nut_m + 1.0;
            let l = SCREW_LENGTHS.iter().copied().find(|l| *l >= need).unwrap_or(60.0);
            for _ in 0..2 {
                hardware.push(format!("M{} x {} mm cap screw", fmt(m), fmt(l)));
                hardware.push(format!("M{} hex nut", fmt(m)));
            }
        }
    }
    Ok((csg::to_tris(&a), csg::to_tris(&b), hardware))
}

/// Where to cut a part so every piece fits the bed: cuts across its longest axis, evenly spaced,
/// leaving room for a dovetail tenon. Empty when it fits already.
pub fn suggest(tris: &[T3], bed: [f32; 3], margin: f32) -> (usize, Vec<f32>) {
    let Some((lo, hi)) = bounds(tris) else { return (0, vec![]) };
    let size = hi - lo;
    let k = if size.x >= size.y && size.x >= size.z { 0 } else if size.y >= size.z { 1 } else { 2 };
    let long = size[k];
    // the piece's other two sides must fit as well, in some orientation
    let mut beds = [bed[0] - 2.0 * margin, bed[1] - 2.0 * margin, bed[2]];
    beds.sort_by(|a, b| b.total_cmp(a));
    let mut sides = [size.x, size.y, size.z];
    sides.sort_by(|a, b| b.total_cmp(a));
    if sides.iter().zip(beds.iter()).all(|(s, b)| s <= b) {
        return (k, vec![]);
    }
    let limit = (bed[0].min(bed[1]) - 2.0 * margin - 16.0).max(20.0);
    let n = (long / limit).ceil().max(2.0) as usize;
    let cuts = (1..n).map(|i| ((lo[k] + long * i as f32 / n as f32) * 10.0).round() / 10.0).collect();
    (k, cuts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::printer::DEFAULT_FIT;

    /// A bar `len` long in X, 20 deep and 30 tall, centred on x = 0.
    fn bar(len: f32) -> Vec<T3> {
        let (mn, mx) = (Vec3::new(-len / 2.0, 0.0, 0.0), Vec3::new(len / 2.0, 20.0, 30.0));
        let p = |i: usize| Vec3::new(if i & 1 == 0 { mn.x } else { mx.x }, if i & 2 == 0 { mn.y } else { mx.y }, if i & 4 == 0 { mn.z } else { mx.z });
        let mut out = vec![];
        for (a, b, c, d) in [(0, 2, 3, 1), (4, 5, 7, 6), (0, 1, 5, 4), (2, 6, 7, 3), (0, 4, 6, 2), (1, 3, 7, 5)] {
            out.push([p(a), p(b), p(c)]);
            out.push([p(a), p(c), p(d)]);
        }
        out
    }

    fn volume(t: &[T3]) -> f32 {
        t.iter().map(|t| t[0].dot(t[1].cross(t[2])) / 6.0).sum()
    }

    fn closed(t: &[T3]) -> bool {
        crate::print::manifold_report(&crate::print::weld(t)).ok()
    }

    #[test]
    fn every_joint_gives_two_closed_pieces() {
        let g = bar(300.0);
        let whole = volume(&g);
        assert!((whole - 300.0 * 20.0 * 30.0).abs() < 1.0);
        for joint in Joint::ALL {
            let p = split(&g, 0, 10.0, joint, joint.default_size(), DEFAULT_FIT).unwrap_or_else(|e| panic!("{joint:?}: {e}"));
            assert!(closed(&p.a) && closed(&p.b), "{joint:?} pieces must be closed");
            let (la, ha) = bounds(&p.a).unwrap();
            let (lb, hb) = bounds(&p.b).unwrap();
            assert!((la.x + 150.0).abs() < 1e-2 && (hb.x - 150.0).abs() < 1e-2, "{joint:?}");
            let (va, vb) = (volume(&p.a), volume(&p.b));
            match joint {
                Joint::Plain => {
                    assert!((va + vb - whole).abs() < whole * 1e-3, "{va} + {vb} vs {whole}");
                    assert!((ha.x - 10.0).abs() < 1e-2 && (lb.x - 10.0).abs() < 1e-2);
                }
                Joint::Dowels => {
                    assert_eq!(p.hardware, vec!["4 x 12 mm dowel pin".to_string(); 2], "two pins in a 20 x 30 section");
                    assert!(va + vb < whole);
                }
                Joint::Dovetail => {
                    assert!(ha.x > 14.0, "the tenon reaches into piece 2's side: {ha}");
                    let gap = whole - va - vb;
                    assert!(gap > 0.0 && gap < whole * 0.01, "{gap}");
                }
                Joint::Bolts => {
                    assert!(hb.y > 25.0 || hb.z > 35.0 || la.y < -5.0 || la.z < -5.0, "ears stick out: {la} {hb}");
                    assert_eq!(p.hardware.iter().filter(|h| h.contains("cap screw")).count(), 2);
                    assert_eq!(p.hardware.iter().filter(|h| *h == "M3 hex nut").count(), 2);
                }
            }
        }
        assert!(split(&g, 0, 149.5, Joint::Plain, 0.0, DEFAULT_FIT).is_err());
    }

    #[test]
    fn suggests_cuts_only_for_parts_too_big() {
        let bed = [256.0, 256.0, 256.0];
        assert!(suggest(&bar(200.0), bed, 5.0).1.is_empty());
        let (axis, cuts) = suggest(&bar(500.0), bed, 5.0);
        assert_eq!(axis, 0);
        assert_eq!(cuts, vec![-83.3, 83.3]);
        assert_eq!(suggest(&bar(300.0), bed, 5.0).1, vec![0.0]);
    }
}
