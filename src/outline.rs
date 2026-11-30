//! 2D outlines extruded into solids: text (TrueType fonts), SVG files and sketches.
//!
//! An outline is a set of closed rings in millimetres. Nesting decides what is solid:
//! a ring inside an even number of other rings is an outer boundary, inside an odd number
//! it is a hole (the "O" in a letter, a window in an SVG logo).

use crate::mesh::{Mesh, Tri, Vertex};
use glam::{Mat4, Vec2, Vec3};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

pub type Ring = Vec<[f32; 2]>;

/// Fonts offered in the UI: (label, file name in the system fonts folder).
pub const FONTS: &[(&str, &str)] = &[
    ("Arial Bold", "arialbd.ttf"),
    ("Arial", "arial.ttf"),
    ("Bahnschrift", "bahnschrift.ttf"),
    ("Bookman Bold", "BOOKOSB.TTF"),
    ("Comic Sans", "comic.ttf"),
    ("Consolas", "consola.ttf"),
    ("Georgia Bold", "georgiab.ttf"),
    ("Impact", "impact.ttf"),
    ("Segoe UI", "segoeui.ttf"),
    ("Segoe UI Semibold", "seguisb.ttf"),
    ("Verdana", "verdana.ttf"),
];
pub const DEFAULT_FONT: &str = "arialbd.ttf";

/// Curve flattening: segments per Bézier.
const CURVE_STEPS: usize = 8;

// ------------------------------------------------------------------ geometry helpers

fn signed_area(r: &[[f32; 2]]) -> f32 {
    let n = r.len();
    (0..n).map(|i| {
        let (a, b) = (r[i], r[(i + 1) % n]);
        a[0] * b[1] - b[0] * a[1]
    })
    .sum::<f32>()
        * 0.5
}

