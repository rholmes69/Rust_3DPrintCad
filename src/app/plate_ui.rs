//! The Plate window: the printer's bed drawn to scale from above, with the visible parts laid flat
//! and packed onto as many plates as needed. Parts can be copied, dragged and turned, and each
//! plate exports as its own 3MF with the parts where they are on the bed, opens in Elegoo Slicer,
//! or slices in the background for the slicer's own print time, filament and cost.

use super::*;
use crate::print::{self, Part};
use crate::slicer::{self, Sliced};
use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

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
    /// Plates sliced since their layout last changed, by plate index.
    pub sliced: BTreeMap<usize, Sliced>,
    /// Slice plate 1 as soon as the window opens (`--slice`).
    pub slice_on_start: bool,
    /// Open the print confirmation once plate 1 is sliced (`--print-plate`; nothing is sent without a click).
    pub print_on_start: bool,
    slicing: Option<SliceRun>,
    slice_error: Option<String>,
    /// The slicer found on this PC (looked for once).
    slicer_exe: Option<Option<PathBuf>>,
    /// Quality and filament profiles for the settings pickers: (what they are for, processes, filaments).
    slicer_lists: Option<(String, Vec<String>, Vec<String>)>,
}

/// Plates being sliced in the background, one after another.
struct SliceRun {
    rx: mpsc::Receiver<(usize, Result<Sliced, String>)>,
    cancel: Arc<AtomicBool>,
    plates: Vec<usize>,
    done: usize,
    started: Instant,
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
        self.copilot.settings.material.hash(&mut h);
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
    fn plate_layout_changed(&mut self, plate: Option<usize>) {
        match plate {
            Some(k) => {
                self.plate.sliced.remove(&k);
            }
            None => self.plate.sliced.clear(),
        }
    }

    fn slicer_exe(&mut self) -> Option<PathBuf> {
        if self.plate.slicer_exe.is_none() {
            self.plate.slicer_exe = Some(slicer::find(&self.copilot.settings.slicer));
        }
        self.plate.slicer_exe.clone().flatten()
    }

    fn write_plate(&self, k: usize, file: &std::path::Path) -> Result<(), String> {
        let (bytes, _) = print::three_mf_bytes(&self.plate_parts(k))?;
        std::fs::write(file, bytes).map_err(|e| format!("could not write {}: {e}", file.display()))
    }

    /// Slices the given plates one after another on a background thread.
    fn start_slicing(&mut self, ctx: &egui::Context, plates: Vec<usize>) {
        let Some(exe) = self.slicer_exe() else {
            self.plate.slice_error = Some("Elegoo Slicer was not found. Install it, or set its path under Slicer settings.".into());
            return;
        };
        let stem = self.design_stem();
        let base = std::env::temp_dir().join("TinkerRust").join("slice");
        let mut jobs = vec![];
        for &k in &plates {
            let dir = base.join(format!("plate {}", k + 1));
            if let Err(e) = std::fs::create_dir_all(&dir) {
                self.plate.slice_error = Some(format!("Could not create {}: {e}", dir.display()));
                return;
            }
            let model = dir.join(format!("{stem} plate {}.3mf", k + 1));
            if let Err(e) = self.write_plate(k, &model) {
                self.plate.slice_error = Some(e);
                return;
            }
            let print = slicer::Target::from_settings(&self.copilot.settings);
            jobs.push((k, slicer::Job { exe: exe.clone(), model, out_dir: dir, print, slicer: self.copilot.settings.slicer.clone() }));
        }
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (c, stop) = (ctx.clone(), cancel.clone());
        std::thread::spawn(move || {
            for (k, job) in jobs {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let r = slicer::slice(&job, &stop);
                if tx.send((k, r)).is_err() {
                    break;
                }
                c.request_repaint();
            }
        });
        for k in &plates {
            self.plate.sliced.remove(k);
        }
        self.plate.slice_error = None;
        self.plate.slicing = Some(SliceRun { rx, cancel, plates, done: 0, started: Instant::now() });
    }

