//! The Plate window: the printer's bed drawn to scale from above, with the visible parts laid flat
//! and packed onto as many plates as needed. Parts can be copied, dragged and turned, and each
//! plate exports as its own 3MF with the parts where they are on the bed.

use super::*;
use crate::print::{self, Part};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};

#[derive(Default)]
pub struct PlateState {
    pub open: bool,
    /// Copies of each part, by shape id.
    copies: HashMap<u64, u32>,
    pub plates: Vec<Vec<Item>>,
    too_big: Vec<(u64, String)>,
    /// The design and settings the layout was made from.
    key: u64,
    pub current: usize,
    selected: Option<usize>,
}

pub struct Item {
    pub part: Part,
    /// The part's upward-facing triangles seen from above, in plate millimetres.
    tris: Vec<[[f32; 2]; 3]>,
    color: Color32,
}

impl Item {
    fn new(part: Part) -> Self {
        let c = part.colors.first().copied().unwrap_or([0.7, 0.7, 0.75]);
        let color = Color32::from_rgb((c[0] * 255.0) as u8, (c[1] * 255.0) as u8, (c[2] * 255.0) as u8);
        let mut it = Item { part, tris: vec![], color };
        it.tris = it.top_view();
        it
    }

    fn top_view(&self) -> Vec<[[f32; 2]; 3]> {
        self.part
            .tris
            .iter()
            .filter(|t| print::normal(t).z > 0.0)
            .map(|t| t.map(|p| [p.x, p.y]))
            .collect()
    }

    fn shift(&mut self, dx: f32, dy: f32) {
        self.part.transform(Mat4::from_translation(Vec3::new(dx, dy, 0.0)));
        for t in &mut self.tris {
            for p in t {
                p[0] += dx;
                p[1] += dy;
            }
        }
    }

    fn turn(&mut self) {
        let (a, b, _) = self.part.footprint();
        let c = Vec3::new((a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0, 0.0);
        self.part.transform(Mat4::from_translation(c) * Mat4::from_rotation_z(std::f32::consts::FRAC_PI_2) * Mat4::from_translation(-c));
        self.tris = self.top_view();
    }

    pub fn rect(&self) -> ([f32; 2], [f32; 2]) {
        let (a, b, _) = self.part.footprint();
        (a, b)
    }
}

impl App {
    pub(super) fn bed(&self) -> [f32; 3] {
        self.printer().map_or([220.0, 220.0, 250.0], |p| p.bed)
    }

    fn plate_key(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.doc_key().hash(&mut h);
        self.copilot.settings.printer.hash(&mut h);
        let mut c: Vec<_> = self.plate.copies.iter().collect();
        c.sort();
        format!("{c:?}").hash(&mut h);
        h.finish()
    }

    /// Packs the visible parts onto plates again (drops any hand moves).
    pub(super) fn arrange_plates(&mut self) {
        self.doc.ensure_meshes();
        let list = print::parts(&self.doc);
        for p in &list {
            self.plate.copies.entry(p.id).or_insert(1);
        }
        let (plates, too_big) = print::plates(list, &self.plate.copies, self.bed());
        self.plate.plates = plates.into_iter().map(|p| p.into_iter().map(Item::new).collect()).collect();
        self.plate.too_big = too_big;
        self.plate.key = self.plate_key();
        self.plate.current = self.plate.current.min(self.plate.plates.len().saturating_sub(1));
        self.plate.selected = None;
        self.plate_layout_changed(None);
    }

    pub(super) fn plate_parts(&self, k: usize) -> Vec<Part> {
        self.plate.plates.get(k).map(|v| v.iter().map(|i| i.part.clone()).collect()).unwrap_or_default()
    }

    pub(super) fn design_stem(&self) -> String {
        self.path.as_ref().and_then(|p| p.file_stem()).map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "design".into())
    }

    /// A plate's layout changed (`None` = all plates): earlier slices no longer match.
    fn plate_layout_changed(&mut self, _plate: Option<usize>) {}