fn point_in_ring(p: [f32; 2], r: &[[f32; 2]]) -> bool {
    let mut inside = false;
    let n = r.len();
    let mut j = n - 1;
    for i in 0..n {
        let (a, b) = (r[i], r[j]);
        if (a[1] > p[1]) != (b[1] > p[1]) && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0] {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// Drop duplicate / collinear points and the closing duplicate; rings under 3 points vanish.
pub fn clean_ring(r: &[[f32; 2]]) -> Option<Ring> {
    let mut out: Ring = Vec::with_capacity(r.len());
    for p in r {
        if out.last().is_none_or(|q| (q[0] - p[0]).abs() > 1e-5 || (q[1] - p[1]).abs() > 1e-5) {
            out.push(*p);
        }
    }
    while out.len() > 1 && {
        let (f, l) = (out[0], out[out.len() - 1]);
        (f[0] - l[0]).abs() < 1e-5 && (f[1] - l[1]).abs() < 1e-5
    } {
        out.pop();
    }
    // remove collinear points
    let mut changed = true;
    while changed && out.len() >= 3 {
        changed = false;
        let n = out.len();
        for i in 0..n {
            let (a, b, c) = (out[(i + n - 1) % n], out[i], out[(i + 1) % n]);
            let cross = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
            if cross.abs() < 1e-7 {
                out.remove(i);
                changed = true;
                break;
            }
        }
    }
    (out.len() >= 3 && signed_area(&out).abs() > 1e-6).then_some(out)
}

/// Group rings into (outer, holes) polygons by even-odd nesting.
fn nest(rings: &[Ring]) -> Vec<(Ring, Vec<Ring>)> {
    let depth: Vec<usize> = rings
        .iter()
        .enumerate()
        .map(|(i, r)| rings.iter().enumerate().filter(|(j, o)| *j != i && point_in_ring(r[0], o)).count())
        .collect();
    let mut polys: Vec<(Ring, Vec<Ring>, f32, usize)> = Vec::new(); // outer, holes, |area|, index
    for (i, r) in rings.iter().enumerate() {
        if depth[i] % 2 == 0 {
            let mut o = r.clone();
            if signed_area(&o) < 0.0 {
                o.reverse(); // outer CCW
            }
            polys.push((o, vec![], signed_area(r).abs(), i));
        }
    }
    for (i, r) in rings.iter().enumerate() {
        if depth[i] % 2 == 1 {
            // attach to the smallest outer ring that contains it, one level up
            if let Some(p) = polys
                .iter_mut()
                .filter(|p| depth[p.3] + 1 == depth[i] && point_in_ring(r[0], &p.0))
                .min_by(|a, b| a.2.total_cmp(&b.2))
            {
                let mut h = r.clone();
                if signed_area(&h) > 0.0 {
                    h.reverse(); // holes CW
                }
                p.1.push(h);
            }
        }
    }
    polys.into_iter().map(|(o, h, _, _)| (o, h)).collect()
}

fn flat(a: Vec3, b: Vec3, c: Vec3, tris: &mut Vec<Tri>) {
    let n = (b - a).cross(c - a);
    if n.length_squared() < 1e-14 {
        return;
    }
    let n = n.normalize();
    tris.push(Tri {
        v: [Vertex { pos: a, normal: n }, Vertex { pos: b, normal: n }, Vertex { pos: c, normal: n }],
        color: [1.0; 3],
    });
}

/// Extrude rings (mm) from z = 0 to z = 1 into a closed triangle mesh.
pub fn extrude_rings(rings: &[Ring]) -> Result<Vec<Tri>, String> {
    let rings: Vec<Ring> = rings.iter().filter_map(|r| clean_ring(r)).collect();
    if rings.is_empty() {
        return Err("the outline has no closed areas".into());
    }
    let mut tris = Vec::new();
    for (outer, holes) in nest(&rings) {
        // caps
        let mut data: Vec<f64> = outer.iter().flat_map(|p| [p[0] as f64, p[1] as f64]).collect();
        let mut hole_idx = Vec::new();
        let mut all: Vec<[f32; 2]> = outer.clone();
        for h in &holes {
            hole_idx.push(data.len() / 2);
            data.extend(h.iter().flat_map(|p| [p[0] as f64, p[1] as f64]));
            all.extend(h.iter().copied());
        }
        let idx = earcutr::earcut(&data, &hole_idx, 2).map_err(|e| format!("couldn't triangulate the outline: {e:?}"))?;
        for t in idx.chunks_exact(3) {
            let (a, b, c) = (Vec2::from(all[t[0]]), Vec2::from(all[t[1]]), Vec2::from(all[t[2]]));
            let ccw = (b - a).perp_dot(c - a) > 0.0;
            let (b, c) = if ccw { (b, c) } else { (c, b) };
            flat(a.extend(1.0), b.extend(1.0), c.extend(1.0), &mut tris);
            flat(a.extend(0.0), c.extend(0.0), b.extend(0.0), &mut tris);
        }
        // walls: outer is CCW and holes are CW, so (p -> q) walls face outward from the material
        for ring in std::iter::once(&outer).chain(holes.iter()) {
            let n = ring.len();
            for i in 0..n {
                let (p, q) = (Vec2::from(ring[i]), Vec2::from(ring[(i + 1) % n]));
                let (a, b, c, d) = (p.extend(0.0), q.extend(0.0), q.extend(1.0), p.extend(1.0));
                flat(a, b, c, &mut tris);
                flat(a, c, d, &mut tris);
            }
        }
    }
    Ok(tris)
}

/// Normalize an extruded outline into the unit box; returns the mesh and its natural x/y extent (z = 1).
pub fn outline_mesh(rings: &[Ring]) -> Result<(Arc<Mesh>, Vec3), String> {
    let raw = Mesh::new(extrude_rings(rings)?);
    let (mn, mx) = (raw.bmin, raw.bmax);
    let ext = (mx - mn).max(Vec3::splat(1e-4));
    let center = Vec3::new((mn.x + mx.x) * 0.5, (mn.y + mx.y) * 0.5, mn.z);
    let m = Mat4::from_scale(1.0 / ext) * Mat4::from_translation(-center);
    Ok((Arc::new(raw.transformed(m)), ext))
}

// ------------------------------------------------------------------ curve flattening

struct Flattener {
    rings: Vec<Ring>,
    cur: Ring,
    pos: [f32; 2],
    /// maps raw coordinates to mm
    xf: Box<dyn Fn(f32, f32) -> [f32; 2]>,
}

impl Flattener {
    fn new(xf: Box<dyn Fn(f32, f32) -> [f32; 2]>) -> Self {
        Self { rings: vec![], cur: vec![], pos: [0.0; 2], xf }
    }
    fn move_to(&mut self, x: f32, y: f32) {
        self.close();
        self.pos = [x, y];
        self.cur.push((self.xf)(x, y));
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.pos = [x, y];
        self.cur.push((self.xf)(x, y));
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let p0 = Vec2::from(self.pos);
        let (c, p) = (Vec2::new(x1, y1), Vec2::new(x, y));
        for i in 1..=CURVE_STEPS {
            let t = i as f32 / CURVE_STEPS as f32;
            let q = p0 * (1.0 - t) * (1.0 - t) + c * 2.0 * (1.0 - t) * t + p * t * t;
            self.cur.push((self.xf)(q.x, q.y));
        }
        self.pos = [x, y];
    }
    #[allow(clippy::too_many_arguments)]
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let p0 = Vec2::from(self.pos);
        let (c1, c2, p) = (Vec2::new(x1, y1), Vec2::new(x2, y2), Vec2::new(x, y));
        for i in 1..=CURVE_STEPS {
            let t = i as f32 / CURVE_STEPS as f32;
            let u = 1.0 - t;
            let q = p0 * u * u * u + c1 * 3.0 * u * u * t + c2 * 3.0 * u * t * t + p * t * t * t;
            self.cur.push((self.xf)(q.x, q.y));
        }
        self.pos = [x, y];
    }
    fn close(&mut self) {
        if self.cur.len() >= 3 {
            self.rings.push(std::mem::take(&mut self.cur));
        } else {
            self.cur.clear();
        }
    }
    fn finish(mut self) -> Vec<Ring> {
        self.close();
        self.rings
    }
}

// ------------------------------------------------------------------ text

fn font_dirs() -> Vec<std::path::PathBuf> {
    let mut v = vec![];
    if let Ok(w) = std::env::var("WINDIR") {
        v.push(std::path::PathBuf::from(w).join("Fonts"));
    }
    if let Some(l) = dirs::data_local_dir() {
        v.push(l.join("Microsoft").join("Windows").join("Fonts"));
    }
    v.push("/usr/share/fonts/truetype/dejavu".into());
    v.push("/Library/Fonts".into());
    v
}

/// Load a font by file name (searched in the system font folders) or full path. Cached.
pub fn load_font(name: &str) -> Result<Arc<Vec<u8>>, String> {
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<Vec<u8>>>>> = OnceLock::new();
    let mut cache = CACHE.get_or_init(Default::default).lock().unwrap();
    if let Some(d) = cache.get(name) {
        return Ok(d.clone());
    }
    let direct = std::path::PathBuf::from(name);
    let path = if direct.is_absolute() && direct.exists() {
        Some(direct)
    } else {
        font_dirs().into_iter().map(|d| d.join(name)).find(|p| p.exists())
    };
    let path = path.ok_or_else(|| format!("font \"{name}\" not found"))?;
    let data = Arc::new(std::fs::read(&path).map_err(|e| format!("can't read {}: {e}", path.display()))?);
    cache.insert(name.to_string(), data.clone());
    Ok(data)
}

struct GlyphSink<'a>(&'a mut Flattener);

