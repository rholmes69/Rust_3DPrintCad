//! The Printer window: the printer on the local network (state, file, progress, layer, time left,
//! temperatures), the status-bar badge, and a desktop notification when a print finishes, fails or
//! pauses. The connection is off until the user turns it on. On a Centauri Carbon 2 it also
//! uploads a sliced plate and starts it (always after a confirmation the user clicks), pauses,
//! resumes and stops, and keeps a print history per design.

use super::App;
use crate::cc2::{self, Control};
use crate::history::{self, Entry};
use crate::sdcp::{self, Event, Found, Kind, Link, Status};
use eframe::egui::{self, RichText};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

/// A status colour that reads on the light theme.
pub(super) fn ink(r: u8, g: u8, b: u8) -> egui::Color32 {
    let d = |v: u8| (v as f32 * 0.72) as u8;
    egui::Color32::from_rgb(d(r), d(g), d(b))
}

/// A sliced plate waiting for the user to confirm the print.
pub struct PrintPlan {
    pub gcode: PathBuf,
    /// The name it gets on the printer.
    pub file: String,
    pub design: String,
    pub plate: usize,
    pub stats: crate::slicer::Stats,
    pub material: String,
    pub parts: Vec<String>,
    /// The parts' outlines on the plate (mm) and the plate's size, for the preview.
    pub outlines: Vec<([f32; 2], [f32; 2])>,
    pub bed: [f32; 2],
    pub level_bed: bool,
    pub timelapse: bool,
}

enum UpMsg {
    Progress(u64, u64),
    Done(Result<(), String>),
}

struct UploadRun {
    rx: mpsc::Receiver<UpMsg>,
    cancel: Arc<AtomicBool>,
    sent: (u64, u64),
    /// Start the print once it's up.
    start: bool,
    entry: Entry,
    level_bed: bool,
    timelapse: bool,
}

#[derive(Default)]
pub struct PrinterState {
    pub open: bool,
    link: Option<Link>,
    status: Option<Status>,
    /// (name, firmware) as the printer reported them.
    info: Option<(String, String)>,
    problem: Option<String>,
    updated: Option<Instant>,
    /// The address being typed (applied on Enter or when the field loses focus).
    host_edit: Option<String>,
    /// The access code being typed (Carbon 2), applied the same way.
    code_edit: Option<String>,
    finding: Option<mpsc::Receiver<Result<Vec<Found>, String>>>,
    found: Option<Result<Vec<Found>, String>>,
    /// A print waiting for confirmation.
    pub plan: Option<PrintPlan>,
    upload: Option<UploadRun>,
    /// A start sent to the printer, recorded in the history when the printer accepts it.
    awaiting_start: Option<Entry>,
    /// The printer's answer to the last command, or why it wasn't sent.
    last_reply: Option<String>,
    /// Stop was clicked once; the second click sends it.
    confirm_stop: bool,
    /// The print history (loaded when first shown).
    history: Option<Vec<Entry>>,
}

impl PrinterState {
    /// Sends a command the user clicked for on the live link.
    pub fn send(&mut self, c: Control) {
        match &self.link {
            Some(k) => k.send(c),
            None => self.last_reply = Some("Not sent: the printer is not connected.".into()),
        }
    }

    /// The live status, if a print can be controlled.
    pub fn status(&self) -> Option<&Status> {
        self.status.as_ref()
    }
}

