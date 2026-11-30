//! Editing tools in the TinkerCad style: a movable workplane, a ruler with editable
//! distances, smart alignment snapping while moving, align dots and distribute.

use super::*;
use glam::{Mat3, Vec4};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tool {
    None,
    /// Next click on a face puts the workplane there (click empty space to reset).
    Workplane,
    /// Next click on the workplane places the ruler origin.
    Ruler,
    /// Clickable dots align the selection.
    Align,
    /// Click points on the workplane to draw a closed outline, then extrude it.
    Sketch,
}

/// How close (pixels) a click must be to the first sketch point to close the outline.
const CLOSE_PX: f32 = 10.0;

/// Build a workplane frame on a face: origin at `hit`, Z along `normal`.
pub fn frame_on_face(hit: Vec3, normal: Vec3) -> Mat4 {
    let z = normal.normalize_or(Vec3::Z);
    // keep the workplane's X as close to world X as possible
    let mut x = Vec3::X - z * Vec3::X.dot(z);
    if x.length_squared() < 1e-6 {
        x = Vec3::Y - z * Vec3::Y.dot(z);
    }
    let x = x.normalize();
    let y = z.cross(x);
    Mat4::from_cols(x.extend(0.0), y.extend(0.0), z.extend(0.0), hit.extend(1.0))
}

/// World-space corners of an axis-aligned box.
fn corners(mn: Vec3, mx: Vec3) -> [Vec3; 8] {
    let mut out = [Vec3::ZERO; 8];
    for (i, c) in out.iter_mut().enumerate() {
        *c = Vec3::new(
            if i & 1 == 0 { mn.x } else { mx.x },
            if i & 2 == 0 { mn.y } else { mx.y },
            if i & 4 == 0 { mn.z } else { mx.z },
        );
    }
    out
}

/// Smart snapping: nudge `delta` so the moving box's min/centre/max on X or Y lines up with
/// another object's min/centre/max when within `tol`. Returns the adjusted delta and guide lines.
pub fn smart_snap(moving: (Vec3, Vec3), others: &[(Vec3, Vec3)], mut delta: Vec3, tol: f32) -> (Vec3, Vec<(Vec3, Vec3)>) {
    let mut guides = Vec::new();
    for k in 0..2 {
        let m = [moving.0[k] + delta[k], (moving.0[k] + moving.1[k]) * 0.5 + delta[k], moving.1[k] + delta[k]];
        let mut best: Option<(f32, f32, usize)> = None; // (|diff|, target, other index)
        for (j, o) in others.iter().enumerate() {
            let t = [o.0[k], (o.0[k] + o.1[k]) * 0.5, o.1[k]];
            for mv in m {
                for tv in t {
                    let d = (tv - mv).abs();
                    if d < tol && best.map_or(true, |b| d < b.0) {
                        best = Some((d, tv - mv, j));
                    }
                }
            }
        }
        if let Some((_, shift, j)) = best {
            delta[k] += shift;
            // guide line through the aligned coordinate, spanning both boxes
            let moved = (moving.0 + delta, moving.1 + delta);
            let o = others[j];
            let mv = [moved.0[k], (moved.0[k] + moved.1[k]) * 0.5, moved.1[k]];
            let tv = [o.0[k], (o.0[k] + o.1[k]) * 0.5, o.1[k]];
            let c = mv.iter().copied().find(|v| tv.iter().any(|t| (t - v).abs() < 1e-3)).unwrap_or(mv[1]);
            let other = 1 - k;
            let lo = moved.0[other].min(o.0[other]) - 4.0;
            let hi = moved.1[other].max(o.1[other]) + 4.0;
            let z = moved.0.z.min(o.0.z);
            let mut a = Vec3::new(0.0, 0.0, z);
            let mut b = a;
            a[k] = c;
            b[k] = c;
            a[other] = lo;
            b[other] = hi;
            guides.push((a, b));
        }
    }
    (delta, guides)
}

impl App {
    pub(super) fn wp_is_default(&self) -> bool {
        self.wp == Mat4::IDENTITY
    }

    pub(super) fn wp_rotation(&self) -> Quat {
        Quat::from_mat3(&Mat3::from_mat4(self.wp)).normalize()
    }

    pub(super) fn set_tool(&mut self, t: Tool) {
        self.tool = if self.tool == t { Tool::None } else { t };
        self.sketch.clear();
        if self.tool != Tool::None {
            self.placing = None;
        }
        self.status = match self.tool {
            Tool::Sketch => "Sketch: click points on the workplane; click the first point or press Enter to extrude. Backspace removes a point, Esc cancels.".into(),
            Tool::Workplane => "Workplane: click a face to build on it, or empty space to reset. Esc cancels.".into(),
            Tool::Ruler => "Ruler: click to place the ruler origin; selected objects then show editable distances. Esc cancels.".into(),
            Tool::Align => "Align: click a dot to align the selected objects along that axis. Esc cancels.".into(),
            Tool::None => String::new(),
        };
    }