    pub(super) fn plate_window(&mut self, ctx: &egui::Context) {
        if !self.plate.open {
            return;
        }
        if self.plate.key != self.plate_key() {
            self.arrange_plates();
        }
        let bed = self.bed();
        let printer = crate::printer::printer_label(&self.copilot.settings.printer);
        let names: Vec<(u64, String)> = self.doc.shapes.iter().filter(|s| !s.hidden && !s.hole).map(|s| (s.id, s.name.clone())).collect();
        let mut open = true;
        let mut rearrange = false;
        let mut export: Option<bool> = None;
        let mut changed: Option<usize> = None;
        let mut split: Option<u64> = None;
        let red = Color32::from_rgb(210, 40, 30);
        egui::Window::new("Plate layout").open(&mut open).default_width(560.0).default_pos([ctx.screen_rect().center().x - 280.0, 90.0]).show(ctx, |ui| {
            let st = &mut self.plate;
            let n = st.plates.len();
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(format!("{printer} - {:.0} x {:.0} mm", bed[0], bed[1])).strong());
                ui.separator();
                if ui.add_enabled(st.current > 0, egui::Button::new("<")).clicked() {
                    st.current -= 1;
                    st.selected = None;
                }
                ui.label(if n == 0 { "no plates".to_string() } else { format!("Plate {} of {n}", st.current + 1) });
                if ui.add_enabled(st.current + 1 < n, egui::Button::new(">")).clicked() {
                    st.current += 1;
                    st.selected = None;
                }
            });
            ui.horizontal(|ui| {
                rearrange = ui.button("Auto-arrange").on_hover_text("Lay every part flat and pack the plates again").clicked();
                if ui.add_enabled(st.selected.is_some(), egui::Button::new("Turn 90°")).clicked() {
                    if let Some(item) = st.selected.and_then(|i| st.plates.get_mut(st.current)?.get_mut(i)) {
                        item.turn();
                        changed = Some(st.current);
                    }
                }
                if ui.add_enabled(n > 0, egui::Button::new("Export this plate...")).clicked() {
                    export = Some(false);
                }
                if ui.add_enabled(n > 1, egui::Button::new("Export all plates...")).clicked() {
                    export = Some(true);
                }
            });
            // the bed, front edge at the bottom
            let side = ui.available_width().clamp(300.0, 620.0);
            let (resp, painter) = ui.allocate_painter(vec2(side, side), Sense::click_and_drag());
            let r = resp.rect.shrink(6.0);
            let scale = r.width().min(r.height()) / bed[0].max(bed[1]).max(1.0);
            let to_screen = |p: [f32; 2]| pos2(r.left() + p[0] * scale, r.bottom() - p[1] * scale);
            let bed_rect = Rect::from_two_pos(to_screen([0.0, 0.0]), to_screen([bed[0], bed[1]]));
            painter.rect_filled(bed_rect, 4.0, Color32::from_gray(225));
            for (k, max) in [(0usize, bed[0]), (1, bed[1])] {
                let mut v = 0.0;
                while v <= max + 1e-3 {
                    let c = if (v as i32) % 50 == 0 { Color32::from_gray(180) } else { Color32::from_gray(208) };
                    let (a, b) = if k == 0 { ([v, 0.0], [v, bed[1]]) } else { ([0.0, v], [bed[0], v]) };
                    painter.line_segment([to_screen(a), to_screen(b)], Stroke::new(1.0_f32, c));
                    v += 10.0;
                }
            }
            let m = print::PLATE_MARGIN;
            let weak = ui.visuals().weak_text_color();
            painter.rect_stroke(Rect::from_two_pos(to_screen([m, m]), to_screen([bed[0] - m, bed[1] - m])), 0.0, Stroke::new(1.0_f32, weak), StrokeKind::Inside);
            painter.text(to_screen([bed[0] / 2.0, 2.0]), Align2::CENTER_BOTTOM, "front", FontId::proportional(11.0), weak);
            // click to pick a part, drag to move it
            let to_plate = |p: Pos2| [(p.x - r.left()) / scale, (r.bottom() - p.y) / scale];
            let hit = |items: &[Item], p: [f32; 2]| items.iter().rposition(|it| {
                let (a, b) = it.rect();
                p[0] >= a[0] && p[0] <= b[0] && p[1] >= a[1] && p[1] <= b[1]
            });
            if let Some(items) = st.plates.get_mut(st.current) {
                if resp.drag_started() || resp.clicked() {
                    st.selected = resp.interact_pointer_pos().and_then(|p| hit(items, to_plate(p)));
                }
                if resp.dragged() {
                    if let Some(item) = st.selected.and_then(|i| items.get_mut(i)) {
                        let d = resp.drag_delta() / scale;
                        item.shift(d.x, -d.y);
                        changed = Some(st.current);
                    }
                }
                let problems = print::plate_problems(&items.iter().map(|i| i.part.clone()).collect::<Vec<_>>(), bed);
                let mut mesh = egui::Mesh::default();
                for (k, it) in items.iter().enumerate() {
                    let col = if st.selected == Some(k) { it.color.gamma_multiply(1.25) } else { it.color };
                    for t in &it.tris {
                        let base = mesh.vertices.len() as u32;
                        for p in t {
                            mesh.colored_vertex(to_screen(*p), col);
                        }
                        mesh.add_triangle(base, base + 1, base + 2);
                    }
                }
                painter.add(egui::Shape::mesh(mesh));
                for (k, it) in items.iter().enumerate() {
                    let (a, b) = it.rect();
                    let rr = Rect::from_two_pos(to_screen(a), to_screen(b));
                    let bad = problems.iter().any(|p| p.contains(&it.part.name));
                    let stroke = if bad {
                        Stroke::new(2.0_f32, red)
                    } else if st.selected == Some(k) {
                        Stroke::new(2.0_f32, SEL_COLOR)
                    } else {
                        Stroke::new(1.0_f32, weak)
                    };
                    painter.rect_stroke(rr, 1.0, stroke, StrokeKind::Outside);
                    if rr.width() > 36.0 {
                        painter.text(rr.center(), Align2::CENTER_CENTER, &it.part.name, FontId::proportional(11.0), Color32::BLACK);
                    }
                }
                for p in &problems {
                    ui.colored_label(red, p);
                }
            }
            for (id, name) in &st.too_big {
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(Color32::from_rgb(200, 120, 0), format!("{name} is too big for the {:.0} x {:.0} x {:.0} mm build volume and was left off.", bed[0], bed[1], bed[2]));
                    if ui.button("Split to fit").on_hover_text("Cut it evenly across its longest side into pieces that fit, joined with 4 mm dowel pins (Split... in the Inspector picks another joint)").clicked() {
                        split = Some(*id);
                    }
                });
            }
            ui.separator();
            egui::CollapsingHeader::new("Copies").default_open(false).show(ui, |ui| {
                egui::Grid::new("copies").num_columns(2).show(ui, |ui| {
                    for (id, name) in &names {
                        ui.label(name);
                        let c = st.copies.entry(*id).or_insert(1);
                        ui.add(egui::DragValue::new(c).range(1..=50).suffix(" x"));
                        ui.end_row();
                    }
                });
            });
            ui.label(egui::RichText::new("Drag parts to move them; Auto-arrange or a design change lays them out again.").weak());
        });
        if !open {
            self.plate.open = false;
        }
        if let Some(k) = changed {
            self.plate_layout_changed(Some(k));
        }
        if let Some(id) = split {
            self.split_to_fit(id);
        }
        if rearrange {
            self.arrange_plates();
            self.status = format!("Arranged {} parts on {} plate(s).", self.plate.plates.iter().map(Vec::len).sum::<usize>(), self.plate.plates.len());
        }
        if let Some(all) = export {
            self.export_plates(all);
        }
    }

    /// Cuts a part that is too big for the bed into even pieces across its longest side.
    fn split_to_fit(&mut self, id: u64) {
        let Some(s) = self.doc.find(id) else { return };
        let tris = Self::shape_world_tris(s);
        let (k, cuts) = crate::split::suggest(&tris, self.bed(), print::PLATE_MARGIN);
        if cuts.is_empty() {
            self.status = "It fits once it is turned: Auto-arrange tries every way round.".into();
            return;
        }
        let joint = crate::split::Joint::Dowels;
        self.status = match self.split_part(id, k, &cuts, joint, joint.default_size()) {
            Ok(m) => format!("{m}. If a piece is still too big, split it again across another side."),
            Err(e) => format!("Split to fit: {e}"),
        };
    }

    fn export_plates(&mut self, all: bool) {
        let stem = self.design_stem();
        let files: Vec<(usize, PathBuf)> = if all {
            let Some(dir) = rfd::FileDialog::new().set_title("Folder for the plate files").pick_folder() else { return };
            (0..self.plate.plates.len()).map(|k| (k, dir.join(format!("{stem} plate {}.3mf", k + 1)))).collect()
        } else {
            let name = if self.plate.plates.len() > 1 { format!("{stem} plate {}.3mf", self.plate.current + 1) } else { format!("{stem}.3mf") };
            let Some(mut p) = rfd::FileDialog::new().add_filter("3MF print file", &["3mf"]).set_file_name(name).save_file() else { return };
            if p.extension().is_none() {
                p.set_extension("3mf");
            }
            vec![(self.plate.current, p)]
        };
        for (k, p) in &files {
            if let Err(e) = print::write_3mf(p, &self.plate_parts(*k)) {
                self.status = format!("Could not write {}: {e}", p.display());
                return;
            }
        }
        self.status = match files.as_slice() {
            [(_, p)] => format!("Exported {}.", p.display()),
            _ => format!("Exported {} plates to {}.", files.len(), files[0].1.parent().map(|d| d.display().to_string()).unwrap_or_default()),
        };
    }
}