impl ttf_parser::OutlineBuilder for GlyphSink<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(x, y);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.0.quad_to(x1, y1, x, y);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.0.curve_to(x1, y1, x2, y2, x, y);
    }
    fn close(&mut self) {
        self.0.close();
    }
}

/// Outline rings for `text` (multi-line allowed), with capital letters ~10 mm tall.
pub fn text_rings(text: &str, font: &str) -> Result<Vec<Ring>, String> {
    let data = load_font(font)?;
    let face = ttf_parser::Face::parse(&data, 0).map_err(|e| format!("bad font {font}: {e}"))?;
    let upm = face.units_per_em() as f32;
    let cap = face.capital_height().map(|c| c as f32).unwrap_or(upm * 0.7);
    let scale = 10.0 / cap;
    let line_h = (face.ascender() as f32 - face.descender() as f32 + face.line_gap() as f32) * scale;
    let mut rings = Vec::new();
    for (li, line) in text.lines().enumerate() {
        let mut pen = 0.0f32;
        let base_y = -(li as f32) * line_h;
        for ch in line.chars() {
            let Some(gid) = face.glyph_index(ch) else {
                pen += upm * 0.5 * scale;
                continue;
            };
            let ox = pen;
            let mut fl = Flattener::new(Box::new(move |x, y| [ox + x * scale, base_y + y * scale]));
            let _ = face.outline_glyph(gid, &mut GlyphSink(&mut fl));
            rings.extend(fl.finish());
            pen += face.glyph_hor_advance(gid).unwrap_or(0) as f32 * scale;
        }
    }
    if rings.is_empty() {
        return Err("no printable characters".into());
    }
    Ok(rings)
}