    /// Ray pick that also returns the world-space face normal (facing the viewer).
    pub(super) fn pick_face(&self, view: &View, p: Pos2) -> Option<(u64, Vec3, Vec3)> {
        let (o, d) = view.ray(p);
        let mut best: Option<(u64, f32, Vec3)> = None;
        for s in &self.doc.shapes {
            if s.hidden {
                continue;
            }
            let m = s.matrix();
            let inv = m.inverse();
            if let Some((t, n)) = s.mesh().raycast_face(inv.transform_point3(o), inv.transform_vector3(d)) {
                if best.as_ref().map_or(true, |b| t < b.1) {
                    let mut wn = (Mat3::from_mat4(m).inverse().transpose() * n).normalize_or(Vec3::Z);
                    if wn.dot(d) > 0.0 {
                        wn = -wn;
                    }
                    best = Some((s.id, t, wn));
                }
            }
        }
        best.map(|(id, t, n)| (id, o + d * t, n))
    }

    /// Point on the workplane under the cursor, in workplane-local coordinates (z = 0).
    pub(super) fn wp_hit_local(&self, view: &View, p: Pos2) -> Option<Vec3> {
        let (o, d) = view.ray(p);
        let origin = self.wp.w_axis.truncate();
        let n = self.wp.z_axis.truncate();
        let hit = ray_plane(o, d, origin, n).or_else(|| ray_plane(o, d, origin, -n))?;
        Some(self.wp.inverse().transform_point3(hit))
    }

    /// Handle a click while a tool is active. Returns true if the tool used it.
    pub(super) fn tool_click(&mut self, p: Pos2, view: &View) -> bool {
        match self.tool {
            Tool::None => false,
            Tool::Workplane => {
                match self.pick_face(view, p) {
                    Some((_, hit, n)) => {
                        self.wp = frame_on_face(hit, n);
                        self.status = "Workplane moved: new shapes and moves now follow this face. Workplane tool + click empty space resets it.".into();
                    }
                    None => {
                        self.wp = Mat4::IDENTITY;
                        self.status = "Workplane reset".into();
                    }
                }
                self.tool = Tool::None;
                true
            }
            Tool::Ruler => {
                if let Some(l) = self.wp_hit_local(view, p) {
                    let l = Vec3::new(snapv(l.x, self.snap), snapv(l.y, self.snap), 0.0);
                    self.ruler = Some(self.wp.transform_point3(l));
                    self.status = "Ruler placed: select an object to see and edit its distances (Inspector). Ruler tool + click again moves it.".into();
                }
                self.tool = Tool::None;
                true
            }
            Tool::Sketch => {
                let Some(l) = self.wp_hit_local(view, p) else { return true };
                let pt = [snapv(l.x, self.snap), snapv(l.y, self.snap)];
                if self.sketch.len() >= 3 {
                    let first = self.sketch[0];
                    let near = view
                        .project(self.wp.transform_point3(Vec3::new(first[0], first[1], 0.0)))
                        .is_some_and(|f| f.distance(p) < CLOSE_PX);
                    if near || pt == first {
                        self.finish_sketch();
                        return true;
                    }
                }
                if self.sketch.last() != Some(&pt) {
                    self.sketch.push(pt);
                }
                self.status = format!("Sketch: {} points. Click the first point or press Enter to extrude.", self.sketch.len());
                true
            }
            Tool::Align => {
                if let Some((axis, mode)) = self.align_dot_at(view, p) {
                    self.align(axis, mode);
                    self.status = format!("Aligned {} on {}", ["min", "centre", "max"][mode as usize], ["X", "Y", "Z"][axis]);
                    return true;
                }
                false
            }
        }
    }

