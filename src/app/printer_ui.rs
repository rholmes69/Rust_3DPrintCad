//! The Printer window: a read-only view of the printer on the local network (state, file,
//! progress, layer, time left, temperatures), the status-bar badge, and a desktop notification
//! when a print finishes, fails or pauses. The connection is off until the user turns it on.

use super::App;
use crate::sdcp::{self, Event, Found, Kind, Link, Status};
use eframe::egui::{self, RichText};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// A status colour that reads on the light theme.
fn ink(r: u8, g: u8, b: u8) -> egui::Color32 {
    let d = |v: u8| (v as f32 * 0.72) as u8;
    egui::Color32::from_rgb(d(r), d(g), d(b))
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
                    if l.notify {
                        if let Some((title, text)) = sdcp::transition(self.printer.status.as_ref(), &s) {
                            sdcp::notify(title, &text);
                            self.status = format!("{title}: {text}");
                        }
                    }
                    self.printer.status = Some(s);
                    self.printer.problem = None;
                    self.printer.updated = Some(Instant::now());
                }
                Event::Problem(p) => self.printer.problem = Some(p),
            }
        }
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

    pub(super) fn printer_window(&mut self, ctx: &egui::Context) {
        if !self.printer.open {
            return;
        }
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
            }
            ui.separator();
            changed |= ui.checkbox(&mut pl.notify, "Desktop notification when a print finishes, fails or pauses").changed();
            ui.label(
                RichText::new("Read-only: TinkerRust only asks for the status and never sends a print command. Centauri Carbon: SDCP on port 3030. Centauri Carbon 2: MQTT on port 1883, in LAN Only mode with the access code; it uses one of the few connections the printer allows.")
                    .weak(),
            );
        });
        if !open {
            self.printer.open = false;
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