/// Cached text mesh (normalized) and its natural extents.
pub fn text_mesh(text: &str, font: &str) -> Result<(Arc<Mesh>, Vec3), String> {
    type Cache = Mutex<HashMap<(String, String), (Arc<Mesh>, Vec3)>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let key = (text.to_string(), font.to_string());
    if let Some(e) = CACHE.get_or_init(Default::default).lock().unwrap().get(&key) {
        return Ok(e.clone());
    }
    let r = outline_mesh(&text_rings(text, font)?)?;
    CACHE.get_or_init(Default::default).lock().unwrap().insert(key, r.clone());
    Ok(r)
}

// ------------------------------------------------------------------ SVG

/// Read the filled shapes of an SVG (paths, polygons, rects, circles, ellipses) as rings in
/// SVG user units, Y flipped so up is up. Group and element transforms are applied.
pub fn svg_rings(svg: &str) -> Result<Vec<Ring>, String> {
    let doc = roxmltree::Document::parse(svg).map_err(|e| format!("not a valid SVG: {e}"))?;
    let mut rings = Vec::new();
    walk_svg(doc.root_element(), svgtypes::Transform::default(), &mut rings);
    if rings.is_empty() {
        return Err("the SVG has no closed shapes (paths, polygons, rectangles, circles)".into());
    }
    Ok(rings)
}

fn mul(a: svgtypes::Transform, b: svgtypes::Transform) -> svgtypes::Transform {
    svgtypes::Transform::new(
        a.a * b.a + a.c * b.b,
        a.b * b.a + a.d * b.b,
        a.a * b.c + a.c * b.d,
        a.b * b.c + a.d * b.d,
        a.a * b.e + a.c * b.f + a.e,
        a.b * b.e + a.d * b.f + a.f,
    )
}