    /// Close the sketch and add it as a 10 mm extrusion standing on the workplane.
    pub(super) fn finish_sketch(&mut self) {
        let pts = std::mem::take(&mut self.sketch);
        self.tool = Tool::None;
        if pts.len() < 3 {
            self.status = "A sketch needs at least 3 points".into();
            return;
        }
        let (mut mn, mut mx) = ([f32::MAX; 2], [f32::MIN; 2]);
        for p in &pts {
            for k in 0..2 {
                mn[k] = mn[k].min(p[k]);
                mx[k] = mx[k].max(p[k]);
            }
        }
        match Shape::new_outline(0, "Sketch", vec![pts], 10.0) {
            Ok(mut s) => {
                let c = Vec3::new((mn[0] + mx[0]) * 0.5, (mn[1] + mx[1]) * 0.5, 0.0);
                s.pos = self.wp.transform_point3(c);
                s.set_quat(self.wp_rotation());
                self.checkpoint();
                s.id = self.doc.alloc_id();
                self.sel = vec![s.id];
                self.doc.shapes.push(s);
                self.status = "Sketch extruded 10 mm: drag the top handle to change the height".into();
            }
            Err(e) => self.status = format!("Sketch failed: {e}"),
        }
    }

    // ------------------------------------------------------------ align dots

    fn align_dots(&self, view: &View) -> Vec<(usize, i32, Pos2)> {
        if self.sel.len() < 2 {
            return vec![];
        }
        let Some((mn, mx)) = self.selection_bbox() else { return vec![] };
        let off = ((mx - mn).length() * 0.08).max(4.0);
        let mid = (mn + mx) * 0.5;
        let mut out = Vec::new();
        for (axis, mode) in (0..3).flat_map(|a| (0..3).map(move |m| (a, m))) {
            let v = [mn[axis], mid[axis], mx[axis]][mode as usize];
            let p = match axis {
                0 => Vec3::new(v, mn.y - off, mn.z),
                1 => Vec3::new(mn.x - off, v, mn.z),
                _ => Vec3::new(mx.x + off, mn.y - off, v),
            };
            if let Some(pp) = view.project(p) {
                out.push((axis, mode, pp));
            }
        }
        out
    }

    fn align_dot_at(&self, view: &View, p: Pos2) -> Option<(usize, i32)> {
        self.align_dots(view)
            .into_iter()
            .filter(|(_, _, q)| q.distance(p) < 10.0)
            .min_by(|a, b| a.2.distance(p).total_cmp(&b.2.distance(p)))
            .map(|(a, m, _)| (a, m))
    }

    // ------------------------------------------------------------ distribute

    /// Space the selected objects evenly along an axis, keeping the outermost two in place.
    pub(super) fn distribute(&mut self, axis: usize) {
        let mut items: Vec<(u64, (Vec3, Vec3))> = self
            .sel
            .iter()
            .filter_map(|id| self.doc.find(*id).filter(|s| !s.locked).map(|s| (*id, s.world_bbox())))
            .collect();
        if items.len() < 3 {
            self.status = "Distribute needs at least three unlocked objects.".into();
            return;
        }
        items.sort_by(|a, b| (a.1 .0[axis] + a.1 .1[axis]).total_cmp(&(b.1 .0[axis] + b.1 .1[axis])));
        let span = items.last().unwrap().1 .1[axis] - items[0].1 .0[axis];
        let total: f32 = items.iter().map(|(_, b)| b.1[axis] - b.0[axis]).sum();
        let gap = (span - total) / (items.len() - 1) as f32;
        self.checkpoint();
        let mut cursor = items[0].1 .1[axis] + gap;
        for (id, (bmn, bmx)) in items.iter().skip(1).take(items.len() - 2) {
            let shift = cursor - bmn[axis];
            if let Some(s) = self.doc.find_mut(*id) {
                s.pos[axis] += shift;
            }
            cursor += bmx[axis] - bmn[axis] + gap;
        }
        self.status = format!("Distributed {} objects along {} ({gap:.2} mm gaps)", items.len(), ["X", "Y", "Z"][axis]);
    }

    // ------------------------------------------------------------ ruler

    /// Selected object's box relative to the ruler, in workplane axes: (min offset, size).
    pub(super) fn ruler_measure(&self, id: u64) -> Option<(Vec3, Vec3)> {
        let origin = self.ruler?;
        let s = self.doc.find(id)?;
        let (mn, mx) = s.world_bbox();
        let inv = self.wp.inverse();
        let o = inv.transform_point3(origin);
        let pts = corners(mn, mx).map(|c| inv.transform_point3(c) - o);
        let lmin = pts.iter().copied().fold(Vec3::splat(f32::INFINITY), Vec3::min);
        let lmax = pts.iter().copied().fold(Vec3::splat(f32::NEG_INFINITY), Vec3::max);
        Some((lmin, lmax - lmin))
    }