    /// Takes in finished slices.
    pub(super) fn poll_slicer(&mut self, ctx: &egui::Context) {
        let Some(run) = &mut self.plate.slicing else { return };
        let mut finished = false;
        loop {
            match run.rx.try_recv() {
                Ok((k, Ok(r))) => {
                    run.done += 1;
                    self.status = format!("Plate {} sliced: {}, {:.1} g of filament.", k + 1, slicer::format_duration(r.stats.seconds), r.stats.grams);
                    self.plate.sliced.insert(k, r);
                }
                Ok((k, Err(e))) => {
                    run.done += 1;
                    self.plate.slice_error = Some(format!("Plate {}: {e}", k + 1));
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    finished = true;
                    break;
                }
            }
        }
        if finished || run.done >= run.plates.len() {
            self.plate.slicing = None;
        } else {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }

    fn open_in_slicer(&mut self) {
        let Some(exe) = self.slicer_exe() else {
            self.plate.slice_error = Some("Elegoo Slicer was not found. Install it, or set its path under Slicer settings.".into());
            return;
        };
        let k = self.plate.current;
        let dir = std::env::temp_dir().join("TinkerRust").join("open");
        let file = dir.join(format!("{} plate {}.3mf", self.design_stem(), k + 1));
        let r = std::fs::create_dir_all(&dir).map_err(|e| e.to_string()).and_then(|_| self.write_plate(k, &file));
        self.status = match r.and_then(|_| slicer::open_in_slicer(&exe, &file)) {
            Ok(()) => format!("Opened plate {} in {}. Pick the {} printer there if it isn't already.", k + 1, slicer::slicer_name(&exe), crate::printer::printer_label(&self.copilot.settings.printer)),
            Err(e) => format!("Could not open the slicer: {e}"),
        };
    }

    fn save_gcode(&mut self, k: usize) {
        let Some(r) = self.plate.sliced.get(&k) else { return };
        let name = format!("{} plate {}.gcode", self.design_stem(), k + 1);
        let Some(mut p) = rfd::FileDialog::new().add_filter("G-code", &["gcode"]).set_file_name(name).save_file() else { return };
        if p.extension().is_none() {
            p.set_extension("gcode");
        }
        self.status = match std::fs::copy(&r.gcode, &p) {
            Ok(_) => format!("Saved {}.", p.display()),
            Err(e) => format!("Could not save {}: {e}", p.display()),
        };
    }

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
        if std::mem::take(&mut self.plate.slice_on_start) && !self.plate.plates.is_empty() {
            self.start_slicing(ctx, vec![0]);
        }
        let mut slice: Option<Vec<usize>> = None;
        let mut open_slicer = false;
        let mut save_gcode: Option<usize> = None;
        let mut print_plate: Option<usize> = None;
        let link = &self.copilot.settings.printer_link;
        let can_print = link.enabled && link.kind == crate::sdcp::Kind::Carbon2;
        if self.plate.print_on_start && self.plate.sliced.contains_key(&0) {
            self.plate.print_on_start = false;
            print_plate = Some(0);
        }
        let mut slicer_changed = false;
        let exe = self.slicer_exe();
        let target = slicer::Target::from_settings(&self.copilot.settings);
        // the pickers' lists, for the chosen printer and nozzle
        let list_key = format!("{exe:?}/{}/{}", target.printer, target.nozzle);
        if self.plate.slicer_lists.as_ref().is_none_or(|l| l.0 != list_key) {
            let lists = exe.as_ref().zip(slicer::vendor_folder(&target.printer)).and_then(|(e, (v, _))| slicer::Profiles::open(e, v).ok()).map(|p| (slicer::processes(&p, &target), slicer::filaments(&p, &target))).unwrap_or_default();
            self.plate.slicer_lists = Some((list_key, lists.0, lists.1));
        }
        let material = crate::printer::material(&self.copilot.settings.material).name;
        let slicer_set = &mut self.copilot.settings.slicer;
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
            ui.horizontal(|ui| {
                if let Some(run) = &st.slicing {
                    ui.spinner();
                    let k = run.plates.get(run.done).copied().unwrap_or(0);
                    ui.label(format!("Slicing plate {} ({} of {})... {:.0} s", k + 1, run.done + 1, run.plates.len(), run.started.elapsed().as_secs_f32()));
                    if ui.button("Cancel").clicked() {
                        run.cancel.store(true, Ordering::Relaxed);
                    }
                } else {
                    let tip = match &exe {
                        Some(e) => format!("Slice with {} in the background for the exact print time, filament and cost", slicer::slicer_name(e)),
                        None => "Elegoo Slicer was not found: set its path under Slicer settings".into(),
                    };
                    if ui.add_enabled(n > 0 && exe.is_some(), egui::Button::new("Slice plate")).on_hover_text(tip).clicked() {
                        slice = Some(vec![st.current]);
                    }
                    if ui.add_enabled(n > 1 && exe.is_some(), egui::Button::new("Slice all")).clicked() {
                        slice = Some((0..n).collect());
                    }
                    if ui.add_enabled(n > 0 && exe.is_some(), egui::Button::new("Open in slicer")).on_hover_text("Open this plate in the slicer's window, parts where they are").clicked() {
                        open_slicer = true;
                    }
                }
            });
            if let Some(r) = st.sliced.get(&st.current) {
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new(format!("Plate {}: {}, {:.1} g of {material} ({:.2} m), cost {:.2}, {} layers", st.current + 1, slicer::format_duration(r.stats.seconds), r.stats.grams, r.stats.filament_mm / 1000.0, r.stats.cost, r.stats.layers)).strong())
                        .on_hover_text(format!("{} in {:.0} s with {} / {} / {}. The cost uses the filament profile's price per kg.", r.slicer, r.took, r.profiles.machine, r.profiles.process, r.profiles.filament));
                    if ui.button("Save G-code...").clicked() {
                        save_gcode = Some(st.current);
                    }
                    let tip = if can_print { "Upload this plate to the printer and start it, after you confirm" } else { "Needs the Centauri Carbon 2 connected in the Printer window" };
                    if ui.add_enabled(can_print, egui::Button::new("Print on printer...")).on_hover_text(tip).clicked() {
                        print_plate = Some(st.current);
                    }
                });
            }
            if let Some(e) = &st.slice_error {
                ui.colored_label(red, e);
            }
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
            egui::CollapsingHeader::new("Slicer settings").default_open(false).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Slicer");
                    let hint = exe.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "elegoo-slicer.exe".into());
                    slicer_changed |= ui.add(egui::TextEdit::singleline(&mut slicer_set.path).desired_width(260.0).hint_text(hint)).on_hover_text("Leave empty to find Elegoo Slicer or OrcaSlicer in Program Files").lost_focus();
                    if ui.button("Browse...").clicked() {
                        if let Some(p) = rfd::FileDialog::new().add_filter("Slicer", &["exe"]).pick_file() {
                            slicer_set.path = p.display().to_string();
                            slicer_changed = true;
                        }
                    }
                });
                let lists = st.slicer_lists.clone().unwrap_or_default();
                if lists.1.is_empty() {
                    ui.label(egui::RichText::new(format!("No slicer profiles for the {printer}. Choose an Elegoo Centauri printer under Print > Printer.")).weak());
                } else {
                    for (label, value, options) in [("Quality", &mut slicer_set.process, &lists.1), ("Filament", &mut slicer_set.filament, &lists.2)] {
                        ui.horizontal(|ui| {
                            ui.label(label);
                            let shown = if value.is_empty() || !options.contains(value) { "Automatic".to_string() } else { value.clone() };
                            egui::ComboBox::from_id_salt(label).selected_text(shown).width(260.0).show_ui(ui, |ui| {
                                slicer_changed |= ui.selectable_value(value, String::new(), "Automatic").changed();
                                for o in options {
                                    slicer_changed |= ui.selectable_value(value, o.clone(), o).changed();
                                }
                            });
                        });
                    }
                    ui.label(egui::RichText::new("Automatic: 0.20 mm Standard, and the Elegoo filament for the material chosen under Print > Material.").weak());
                }
            });
            ui.label(egui::RichText::new("Drag parts to move them; Auto-arrange or a design change lays them out again.").weak());
        });
        if slicer_changed {
            self.plate.slicer_exe = None;
            self.plate.slicer_lists = None;
            self.copilot.settings.save();
            self.status = "Slicer settings saved.".into();
        }
        if let Some(plates) = slice {
            self.start_slicing(ctx, plates);
        }
        if open_slicer {
            self.open_in_slicer();
        }
        if let Some(k) = save_gcode {
            self.save_gcode(k);
        }
        if let Some(k) = print_plate {
            if let Some(r) = self.plate.sliced.get(&k) {
                let items = self.plate.plates.get(k).map(|v| v.as_slice()).unwrap_or(&[]);
                let stem = self.design_stem();
                let bed = self.bed();
                let plan = super::printer_ui::PrintPlan {
                    gcode: r.gcode.clone(),
                    file: crate::cc2::printer_file_name(&format!("{stem} plate {}", k + 1)),
                    design: stem,
                    plate: k + 1,
                    stats: r.stats.clone(),
                    material: crate::printer::material(&self.copilot.settings.material).name.to_string(),
                    parts: items.iter().map(|i| i.part.name.clone()).collect(),
                    outlines: items.iter().map(|i| {
                        let (a, b, _) = i.part.footprint();
                        (a, b)
                    }).collect(),
                    bed: [bed[0], bed[1]],
                    level_bed: true,
                    timelapse: false,
                };
                self.ask_to_print(plan);
            }
        }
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
/// chosen printer and writes one 3MF per plate, without a window. `--slice-plates` does the same
/// and slices each plate with Elegoo Slicer, printing the time, filament and cost.
pub fn export_plates_cli(args: &[String]) -> Result<String, String> {
    let i = args.iter().position(|a| a == "--export-plates" || a == "--slice-plates").ok_or("no --export-plates")?;
    let slice = args[i] == "--slice-plates";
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
        for problem in print::plate_problems(p, bed) {
            out.push_str(&format!("  warning: {problem}\n"));
        }
        if slice {
            let exe = slicer::find(&set.slicer).ok_or("Elegoo Slicer is not installed (or set its path in the Plate window's Slicer settings)")?;
            let job = slicer::Job { exe, model: path.clone(), out_dir: dir.join(format!("plate {}", k + 1)), print: slicer::Target::from_settings(&set), slicer: set.slicer.clone() };
            let r = slicer::slice(&job, &AtomicBool::new(false))?;
            out.push_str(&format!(
                "  sliced with {} in {:.0} s ({} / {} / {}): {}, {:.1} g of filament ({:.2} m), cost {:.2}, {} layers\n  wrote {}\n",
                r.slicer, r.took, r.profiles.machine, r.profiles.process, r.profiles.filament,
                slicer::format_duration(r.stats.seconds), r.stats.grams, r.stats.filament_mm / 1000.0, r.stats.cost, r.stats.layers,
                r.gcode.display()
            ));
        }
    }
    for (_, n) in too_big {
        out.push_str(&format!("  {n} is too big for the bed and was left out\n"));
    }
    Ok(out)
}