fn walk_svg(node: roxmltree::Node, parent: svgtypes::Transform, out: &mut Vec<Ring>) {
    if !node.is_element() {
        return;
    }
    let tag = node.tag_name().name();
    if matches!(tag, "defs" | "clipPath" | "mask" | "symbol" | "title" | "desc" | "style" | "metadata") {
        return;
    }
    let local = node.attribute("transform").and_then(|t| t.parse::<svgtypes::Transform>().ok()).unwrap_or_default();
    let t = mul(parent, local);
    let xf = move |x: f32, y: f32| {
        let (x, y) = (x as f64, y as f64);
        [(t.a * x + t.c * y + t.e) as f32, -((t.b * x + t.d * y + t.f) as f32)]
    };
    let num = |n: &str| node.attribute(n).and_then(|v| v.trim_end_matches("px").parse::<f32>().ok()).unwrap_or(0.0);
    let ellipse = |cx: f32, cy: f32, rx: f32, ry: f32| -> Ring { (0..48).map(|i| {
        let a = i as f32 / 48.0 * std::f32::consts::TAU;
        xf(cx + rx * a.cos(), cy + ry * a.sin())
    }).collect() };
    match tag {
        "path" => {
            if let Some(d) = node.attribute("d") {
                let mut fl = Flattener::new(Box::new(xf));
                for seg in svgtypes::SimplifyingPathParser::from(d).flatten() {
                    use svgtypes::SimplePathSegment as S;
                    match seg {
                        S::MoveTo { x, y } => fl.move_to(x as f32, y as f32),
                        S::LineTo { x, y } => fl.line_to(x as f32, y as f32),
                        S::Quadratic { x1, y1, x, y } => fl.quad_to(x1 as f32, y1 as f32, x as f32, y as f32),
                        S::CurveTo { x1, y1, x2, y2, x, y } => fl.curve_to(x1 as f32, y1 as f32, x2 as f32, y2 as f32, x as f32, y as f32),
                        S::ClosePath => fl.close(),
                    }
                }
                out.extend(fl.finish());
            }
        }
        "polygon" | "polyline" => {
            if let Some(pts) = node.attribute("points") {
                let v: Vec<f32> = pts.split(|c: char| c == ',' || c.is_whitespace()).filter_map(|s| s.parse().ok()).collect();
                let r: Ring = v.chunks_exact(2).map(|c| xf(c[0], c[1])).collect();
                if r.len() >= 3 {
                    out.push(r);
                }
            }
        }
        "rect" => {
            let (x, y, w, h) = (num("x"), num("y"), num("width"), num("height"));
            if w > 0.0 && h > 0.0 {
                out.push(vec![xf(x, y), xf(x + w, y), xf(x + w, y + h), xf(x, y + h)]);
            }
        }
        "circle" => {
            let r = num("r");
            if r > 0.0 {
                out.push(ellipse(num("cx"), num("cy"), r, r));
            }
        }
        "ellipse" => {
            let (rx, ry) = (num("rx"), num("ry"));
            if rx > 0.0 && ry > 0.0 {
                out.push(ellipse(num("cx"), num("cy"), rx, ry));
            }
        }
        _ => {}
    }
    for c in node.children() {
        walk_svg(c, t, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vol(rings: &[Ring]) -> f32 {
        Mesh::new(extrude_rings(rings).unwrap()).volume()
    }

    #[test]
    fn square_with_hole_extrudes_closed() {
        let outer: Ring = vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]];
        let hole: Ring = vec![[3.0, 3.0], [3.0, 7.0], [7.0, 7.0], [7.0, 3.0]];
        assert!((vol(&[outer.clone()]) - 100.0).abs() < 1e-3);
        assert!((vol(&[outer, hole]) - 84.0).abs() < 1e-3);
    }

    #[test]
    fn nested_island_is_solid_again() {
        let sq = |a: f32, b: f32| -> Ring { vec![[a, a], [b, a], [b, b], [a, b]] };
        // 20x20 minus 12x12 plus 4x4 island = 400 - 144 + 16
        assert!((vol(&[sq(0.0, 20.0), sq(4.0, 16.0), sq(8.0, 12.0)]) - 272.0).abs() < 1e-2);
    }

    #[test]
    fn svg_shapes_and_transforms() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg">
            <g transform="translate(100,0)"><rect x="0" y="0" width="10" height="20"/></g>
            <path d="M 0 0 L 10 0 L 10 10 Z M 2 2 L 2 4 L 4 4 Z"/>
            <circle cx="50" cy="50" r="5"/>
        </svg>"#;
        let r = svg_rings(svg).unwrap();
        assert_eq!(r.len(), 4);
        assert!(r[0].iter().all(|p| p[0] >= 100.0 && p[1] <= 0.0));
        assert!(svg_rings("<svg xmlns='http://www.w3.org/2000/svg'><text>hi</text></svg>").is_err());
    }

    #[test]
    fn text_has_holes_in_letters() {
        // needs the Windows Arial Bold font; skip quietly elsewhere
        if load_font(DEFAULT_FONT).is_err() {
            return;
        }
        let rings = text_rings("OA", DEFAULT_FONT).unwrap();
        // O = outer + counter, A = outer + counter
        assert_eq!(rings.len(), 4);
        let (mesh, ext) = text_mesh("OA", DEFAULT_FONT).unwrap();
        assert!(mesh.volume() > 0.0);
        assert!((ext.y - 10.0).abs() < 1.5, "cap height ~10 mm, got {}", ext.y);
        assert!(ext.x > 15.0);
    }
}