    /// Inspector section: distances from the ruler, editable. Returns true if something moved.
    pub(super) fn ruler_inspector(&mut self, ui: &mut egui::Ui, id: u64) -> bool {
        let Some((off, size)) = self.ruler_measure(id) else { return false };
        let mut v = off;
        let mut changed = false;
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.strong("Ruler");
            if ui.small_button("Remove").clicked() {
                self.ruler = None;
            }
        });
        egui::Grid::new("ruler_grid").num_columns(4).spacing(vec2(6.0, 4.0)).show(ui, |ui| {
            ui.label("From ruler");
            for k in 0..3 {
                changed |= ui.add(egui::DragValue::new(&mut v[k]).speed(0.25).max_decimals(2).suffix(" mm")).changed();
            }
            ui.end_row();
            ui.label("Size");
            for k in 0..3 {
                ui.label(format!("{:.2}", size[k]));
            }
            ui.end_row();
        });
        if changed && self.ruler.is_some() {
            let world = self.wp_rotation() * (v - off);
            if let Some(s) = self.doc.find_mut(id) {
                s.pos += world;
            }
            return true;
        }
        false
    }

    // ------------------------------------------------------------ overlay

    pub(super) fn draw_tools_overlay(&self, painter: &egui::Painter, view: &View, hover: Option<Pos2>) {
        let orange = Color32::from_rgb(235, 130, 20);
        // sketch in progress
        if self.tool == Tool::Sketch {
            let w = |p: [f32; 2]| view.project(self.wp.transform_point3(Vec3::new(p[0], p[1], 0.0)));
            let mut pts: Vec<Pos2> = self.sketch.iter().filter_map(|p| w(*p)).collect();
            let cursor = hover.and_then(|h| self.wp_hit_local(view, h)).and_then(|l| w([snapv(l.x, self.snap), snapv(l.y, self.snap)]));
            if let Some(c) = cursor {
                pts.push(c);
                painter.circle_stroke(c, 4.0, Stroke::new(1.5_f32, orange));
            }
            painter.add(egui::Shape::line(pts.clone(), Stroke::new(2.0_f32, orange)));
            for (i, p) in self.sketch.iter().enumerate() {
                if let Some(q) = w(*p) {
                    let r = if i == 0 && self.sketch.len() >= 3 { CLOSE_PX * 0.6 } else { 3.5 };
                    painter.circle_filled(q, r, if i == 0 { Color32::from_rgb(40, 160, 60) } else { orange });
                }
            }
        }
        // custom workplane: outline its origin and axes
        if !self.wp_is_default() {
            let o = self.wp.w_axis.truncate();
            for (k, col) in [(0usize, AXIS_COLORS[0]), (1, AXIS_COLORS[1])] {
                let dir = self.wp.col(k).truncate();
                if let (Some(a), Some(b)) = (view.project(o), view.project(o + dir * 20.0)) {
                    painter.line_segment([a, b], Stroke::new(2.0_f32, col));
                }
            }
            if let Some(a) = view.project(o) {
                painter.circle_filled(a, 4.0, orange);
                painter.text(a + vec2(8.0, -10.0), Align2::LEFT_BOTTOM, "Workplane", FontId::proportional(12.0), orange);
            }
        }
        // ruler
        if let Some(origin) = self.ruler {
            let x = self.wp.x_axis.truncate();
            let y = self.wp.y_axis.truncate();
            let dark = Color32::from_rgb(40, 40, 60);
            for (dir, len) in [(x, 80.0f32), (y, 80.0)] {
                if let (Some(a), Some(b)) = (view.project(origin), view.project(origin + dir * len)) {
                    painter.line_segment([a, b], Stroke::new(2.0_f32, dark));
                }
                for t in (10..=len as i32).step_by(10) {
                    let side = if dir == x { y } else { x };
                    if let (Some(a), Some(b)) = (view.project(origin + dir * t as f32), view.project(origin + dir * t as f32 + side * 2.5)) {
                        painter.line_segment([a, b], Stroke::new(1.0_f32, dark));
                    }
                }
            }
            if let Some(a) = view.project(origin) {
                painter.circle_filled(a, 5.0, dark);
            }
            if let [id] = self.sel.as_slice() {
                if let Some((off, size)) = self.ruler_measure(*id) {
                    // dimension lines from the ruler origin to the object's near corner
                    let corner_x = origin + x * off.x;
                    let corner = corner_x + y * off.y;
                    for (a, b, val) in [(origin, corner_x, off.x), (corner_x, corner, off.y)] {
                        if let (Some(pa), Some(pb)) = (view.project(a), view.project(b)) {
                            painter.line_segment([pa, pb], Stroke::new(1.5_f32, orange));
                            let mid = pa + (pb - pa) * 0.5;
                            label(painter, mid, &format!("{val:.2}"));
                        }
                    }
                    if let Some(pc) = view.project(corner) {
                        label(painter, pc + vec2(0.0, 18.0), &format!("{:.1} x {:.1} x {:.1}  (z {:.2})", size.x, size.y, size.z, off.z));
                    }
                }
            }
        }
        // smart-snap guides
        for (a, b) in &self.guides {
            if let (Some(pa), Some(pb)) = (view.project(*a), view.project(*b)) {
                painter.add(egui::Shape::dashed_line(&[pa, pb], Stroke::new(1.5_f32, Color32::from_rgb(220, 0, 160)), 6.0, 4.0));
            }
        }
        // align dots
        if self.tool == Tool::Align {
            let dots = self.align_dots(view);
            for axis in 0..3 {
                let pts: Vec<Pos2> = dots.iter().filter(|d| d.0 == axis).map(|d| d.2).collect();
                if pts.len() == 3 {
                    painter.line_segment([pts[0], pts[2]], Stroke::new(1.0_f32, AXIS_COLORS[axis].gamma_multiply(0.6)));
                }
            }
            for (axis, _, p) in dots {
                let hov = hover.is_some_and(|h| h.distance(p) < 10.0);
                painter.circle_filled(p, if hov { 8.0 } else { 6.0 }, if hov { SEL_COLOR } else { Color32::WHITE });
                painter.circle_stroke(p, if hov { 8.0 } else { 6.0 }, Stroke::new(2.0_f32, AXIS_COLORS[axis]));
            }
        }
        if self.tool != Tool::None {
            let name = match self.tool {
                Tool::Workplane => "Workplane tool",
                Tool::Ruler => "Ruler tool",
                Tool::Align => "Align tool",
                Tool::Sketch => "Sketch tool: click points, click the green point or Enter to finish",
                Tool::None => "",
            };
            let r = view.rect;
            painter.text(r.center_top() + vec2(0.0, 52.0), Align2::CENTER_CENTER, name, FontId::proportional(15.0), orange);
        }
    }
}

