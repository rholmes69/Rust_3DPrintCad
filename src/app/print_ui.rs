//! Printability UI: printer bed presets and bounds, overhang / thin-wall highlights,
//! the printability check window, auto-orient, split, and repaired STL / 3MF export.

use super::*;
use crate::mesh::{Mesh, Tri, Vertex};
use crate::print::{self, Part, T3};
use std::hash::{Hash, Hasher};

/// Printer-related state kept on the App.
#[derive(Default)]
pub struct PrintState {
    pub show_overhangs: bool,
    overhang_cache: Option<(u64, Option<Arc<Mesh>>)>,
    /// Result of the last "Check printability" run (valid while the design is unchanged).
    pub check: Option<CheckResult>,
    pub check_open: bool,
    pub split: SplitState,
    pub fit_open: bool,
    /// Hole numbers picked on the printed coupon: screw, press fit, sliding fit.
    fit_holes: [usize; 3],
}

/// The Split window: which part, where to cut and how the pieces join.
#[derive(Default)]
pub struct SplitState {
    pub open: bool,
    pub target: Option<u64>,
    pub axis: usize,
    pub at: f32,
    pub joint: crate::split::Joint,
    pub size: f32,
    pub error: Option<String>,
}

pub struct CheckResult {
    key: u64,
    pub lines: Vec<(bool, String)>,
    thin: Option<Arc<Mesh>>,
}


/// Red/orange marker mesh from selected world-space triangles, nudged off the surface.
fn marker_mesh(tris: &[T3], idx: &[usize]) -> Option<Arc<Mesh>> {
    if idx.is_empty() {
        return None;
    }
    let out: Vec<Tri> = idx
        .iter()
        .map(|&i| {
            let t = &tris[i];
            let n = print::normal(t);
            let v = t.map(|p| Vertex { pos: p + n * 0.06, normal: n });
            Tri { v, color: [1.0; 3] }
        })
        .collect();
    Some(Arc::new(Mesh::new(out)))
}