impl App {
    /// Starts, stops or restarts the link to match the settings, and takes in what it reported.
    pub(super) fn tick_printer(&mut self, ctx: &egui::Context) {
        let l = self.copilot.settings.printer_link.clone();
        let want = l.enabled && !l.host.trim().is_empty();
        if !want {
            if self.printer.link.take().is_some() {
                self.printer.status = None;
                self.printer.info = None;
                self.printer.problem = None;
            }
        } else if !self.printer.link.as_ref().is_some_and(|k| k.started == Link::key(&l)) {
            let c = ctx.clone();
            self.printer.link = Some(Link::start(&l, move || c.request_repaint()));
            self.printer.status = None;
            self.printer.info = None;
            self.printer.problem = None;
        }
        let events: Vec<Event> = self.printer.link.as_ref().map(|k| k.rx.try_iter().collect()).unwrap_or_default();
        for e in events {
            match e {
                Event::Connected { name, firmware, mainboard_id, kind } => {
                    self.printer.info = Some((name.clone(), firmware));
                    let pl = &mut self.copilot.settings.printer_link;
                    let new_id = !mainboard_id.is_empty() && pl.mainboard_id != mainboard_id;
                    let new_name = !name.is_empty() && pl.name != name;
                    // learning the kind restarts the link with it, so it isn't asked again
                    if pl.kind == Kind::Auto && kind != Kind::Auto {
                        pl.kind = kind;
                        if let Some(k) = self.printer.link.as_mut() {
                            k.started.1 = kind;
                        }
                        self.copilot.settings.save();
                    }
                    let pl = &mut self.copilot.settings.printer_link;
                    if new_id || new_name {
                        if new_id {
                            pl.mainboard_id = mainboard_id;
                        }
                        if new_name {
                            pl.name = name;
                        }
                        self.copilot.settings.save();
                    }
                }
                Event::Status(s) => {
                    if let Some((title, text)) = sdcp::transition(self.printer.status.as_ref(), &s) {
                        if l.notify {
                            sdcp::notify(title, &text);
                        }
                        self.status = format!("{title}: {text}");
                        let result = match s.code {
                            9 => Some("finished"),
                            14 => Some("failed"),
                            8 => Some("stopped"),
                            _ => None,
                        };
                        if let Some(r) = result {
                            let file = self.printer.status.as_ref().map(|p| p.file.clone()).unwrap_or_default();
                            let mut list = history::load();
                            if history::finish(&mut list, &file, r) {
                                let _ = history::save(&list);
                                self.printer.history = None;
                            }
                        }
                    }
                    if !s.active() {
                        self.printer.confirm_stop = false;
                    }
                    self.printer.status = Some(s);
                    self.printer.problem = None;
                    self.printer.updated = Some(Instant::now());
                }
                Event::Problem(p) => self.printer.problem = Some(p),
                Event::Reply { what: "camera", code: 0, .. } => {}
                Event::Reply { what, code, text } => {
                    self.printer.last_reply = Some(text.clone());
                    self.status = text;
                    if what == "start" {
                        if let Some(e) = self.printer.awaiting_start.take() {
                            if code == 0 {
                                if let Err(err) = history::add(e) {
                                    self.status = err;
                                }
                                self.printer.history = None;
                            }
                        }
                    }
                }
            }
        }
        self.poll_upload(ctx);
        if let Some(rx) = &self.printer.finding {
            match rx.try_recv() {
                Ok(r) => {
                    self.printer.found = Some(r);
                    self.printer.finding = None;
                }
                Err(mpsc::TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(200)),
                Err(mpsc::TryRecvError::Disconnected) => self.printer.finding = None,
            }
        }
    }

    fn poll_upload(&mut self, ctx: &egui::Context) {
        let Some(run) = &mut self.printer.upload else { return };
        let mut done = None;
        for m in run.rx.try_iter() {
            match m {
                UpMsg::Progress(a, t) => run.sent = (a, t),
                UpMsg::Done(r) => done = Some(r),
            }
        }
        let Some(r) = done else {
            ctx.request_repaint_after(Duration::from_millis(200));
            return;
        };
        let run = self.printer.upload.take().expect("checked above");
        match r {
            Ok(()) if run.start => {
                self.printer.last_reply = Some(format!("Uploaded {}. Starting the print...", run.entry.file));
                self.printer.send(Control::Start { file: run.entry.file.clone(), level_bed: run.level_bed, timelapse: run.timelapse });
                self.printer.awaiting_start = Some(run.entry);
            }
            Ok(()) => self.printer.last_reply = Some(format!("Uploaded {} to the printer. Start it from the printer's screen when you're ready.", run.entry.file)),
            Err(e) => self.printer.last_reply = Some(format!("Upload failed: {e}.")),
        }
        self.status = self.printer.last_reply.clone().unwrap_or_default();
    }