fn label(painter: &egui::Painter, at: Pos2, text: &str) {
    let galley = painter.layout_no_wrap(text.to_string(), FontId::proportional(12.0), Color32::BLACK);
    let r = Rect::from_center_size(at, galley.size()).expand(3.0);
    painter.rect_filled(r, 3.0, Color32::from_white_alpha(235));
    painter.rect_stroke(r, 3.0, Stroke::new(1.0_f32, Color32::from_rgb(235, 130, 20)), StrokeKind::Inside);
    painter.galley(r.min + vec2(3.0, 3.0), galley, Color32::BLACK);
}

/// Unit-testable helper: the workplane-local point for a world point.
#[allow(dead_code)]
pub fn to_local(wp: Mat4, p: Vec3) -> Vec3 {
    (wp.inverse() * Vec4::new(p.x, p.y, p.z, 1.0)).truncate()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workplane_on_a_side_face() {
        // the +X face of a box at x = 10
        let wp = frame_on_face(Vec3::new(10.0, 2.0, 5.0), Vec3::X);
        assert!((wp.z_axis.truncate() - Vec3::X).length() < 1e-5);
        assert!((to_local(wp, Vec3::new(10.0, 2.0, 5.0))).length() < 1e-5);
        // a point 3 mm out from the face is local z = 3
        assert!((to_local(wp, Vec3::new(13.0, 2.0, 5.0)).z - 3.0).abs() < 1e-5);
        // the frame is right-handed and orthonormal
        let m = Mat3::from_mat4(wp);
        assert!((m.determinant() - 1.0).abs() < 1e-5);
    }

    #[test]
    fn smart_snap_aligns_edges_and_centres() {
        let other = (Vec3::new(0.0, 0.0, 0.0), Vec3::new(20.0, 20.0, 10.0));
        let moving = (Vec3::new(30.0, 40.0, 0.0), Vec3::new(40.0, 50.0, 10.0));
        // dragged so its left edge is at 19.3 (close to the other's right edge at 20)
        let (d, guides) = smart_snap(moving, &[other], Vec3::new(-10.7, 0.0, 0.0), 1.5);
        assert!((moving.0.x + d.x - 20.0).abs() < 1e-4, "{d}");
        assert_eq!(guides.len(), 1);
        // centres: moving centre y 45 dragged to 10.6 -> snaps to 10
        let (d, _) = smart_snap(moving, &[other], Vec3::new(0.0, -34.4, 0.0), 1.5);
        assert!((45.0 + d.y - 10.0).abs() < 1e-4, "{d}");
        // far away: unchanged
        let (d, g) = smart_snap(moving, &[other], Vec3::new(5.0, 5.0, 0.0), 1.5);
        assert_eq!(d, Vec3::new(5.0, 5.0, 0.0));
        assert!(g.is_empty());
    }
}