/// `--export-plates <folder> <design.trd> [--copies N]`: lays the design out on plates for the
/// chosen printer and writes one 3MF per plate, without a window.
pub fn export_plates_cli(args: &[String]) -> Result<String, String> {
    let i = args.iter().position(|a| a == "--export-plates").ok_or("no --export-plates")?;
    let dir = PathBuf::from(args.get(i + 1).ok_or("--export-plates needs a folder and a design")?);
    let file = PathBuf::from(args.get(i + 2).ok_or("--export-plates needs a design after the folder")?);
    let n: u32 = args.iter().position(|a| a == "--copies").and_then(|k| args.get(k + 1)).and_then(|v| v.parse().ok()).unwrap_or(1);
    let (mut doc, _) = io::load_with_versions(&file)?;
    doc.ensure_meshes();
    let set = crate::settings::Settings::load();
    let bed = print::printer(&set.printer).map_or([220.0, 220.0, 250.0], |p| p.bed);
    let list = print::parts(&doc);
    if list.is_empty() {
        return Err("the design has no visible solid parts".into());
    }
    let copies: HashMap<u64, u32> = list.iter().map(|p| (p.id, n)).collect();
    let (plates, too_big) = print::plates(list, &copies, bed);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let stem = file.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "design".into());
    let mut out = format!("{} on {} plate(s) for the {}:\n", stem, plates.len(), crate::printer::printer_label(&set.printer));
    for (k, p) in plates.iter().enumerate() {
        let path = dir.join(format!("{stem} plate {}.3mf", k + 1));
        print::write_3mf(&path, p)?;
        out.push_str(&format!("  {} ({} parts)\n", path.display(), p.len()));
    }
    for (_, n) in too_big {
        out.push_str(&format!("  {n} is too big for the bed and was left out\n"));
    }
    Ok(out)
}