    /// The history list is reloaded the next time it is shown.
    pub(super) fn printer_history_changed(&mut self) {
        self.printer.history = None;
    }

    /// Opens the confirmation for printing a sliced plate.
    pub(super) fn ask_to_print(&mut self, plan: PrintPlan) {
        self.printer.plan = Some(plan);
        self.printer.open = true;
    }

    fn start_upload(&mut self, ctx: &egui::Context, start: bool) {
        let Some(plan) = self.printer.plan.take() else { return };
        let l = self.copilot.settings.printer_link.clone();
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (c, stop, gcode, file) = (ctx.clone(), cancel.clone(), plan.gcode.clone(), plan.file.clone());
        std::thread::spawn(move || {
            let tx2 = tx.clone();
            let c2 = c.clone();
            let progress = move |a: u64, t: u64| {
                let _ = tx2.send(UpMsg::Progress(a, t));
                c2.request_repaint();
            };
            let r = cc2::upload(&l.host, cc2::UPLOAD_PORT, &l.access_code, &gcode, &file, &progress, &stop);
            let _ = tx.send(UpMsg::Done(r));
            c.request_repaint();
        });
        let entry = Entry { when: history::now(), design: plan.design.clone(), plate: plan.plate, file: plan.file.clone(), estimate_s: plan.stats.seconds, grams: plan.stats.grams, result: "printing".into(), ..Default::default() };
        self.printer.last_reply = None;
        self.printer.upload = Some(UploadRun { rx, cancel, sent: (0, 0), start, entry, level_bed: plan.level_bed, timelapse: plan.timelapse });
    }