impl App {
    pub(super) fn printer(&self) -> Option<&'static print::Printer> {
        print::printer(&self.copilot.settings.printer)
    }

    /// Changes whenever any visible geometry or placement changes.
    pub(super) fn doc_key(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for s in &self.doc.shapes {
            (s.id, s.hidden, s.hole, s.mesh.as_ref().map(|m| m.id)).hash(&mut h);
            for f in s.matrix().to_cols_array() {
                f.to_bits().hash(&mut h);
            }
        }
        h.finish()
    }

    fn all_tris(parts: &[Part]) -> Vec<T3> {
        parts.iter().flat_map(|p| p.tris.iter().copied()).collect()
    }

    /// Extra draw items: overhang and thin-wall markers.
    pub(super) fn print_items(&mut self) -> Vec<DrawItem> {
        let mut items = Vec::new();
        let key = self.doc_key();
        if self.print.show_overhangs {
            let deg = self.copilot.settings.limits().overhang_deg;
            let key = key ^ deg.to_bits() as u64;
            if self.print.overhang_cache.as_ref().map(|c| c.0) != Some(key) {
                let tris = Self::all_tris(&print::parts(&self.doc));
                let idx = print::overhangs(&tris, deg, 0.0);
                self.print.overhang_cache = Some((key, marker_mesh(&tris, &idx)));
            }
            if let Some((_, Some(m))) = &self.print.overhang_cache {
                items.push(DrawItem { mesh: m.clone(), model: Mat4::IDENTITY, color: [0.95, 0.15, 0.15, 1.0], vcolor: false, hole: false, highlight: 0.0 });
            }
        }
        if let Some(c) = &self.print.check {
            if c.key == key {
                if let Some(m) = &c.thin {
                    items.push(DrawItem { mesh: m.clone(), model: Mat4::IDENTITY, color: [1.0, 0.55, 0.0, 1.0], vcolor: false, hole: false, highlight: 0.0 });
                }
            }
        }
        items
    }

    /// Names of visible solids outside the printer's build volume (cheap: bounding boxes).
    pub(super) fn out_of_bed(&self) -> Vec<String> {
        let Some(p) = self.printer() else { return vec![] };
        let (hx, hy) = (p.bed[0] / 2.0, p.bed[1] / 2.0);
        self.doc
            .shapes
            .iter()
            .filter(|s| !s.hidden && !s.hole && s.mesh.is_some())
            .filter(|s| {
                let (mn, mx) = s.world_bbox();
                mn.x < -hx - 0.01 || mn.y < -hy - 0.01 || mx.x > hx + 0.01 || mx.y > hy + 0.01 || mn.z < -0.01 || mx.z > p.bed[2] + 0.01
            })
            .map(|s| s.name.clone())
            .collect()
    }

    /// Bed outline on the ground (orange, or red when something sticks out).
    pub(super) fn draw_bed(&self, painter: &egui::Painter, view: &View) {
        let Some(p) = self.printer() else { return };
        let bad = !self.out_of_bed().is_empty();
        let col = if bad { Color32::from_rgb(220, 30, 30) } else { Color32::from_rgb(235, 130, 20) };
        let (hx, hy) = (p.bed[0] / 2.0, p.bed[1] / 2.0);
        let c = [Vec3::new(-hx, -hy, 0.0), Vec3::new(hx, -hy, 0.0), Vec3::new(hx, hy, 0.0), Vec3::new(-hx, hy, 0.0)];
        let pts: Vec<Pos2> = c.iter().filter_map(|q| view.project(*q)).collect();
        if pts.len() == 4 {
            painter.add(egui::Shape::closed_line(pts.clone(), Stroke::new(2.0_f32, col)));
            painter.text(pts[0] + vec2(4.0, -4.0), Align2::LEFT_BOTTOM, p.name, FontId::proportional(12.0), col);
        }
    }

    pub(super) fn printer_combo(&mut self, ui: &mut egui::Ui) {
        let current = self.copilot.settings.printer.clone();
        let mut pick: Option<String> = None;
        egui::ComboBox::from_id_salt("printer")
            .selected_text(if current.is_empty() { "No printer".to_string() } else { current.clone() })
            .width(170.0)
            .show_ui(ui, |ui| {
                if ui.selectable_label(current.is_empty(), "No printer").clicked() {
                    pick = Some(String::new());
                }
                for p in print::PRINTERS {
                    let label = format!("{}  ({:.0}x{:.0}x{:.0})", p.name, p.bed[0], p.bed[1], p.bed[2]);
                    if ui.selectable_label(current == p.name, label).clicked() {
                        pick = Some(p.name.to_string());
                    }
                }
            });
        if let Some(name) = pick {
            if let Some(p) = print::printer(&name) {
                self.grid_half = p.bed[0].max(p.bed[1]) / 2.0;
            }
            self.copilot.settings.printer = name;
            self.copilot.settings.save();
        }
    }

    pub(super) fn print_menu(&mut self, ui: &mut egui::Ui) {
        let deg = self.copilot.settings.limits().overhang_deg;
        if ui.checkbox(&mut self.print.show_overhangs, format!("Show overhangs (> {deg:.0}°)")).clicked() {
            ui.close_menu();
        }
        if ui.button("Check printability...").clicked() {
            self.run_print_check();
            ui.close_menu();
        }
        ui.separator();
        if ui.add_enabled(!self.sel.is_empty(), egui::Button::new("Auto-orient selected")).clicked() {
            self.auto_orient_selected();
            ui.close_menu();
        }
        ui.separator();
        if ui.button("Export 3MF (colours)...").clicked() {
            self.export_3mf();
            ui.close_menu();
        }
        ui.menu_button("Printer", |ui| self.printer_combo(ui));
        ui.menu_button("Material", |ui| self.material_combo(ui));
        if ui.button("Fit calibration...").on_hover_text("Measure how holes and pegs print, with File > New from template > Fit calibration coupon").clicked() {
            self.print.fit_open = true;
            ui.close_menu();
        }
        ui.separator();
        if ui.button("Plate layout...").on_hover_text("Lay the parts flat and pack them onto the printer's bed").clicked() {
            self.plate.open = true;
            ui.close_menu();
        }
    }

    pub(super) fn material_combo(&mut self, ui: &mut egui::Ui) {
        let cur = self.copilot.settings.material.clone();
        for m in &crate::printer::MATERIALS {
            if ui.selectable_label(cur == m.id, m.name).clicked() {
                self.copilot.settings.material = m.id.to_string();
                self.copilot.settings.save();
                self.print.overhang_cache = None;
                self.status = format!("Material: {}", m.name);
                ui.close_menu();
            }
        }
    }

    /// Sets new generator settings on a shape, keeping any stretching on top of its natural size.
    pub(super) fn set_gen_params(s: &mut Shape, new: Vec<f32>) {
        if let ShapeKind::Gen { gen, params } = &mut s.kind {
            let g = *gen;
            let old = std::mem::replace(params, new.clone());
            if let (Ok((_, a)), Ok((_, b))) = (crate::generators::gen_mesh(g, &old), crate::generators::gen_mesh(g, &new)) {
                s.size = (b * (s.size / a)).max(Vec3::splat(0.1));
            }
            s.invalidate();
            s.ensure_mesh();
        }
    }

    /// Puts the measured fit into the clearances of every top-level generator in the design.
    fn use_fit_in_design(&mut self) {
        let fit = self.copilot.settings.fit();
        let mut todo = vec![];
        for s in &self.doc.shapes {
            if let ShapeKind::Gen { gen, params } = &s.kind {
                let mut p = params.clone();
                if crate::printer::apply_fit(*gen, &mut p, fit) {
                    todo.push((s.id, p));
                }
            }
        }
        if todo.is_empty() {
            self.status = "No top-level part needed a new clearance.".into();
            return;
        }
        self.checkpoint();
        for (id, p) in &todo {
            if let Some(s) = self.doc.find_mut(*id) {
                Self::set_gen_params(s, p.clone());
            }
        }
        self.dirty = true;
        self.status = format!("Set the measured clearances on {} part(s).", todo.len());
    }

    pub(super) fn fit_window(&mut self, ctx: &egui::Context) {
        if !self.print.fit_open {
            return;
        }
        let mut open = true;
        let set = &self.copilot.settings;
        let (printer, material) = (crate::printer::printer_label(&set.printer), crate::printer::material(&set.material).name);
        let key = crate::printer::fit_key(&set.printer, &set.material);
        let measured = set.fits.contains_key(&key);
        let fit = set.fit();
        let mut save: Option<crate::printer::Fit> = None;
        let mut forget = false;
        let mut use_it = false;
        let mut coupon = false;
        let h = &mut self.print.fit_holes;
        for v in h.iter_mut() {
            *v = (*v).clamp(1, 6);
        }
        egui::Window::new("Fit calibration").open(&mut open).default_width(400.0).show(ctx, |ui| {
            ui.label(egui::RichText::new(format!("{printer}, {material}")).strong());
            ui.label(if measured {
                format!("Measured: screw holes +{:.2} mm, press fit {:+.2} mm, sliding fit {:+.2} mm", fit.hole_offset, fit.press, fit.slide)
            } else {
                format!("Not measured yet; using press fit {:+.2} mm and sliding fit {:+.2} mm", fit.press, fit.slide)
            });
            ui.separator();
            ui.label("1. Print the fit calibration coupon.");
            if ui.button("Open the coupon").on_hover_text("Replaces the current design, like File > New from template").clicked() {
                coupon = true;
            }
            ui.label("2. Try an M3 screw and the peg in the holes, then pick the hole numbers:");
            egui::Grid::new("fit_holes").num_columns(2).show(ui, |ui| {
                for (i, label) in ["Smallest top-row hole the M3 screw goes through", "Bottom-row hole the peg presses into", "First bottom-row hole the peg slides in freely"].iter().enumerate() {
                    ui.label(*label);
                    ui.add(egui::DragValue::new(&mut h[i]).range(1..=6));
                    ui.end_row();
                }
            });
            match crate::printer::fit_from_coupon(h[0], h[1], h[2]) {
                Ok(f) => {
                    ui.label(format!("Gives: screw holes +{:.2} mm, press {:+.2} mm, slide {:+.2} mm", f.hole_offset, f.press, f.slide));
                    if ui.button(format!("Save for {printer}, {material}")).clicked() {
                        save = Some(f);
                    }
                }
                Err(e) => {
                    ui.colored_label(Color32::from_rgb(210, 40, 30), e);
                }
            }
            ui.separator();
            ui.horizontal(|ui| {
                use_it = ui.button("Use in this design").on_hover_text("Set the clearance of hinges, nuts, boxes with lids and print-ready parts from the measured fit").clicked();
                if measured && ui.button("Forget the measurement").clicked() {
                    forget = true;
                }
            });
            ui.label(egui::RichText::new("New parts from the palette use the measured fit automatically.").weak());
        });
        self.print.fit_open = open;
        if let Some(f) = save {
            self.copilot.settings.fits.insert(key.clone(), f);
            self.copilot.settings.save();
            self.status = format!("Saved the fit for {printer}, {material}.");
        }
        if forget {
            self.copilot.settings.fits.remove(&key);
            self.copilot.settings.save();
        }
        if use_it {
            self.use_fit_in_design();
        }
        if coupon {
            if let Some(t) = crate::templates::TEMPLATES.iter().find(|t| t.name == "Fit calibration coupon") {
                self.open_template(t);
            }
        }
    }

    pub(super) fn run_print_check(&mut self) {
        self.doc.ensure_meshes();
        let parts = print::parts(&self.doc);
        let mut lines = Vec::new();
        if parts.is_empty() {
            lines.push((false, "Nothing to check: there are no visible solid objects.".into()));
        }
        let all = Self::all_tris(&parts);
        let lim = self.copilot.settings.limits();
        let material = crate::printer::material(&self.copilot.settings.material).name;
        lines.push((true, format!("Printer: {}, {material}", crate::printer::printer_label(&self.copilot.settings.printer))));
        lines.extend(crate::printer::notes(self.printer(), &self.copilot.settings.material));
        for p in &parts {
            let (_, before, after) = print::repair(&p.tris);
            if before.ok() {
                lines.push((true, format!("{}: closed, watertight surface", p.name)));
            } else if after.ok() {
                lines.push((true, format!("{}: {} small cracks (CSG seams); repaired automatically on export", p.name, before.open_edges + before.bad_edges)));
            } else {
                lines.push((false, format!("{}: {} open and {} non-manifold edges remain after repair; the slicer may need to fix it", p.name, after.open_edges, after.bad_edges)));
            }
        }
        let oh = print::overhang_area(&all, lim.overhang_deg);
        if oh > 1.0 {
            lines.push((false, format!("Overhangs: {oh:.0} mm² steeper than {:.0}° need support in {material} (Print > Show overhangs; try Auto-orient)", lim.overhang_deg)));
        } else if !parts.is_empty() {
            lines.push((true, "Overhangs: none that need support".into()));
        }
        let thin_idx = print::thin_walls(&all, lim.min_wall, 2500);
        if thin_idx.is_empty() {
            if !parts.is_empty() {
                lines.push((true, format!("Walls: none thinner than {} mm found", lim.min_wall)));
            }
        } else {
            lines.push((false, format!("Thin walls: {} spots under {} mm (shown in orange); they may not print", thin_idx.len(), lim.min_wall)));
        }
        match self.printer() {
            Some(pr) => {
                let out = print::out_of_bounds(&parts, pr.bed);
                if out.is_empty() {
                    lines.push((true, format!("Fits on the {} bed", pr.name)));
                } else {
                    lines.push((false, format!("Outside the {} build volume: {}", pr.name, out.join(", "))));
                }
            }
            None => lines.push((true, "No printer chosen (status bar): bed size not checked".into())),
        }
        let below: Vec<&str> = parts.iter().filter(|p| p.bbox().0.z < -0.01).map(|p| p.name.as_str()).collect();
        if !below.is_empty() {
            lines.push((false, format!("Below the workplane (press D to drop): {}", below.join(", "))));
        }
        let floating: Vec<&str> = parts.iter().filter(|p| p.bbox().0.z > 0.01).map(|p| p.name.as_str()).collect();
        if !floating.is_empty() {
            lines.push((false, format!("Not touching the bed (press D to drop, or group them): {}", floating.join(", "))));
        }
        // snap-fit arms: the hook bends the arm; too deep a hook cracks it
        let strain_max = crate::printer::material(&self.copilot.settings.material).snap_strain;
        for s in &self.doc.shapes {
            if let ShapeKind::Gen { gen: crate::generators::GenKind::SnapFit, params } = &s.kind {
                let g = |i: usize| params.get(i).copied().unwrap_or(0.0);
                let (t, l, y) = (g(0), g(1), g(3));
                let e = crate::generators::snap_strain(l, t, y);
                if e > strain_max {
                    lines.push((false, format!("{}: the hook bends the arm {:.1}%, more than {material} takes again and again ({:.1}%); make the hook at most {:.2} mm, or the arm longer or thinner", s.name, e * 100.0, strain_max * 100.0, crate::generators::snap_undercut(l, t, strain_max))));
                } else {
                    lines.push((true, format!("{}: the hook bends the arm {:.1}% ({material} takes {:.1}%)", s.name, e * 100.0, strain_max * 100.0)));
                }
            }
        }
        let bad = lines.iter().filter(|l| !l.0).count();
        self.status = if bad == 0 { "Printability check: all good".into() } else { format!("Printability check: {bad} issue(s)") };
        self.print.check = Some(CheckResult { key: self.doc_key(), lines, thin: marker_mesh(&all, &thin_idx) });
        self.print.check_open = true;
    }

    pub(super) fn print_check_window(&mut self, ctx: &egui::Context) {
        let mut open = self.print.check_open;
        let mut rerun = false;
        if let Some(c) = &self.print.check {
            egui::Window::new("Printability check").open(&mut open).default_width(420.0).resizable(true).show(ctx, |ui| {
                for (ok, line) in &c.lines {
                    ui.horizontal_wrapped(|ui| {
                        if *ok {
                            ui.colored_label(Color32::from_rgb(30, 140, 60), "OK");
                        } else {
                            ui.colored_label(Color32::from_rgb(210, 40, 30), "!!");
                        }
                        ui.label(line);
                    });
                }
                ui.separator();
                if ui.button("Check again").clicked() {
                    rerun = true;
                }
            });
        }
        self.print.check_open = open;
        if rerun {
            self.run_print_check();
        }
    }

    pub(super) fn shape_world_tris(s: &Shape) -> Vec<T3> {
        let m = s.matrix();
        let flip = m.determinant() < 0.0;
        s.mesh()
            .tris
            .iter()
            .map(|t| {
                let mut q = t.v.map(|v| m.transform_point3(v.pos));
                if flip {
                    q.swap(1, 2);
                }
                q
            })
            .collect()
    }

    pub(super) fn auto_orient_selected(&mut self) {
        self.doc.ensure_meshes();
        self.checkpoint();
        let mut n = 0;
        for id in self.sel.clone() {
            if let Some(s) = self.doc.find_mut(id) {
                if s.locked {
                    continue;
                }
                let q = print::auto_orient(&Self::shape_world_tris(s));
                let new = (q * s.quat()).normalize();
                s.set_quat(new);
                let (mn, _) = s.world_bbox();
                s.pos.z -= mn.z;
                n += 1;
            }
        }
        self.status = format!("Auto-oriented {n} object(s) for the least support");
    }

    pub(super) fn open_split(&mut self) {
        let [id] = self.sel[..] else {
            self.status = "Select one object to split".into();
            return;
        };
        let Some(s) = self.doc.find(id) else { return };
        let (mn, mx) = s.world_bbox();
        let st = &mut self.print.split;
        if st.target != Some(id) {
            let size = mx - mn;
            st.axis = if size.x >= size.y && size.x >= size.z { 0 } else if size.y >= size.z { 1 } else { 2 };
            st.at = ((mn[st.axis] + mx[st.axis]) * 0.5 * 10.0).round() / 10.0;
            st.target = Some(id);
        }
        if st.size <= 0.0 {
            st.size = st.joint.default_size();
        }
        st.error = None;
        st.open = true;
    }

    pub(super) fn split_window(&mut self, ctx: &egui::Context) {
        if !self.print.split.open {
            return;
        }
        let Some(s) = self.print.split.target.and_then(|id| self.doc.find(id)) else {
            self.print.split.open = false;
            return;
        };
        let name = s.name.clone();
        let (mn, mx) = s.world_bbox();
        let mut open = true;
        let mut go = false;
        let st = &mut self.print.split;
        egui::Window::new("Split").open(&mut open).default_width(320.0).show(ctx, |ui| {
            ui.label(egui::RichText::new(format!("Split {name}")).strong());
            ui.horizontal(|ui| {
                ui.label("Cut across");
                for (k, a) in ["X", "Y", "Z"].iter().enumerate() {
                    if ui.selectable_label(st.axis == k, *a).clicked() && st.axis != k {
                        st.axis = k;
                        st.at = ((mn[k] + mx[k]) * 0.5 * 10.0).round() / 10.0;
                    }
                }
                ui.label("at");
                let k = st.axis;
                ui.add(egui::DragValue::new(&mut st.at).speed(0.25).range(mn[k]..=mx[k]).suffix(" mm").max_decimals(1));
            });
            ui.horizontal(|ui| {
                ui.label("Joint");
                egui::ComboBox::from_id_salt("joint").selected_text(st.joint.label()).show_ui(ui, |ui| {
                    for j in crate::split::Joint::ALL {
                        if ui.selectable_value(&mut st.joint, j, j.label()).changed() {
                            st.size = j.default_size();
                        }
                    }
                });
                if let Some(l) = st.joint.size_label() {
                    ui.label(l);
                    ui.add(egui::DragValue::new(&mut st.size).speed(0.1).range(1.0..=12.0).max_decimals(1));
                }
            });
            ui.label(egui::RichText::new(match st.joint {
                crate::split::Joint::Dowels => "Holes for steel dowel pins in both cut faces, at the pin's true size plus the measured hole offset.",
                crate::split::Joint::Dovetail => "A tenon on piece 1 that slides into a slot in piece 2, with the measured sliding fit.",
                crate::split::Joint::Bolts => "An ear on each side of each piece, bolted together with screws and nuts.",
                crate::split::Joint::Plain => "Flat faces, to glue.",
            }).weak());
            if let Some(e) = &st.error {
                ui.colored_label(Color32::from_rgb(210, 40, 30), e);
            }
            go = ui.button("Split").clicked();
        });
        self.print.split.open = open;
        if go {
            let (id, k, at, j, size) = (self.print.split.target.unwrap_or(0), self.print.split.axis, self.print.split.at, self.print.split.joint, self.print.split.size);
            match self.split_part(id, k, &[at], j, size) {
                Ok(msg) => {
                    self.status = msg;
                    self.print.split.open = false;
                    self.print.split.target = None;
                }
                Err(e) => self.print.split.error = Some(e),
            }
        }
    }

    /// Cuts a top-level part across axis `k` at each of `cuts` (ascending) with the joint, and
    /// puts the pieces in its place, numbered, a little apart.
    pub(super) fn split_part(&mut self, id: u64, k: usize, cuts: &[f32], joint: crate::split::Joint, size: f32) -> Result<String, String> {
        self.doc.ensure_meshes();
        let s = self.doc.find(id).ok_or("the part is gone")?;
        let (name, color) = (s.name.clone(), s.color);
        let fit = self.copilot.settings.fit();
        let mut rest = Self::shape_world_tris(s);
        let mut pieces = vec![];
        let mut hardware = vec![];
        for &at in cuts {
            let p = crate::split::split(&rest, k, at, joint, size, fit)?;
            pieces.push(p.a);
            rest = p.b;
            hardware.extend(p.hardware);
        }
        pieces.push(rest);
        self.checkpoint();
        let at = self.doc.shapes.iter().position(|x| x.id == id).unwrap_or(self.doc.shapes.len());
        self.doc.shapes.retain(|x| x.id != id);
        let base = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == ' ').to_string();
        let base = if base.is_empty() { name.clone() } else { base };
        let mut new_sel = vec![];
        for (n, mut t) in pieces.into_iter().enumerate() {
            // a little apart along the cut axis, so the pieces show as separate
            let mut shift = Vec3::ZERO;
            shift[k] = 5.0 * n as f32;
            for tri in &mut t {
                for p in tri.iter_mut() {
                    *p += shift;
                }
            }
            if let Some(nid) = self.doc.add_imported(&format!("{base} {}", n + 1), &t) {
                if let Some(ns) = self.doc.find_mut(nid) {
                    ns.color = color;
                }
                // keep the pieces where the part was in the object list
                if let Some(i) = self.doc.shapes.iter().position(|x| x.id == nid) {
                    let sh = self.doc.shapes.remove(i);
                    self.doc.shapes.insert((at + n).min(self.doc.shapes.len()), sh);
                }
                new_sel.push(nid);
            }
        }
        self.sel = new_sel;
        self.dirty = true;
        let mut msg = format!("Split {name} into {} pieces ({})", cuts.len() + 1, joint.label().to_lowercase());
        if !hardware.is_empty() {
            let mut counts: Vec<(String, usize)> = vec![];
            for h in hardware {
                match counts.iter_mut().find(|c| c.0 == h) {
                    Some(c) => c.1 += 1,
                    None => counts.push((h, 1)),
                }
            }
            msg.push_str(&format!(". You need: {}", counts.iter().map(|(h, n)| format!("{n} x {h}")).collect::<Vec<_>>().join(", ")));
        }
        Ok(msg)
    }

    /// STL triangles with CSG seams welded and T-junction cracks closed.
    pub(super) fn repaired_export_tris(&self) -> (Vec<[Vec3; 3]>, usize) {
        let mut out = Vec::new();
        let mut fixed = 0;
        for p in print::parts(&self.doc) {
            let (w, before, after) = print::repair(&p.tris);
            if !before.ok() && after.ok() {
                fixed += 1;
            }
            out.extend(print::welded_tris(&w));
        }
        (out, fixed)
    }

    pub(super) fn export_3mf(&mut self) {
        self.doc.ensure_meshes();
        let parts = print::parts(&self.doc);
        if parts.is_empty() {
            self.status = "Nothing to export (holes and hidden shapes are skipped).".into();
            return;
        }
        let Some(p) = rfd::FileDialog::new().add_filter("3MF", &["3mf"]).set_file_name("design.3mf").save_file() else {
            return;
        };
        match print::write_3mf(&p, &parts) {
            Ok(n) => self.status = format!("Exported {} objects ({n} triangles, with colours) to {}", parts.len(), p.display()),
            Err(e) => self.status = format!("3MF export failed: {e}"),
        }
    }
}