    /// The confirmation before anything goes to the printer.
    fn print_confirmation(&mut self, ctx: &egui::Context) {
        let Some(plan) = &mut self.printer.plan else { return };
        let l = &self.copilot.settings.printer_link;
        let connected = self.printer.status.is_some() && self.printer.problem.is_none();
        let busy = self.printer.status.as_ref().is_some_and(|s| s.active()) || self.printer.upload.is_some();
        let mut go: Option<bool> = None;
        let mut cancel = false;
        egui::Window::new("Print on the printer?").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]).show(ctx, |ui| {
            let who = if l.name.is_empty() { l.kind.label().to_string() } else { l.name.clone() };
            ui.label(RichText::new(format!("{} plate {} on {who} at {}", plan.design, plan.plate, l.host)).strong());
            egui::Grid::new("print_plan").num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
                ui.label("File");
                ui.label(&plan.file);
                ui.end_row();
                ui.label("Material");
                ui.label(format!("{} - {:.1} g ({:.2} m)", plan.material, plan.stats.grams, plan.stats.filament_mm / 1000.0));
                ui.end_row();
                ui.label("Time");
                ui.label(format!("{} ({} layers)", crate::slicer::format_duration(plan.stats.seconds), plan.stats.layers));
                ui.end_row();
                ui.label("Parts");
                ui.label(plan.parts.join(", "));
                ui.end_row();
            });
            // the plate from above, front edge at the bottom
            let side = 180.0;
            let (rect, _) = ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::hover());
            let scale = side / plan.bed[0].max(plan.bed[1]).max(1.0);
            let p = |q: [f32; 2]| egui::pos2(rect.left() + q[0] * scale, rect.bottom() - q[1] * scale);
            let painter = ui.painter();
            painter.rect_filled(egui::Rect::from_two_pos(p([0.0, 0.0]), p(plan.bed)), 3.0, ui.visuals().faint_bg_color);
            for (a, b) in &plan.outlines {
                painter.rect_filled(egui::Rect::from_two_pos(p(*a), p(*b)), 2.0, ink(110, 170, 230));
            }
            ui.checkbox(&mut plan.level_bed, "Level the bed first (about 3 minutes)");
            ui.checkbox(&mut plan.timelapse, "Record a timelapse");
            ui.label(RichText::new("Before you start: the plate is clear and clean, and the right filament is loaded.").color(ink(240, 190, 80)));
            if !connected {
                ui.colored_label(ink(240, 90, 90), "The printer is not connected: turn on the connection in the Printer window first.");
            } else if busy {
                ui.colored_label(ink(240, 90, 90), "The printer is busy: wait until it is idle.");
            }
            ui.horizontal(|ui| {
                let ok = connected && !busy && l.kind == Kind::Carbon2;
                if ui.add_enabled(ok, egui::Button::new(RichText::new("Upload and start print").strong())).clicked() {
                    go = Some(true);
                }
                if ui.add_enabled(ok, egui::Button::new("Upload only")).on_hover_text("Put the file on the printer and start it from the printer's screen").clicked() {
                    go = Some(false);
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
            });
        });
        if cancel {
            self.printer.plan = None;
        } else if let Some(start) = go {
            self.start_upload(ctx, start);
        }
    }

    pub(super) fn printer_window(&mut self, ctx: &egui::Context) {
        self.print_confirmation(ctx);
        if !self.printer.open {
            return;
        }
        let design = self.design_stem();
        let mut control: Option<Control> = None;
        let mut open = true;
        let mut changed = false;
        let mut find = false;
        egui::Window::new("Printer").open(&mut open).default_width(400.0).default_pos([ctx.screen_rect().right() - 760.0, 110.0]).show(ctx, |ui| {
            let st = &mut self.printer;
            let pl = &mut self.copilot.settings.printer_link;
            changed |= ui
                .checkbox(&mut pl.enabled, "Connect to my printer on the local network")
                .on_hover_text("TinkerRust only reads the printer's status. It never starts, pauses, stops or changes a print, and nothing goes to Elegoo's cloud.")
                .changed();
            ui.horizontal(|ui| {
                ui.label("Address");
                let edit = st.host_edit.get_or_insert_with(|| pl.host.clone());
                let r = ui.add(egui::TextEdit::singleline(edit).desired_width(150.0).hint_text("192.168.1.50"));
                if r.lost_focus() && edit.trim() != pl.host.trim() {
                    pl.host = edit.trim().to_string();
                    pl.mainboard_id.clear();
                    pl.name.clear();
                    pl.kind = Kind::Auto;
                    changed = true;
                }
                if st.finding.is_some() {
                    ui.spinner();
                    ui.label("Looking...");
                } else if ui.button("Find printers").on_hover_text("Ask the local network which Centauri printers are there (Carbon: UDP port 3000; Carbon 2: UDP port 52700)").clicked() {
                    find = true;
                }
            });
            if pl.kind != Kind::Carbon {
                ui.horizontal(|ui| {
                    ui.label("Access code");
                    let edit = st.code_edit.get_or_insert_with(|| pl.access_code.clone());
                    let r = ui
                        .add(egui::TextEdit::singleline(edit).password(true).desired_width(110.0))
                        .on_hover_text("Centauri Carbon 2 only: the code shown on the printer under Settings > Network > LAN Only Mode. It stays in TinkerRust's settings on this computer.");
                    if r.lost_focus() && edit.trim() != pl.access_code.trim() {
                        pl.access_code = edit.trim().to_string();
                        changed = true;
                    }
                    ui.label(RichText::new(if pl.kind == Kind::Carbon2 { "(on the printer: Settings > Network)" } else { "(Carbon 2 only)" }).weak());
                });
            }
            match &st.found {
                Some(Ok(list)) if list.is_empty() => {
                    ui.label(RichText::new("No printer answered. Check that it is on and on the same network, or type its address (on the printer: Settings > Network).").weak());
                }
                Some(Ok(list)) => {
                    for f in list.clone() {
                        let what = if f.firmware.is_empty() { f.kind.label().to_string() } else { f.firmware.clone() };
                        let label = format!("Use {} ({what}) at {}", f.name, f.ip);
                        if ui.button(label).clicked() {
                            pl.host = f.ip.clone();
                            pl.mainboard_id = f.mainboard_id.clone();
                            pl.name = f.name.clone();
                            pl.kind = f.kind;
                            pl.enabled = true;
                            st.host_edit = Some(f.ip.clone());
                            st.found = None;
                            changed = true;
                        }
                        if f.lan_only == Some(false) {
                            ui.label(RichText::new(format!("{} is not in LAN Only mode. Turn it on (on the printer: Settings > Network > LAN Only Mode) and type the access code it shows.", f.name)).color(ink(240, 190, 80)));
                        }
                    }
                }
                Some(Err(e)) => {
                    ui.colored_label(ink(240, 90, 90), e);
                }
                None => {}
            }
            ui.separator();
            if !pl.enabled {
                ui.label(RichText::new("The connection is off.").weak());
            } else if pl.host.trim().is_empty() {
                ui.label("Type the printer's address or use Find printers.");
            } else if let Some(p) = &st.problem {
                ui.colored_label(ink(240, 190, 80), format!("{p}. Trying again..."));
            } else if st.status.is_none() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(format!("Connecting to {}...", pl.host));
                });
            } else {
                let (name, fw) = st.info.clone().unwrap_or_else(|| (pl.name.clone(), String::new()));
                let name = if name.is_empty() { "the printer".to_string() } else { name };
                ui.label(format!("Connected to {name}{} at {}.", if fw.is_empty() { String::new() } else { format!(" ({fw})") }, pl.host));
            }
            if let (Some(s), true) = (&st.status, pl.enabled) {
                egui::Grid::new("printer_status").num_columns(2).spacing([16.0, 6.0]).show(ui, |ui| {
                    ui.label("State");
                    ui.label(RichText::new(s.state()).strong());
                    ui.end_row();
                    if s.active() {
                        if !s.file.is_empty() {
                            ui.label("File");
                            ui.label(&s.file);
                            ui.end_row();
                        }
                        ui.label("Progress");
                        ui.add(egui::ProgressBar::new(s.progress / 100.0).desired_width(220.0).text(format!("{:.0} %", s.progress)));
                        ui.end_row();
                        if s.layers > 0 {
                            ui.label("Layer");
                            ui.label(format!("{} of {}", s.layer, s.layers));
                            ui.end_row();
                        }
                        ui.label("Time");
                        let left = s.left().map(|l| format!(", {} left", crate::slicer::format_duration(l))).unwrap_or_default();
                        ui.label(format!("{} printing{left}", crate::slicer::format_duration(s.elapsed)));
                        ui.end_row();
                    }
                    let deg = |t: (f32, f32)| if t.1 > 0.0 { format!("{:.0} °C (target {:.0} °C)", t.0, t.1) } else { format!("{:.0} °C", t.0) };
                    for (label, t) in [("Nozzle", s.nozzle), ("Bed", s.bed), ("Chamber", s.chamber)] {
                        ui.label(label);
                        ui.label(deg(t));
                        ui.end_row();
                    }
                });
                if let Some(t) = st.updated {
                    ui.label(RichText::new(format!("Updated {:.0} s ago.", t.elapsed().as_secs_f32())).weak());
                }
                // print controls (Carbon 2 only; each is one click, stop asks twice)
                if pl.kind == Kind::Carbon2 && s.active() {
                    ui.horizontal(|ui| {
                        if s.code == 6 {
                            if ui.button("Resume").on_hover_text("Carry on printing (the printer may take a minute or two to answer)").clicked() {
                                control = Some(Control::Resume);
                            }
                        } else if !matches!(s.code, 5 | 7) && ui.button("Pause").clicked() {
                            control = Some(Control::Pause);
                        }
                        if st.confirm_stop {
                            ui.colored_label(ink(240, 90, 90), "Stop this print? It can't be resumed.");
                            if ui.button(RichText::new("Yes, stop").color(ink(240, 90, 90))).clicked() {
                                control = Some(Control::Stop);
                                st.confirm_stop = false;
                            }
                            if ui.button("No").clicked() {
                                st.confirm_stop = false;
                            }
                        } else if s.code != 7 && ui.button("Stop...").clicked() {
                            st.confirm_stop = true;
                        }
                    });
                }
            }
            if let Some(run) = &st.upload {
                ui.horizontal(|ui| {
                    let (a, t) = run.sent;
                    let f = if t > 0 { a as f32 / t as f32 } else { 0.0 };
                    ui.add(egui::ProgressBar::new(f).desired_width(220.0).text(format!("Uploading {:.1} of {:.1} MB", a as f64 / 1e6, t as f64 / 1e6)));
                    if ui.button("Cancel").clicked() {
                        run.cancel.store(true, Ordering::Relaxed);
                    }
                });
            }
            if let Some(r) = &st.last_reply {
                ui.label(r);
            }
            if pl.kind == Kind::Carbon2 {
                let list = st.history.get_or_insert_with(history::load);
                let mine: Vec<&Entry> = list.iter().filter(|e| e.design == design).rev().take(20).collect();
                egui::CollapsingHeader::new(format!("Print history: {design} ({})", mine.len())).id_salt("print_history").show(ui, |ui| {
                    if mine.is_empty() {
                        ui.label(RichText::new("No prints of this design yet. Print a sliced plate from the Plate window.").weak());
                    }
                    egui::Grid::new("history_grid").num_columns(4).spacing([12.0, 3.0]).striped(true).show(ui, |ui| {
                        for e in &mine {
                            ui.label(history::when_text(e.when));
                            ui.label(format!("plate {}", e.plate));
                            ui.label(crate::slicer::format_duration(e.estimate_s));
                            let shots = if e.snapshots.is_empty() { String::new() } else { format!(", {} snapshot(s)", e.snapshots.len()) };
                            ui.label(format!("{}{shots}", e.result)).on_hover_text(&e.file);
                            ui.end_row();
                        }
                    });
                });
            }
            ui.separator();
            changed |= ui.checkbox(&mut pl.notify, "Desktop notification when a print finishes, fails or pauses").changed();
            ui.label(
                RichText::new("Centauri Carbon 2 (MQTT on port 1883, LAN Only mode, access code): status, and print commands only when you click them. Centauri Carbon (SDCP on port 3030): status only, because its firmware can crash on unexpected commands. The Copilot and MCP never start or stop a print.")
                    .weak(),
            );
        });
        if !open {
            self.printer.open = false;
        }
        if let Some(c) = control {
            self.printer.send(c);
        }
        if self.printer.open && self.printer.status.is_some() {
            // keep "updated n s ago" moving
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        if changed {
            self.copilot.settings.save();
            self.status = "Printer connection settings saved.".into();
        }
        if find {
            let (tx, rx) = mpsc::channel();
            let c = ctx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(sdcp::discover_all(Duration::from_secs(3)));
                c.request_repaint();
            });
            self.printer.finding = Some(rx);
            self.printer.found = None;
        }
    }

    /// The printer's state in the status bar (when the connection is on); click to open the window.
    pub(super) fn printer_badge(&mut self, ui: &mut egui::Ui) {
        if !self.copilot.settings.printer_link.enabled || self.copilot.settings.printer_link.host.trim().is_empty() {
            return;
        }
        let weak = ui.visuals().weak_text_color();
        let (text, color) = match (&self.printer.status, &self.printer.problem) {
            (_, Some(_)) => ("Printer: not connected".to_string(), ink(240, 190, 80)),
            (Some(s), None) if s.active() => {
                let left = s.left().map(|l| format!(", {} left", crate::slicer::format_duration(l))).unwrap_or_default();
                (format!("Printer: {} {:.0} %{left}", s.state().to_lowercase(), s.progress), ink(110, 200, 120))
            }
            (Some(s), None) => (format!("Printer: {}", s.state().to_lowercase()), weak),
            (None, None) => ("Printer: connecting...".to_string(), weak),
        };
        if ui.add(egui::Label::new(RichText::new(text).color(color)).sense(egui::Sense::click())).on_hover_text("Open the Printer window").clicked() {
            self.printer.open = true;
        }
    }
}
