//! The Camera window: the Centauri Carbon 2's chamber camera (MJPEG on port 8080), a snapshot
//! button that files the picture with the design's print history, and an optional print check:
//! every few minutes a vision model looks at a frame for spaghetti or a part come loose. A local
//! Ollama model is the default; a cloud model runs only if chosen, with its cost shown first and
//! the Copilot's session budget applied. A bad verdict warns you and offers Pause; nothing is
//! ever paused by itself.

use super::printer_ui::ink;
use super::App;
use crate::cc2::{self, Control};
use crate::history;
use crate::llm;
use crate::openrouter;
use crate::sdcp::Kind;
use eframe::egui::{self, RichText};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// The newest frame from the stream thread: (count, JPEG, problem).
type Latest = Arc<Mutex<(u64, Option<Vec<u8>>, Option<String>)>>;

struct Stream {
    stop: Arc<AtomicBool>,
    latest: Latest,
    host: String,
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// One check's result: (looks fine, the model's note, model, cost in USD).
type Verdict = Result<(bool, String, String, Option<f64>), String>;

#[derive(Default)]
pub struct CameraState {
    pub open: bool,
    stream: Option<Stream>,
    tex: Option<egui::TextureHandle>,
    shown: u64,
    decoded_at: Option<Instant>,
    /// The JPEG on screen (what a snapshot saves).
    jpeg: Option<Vec<u8>>,
    /// The camera-on command was sent on this connection.
    asked_on: bool,
    checking: Option<mpsc::Receiver<Verdict>>,
    last_check: Option<(Instant, Verdict)>,
    /// A failing-print warning waiting for the user.
    warning: Option<String>,
}

impl App {
    fn check_model(&self) -> Option<String> {
        let m = &self.copilot.settings.camera_check.model;
        if m.is_empty() {
            llm::pick_vision(&self.copilot.local)
        } else {
            Some(m.clone())
        }
    }

    /// About what one check costs on a cloud model (an image is roughly 1,500 tokens).
    fn check_cost_estimate(&self, model: &str) -> Option<f64> {
        let id = model.strip_prefix(openrouter::PREFIX)?;
        let info = self.copilot.remote.iter().find(|c| c.id == id)?;
        Some((1_700.0 * info.price_in + 120.0 * info.price_out) / 1e6)
    }

    fn start_check(&mut self, ctx: &egui::Context) {
        let (Some(jpeg), Some(model)) = (self.camera.jpeg.clone(), self.check_model()) else { return };
        if self.over_budget(&model) {
            self.camera.last_check = Some((Instant::now(), Err("This month's cloud budget is used up (Copilot settings).".into())));
            return;
        }
        let host = self.copilot.settings.ollama_host.clone();
        let (tx, rx) = mpsc::channel();
        let c = ctx.clone();
        std::thread::spawn(move || {
            let r = llm::prepare_image(&jpeg).and_then(|(b64, _)| {
                let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(180))).http_status_as_error(false).build().into();
                llm::ask_about_image(&agent, &host, &model, &b64, cc2::CHECK_PROMPT).map(|(text, cost)| {
                    let (ok, note) = cc2::parse_check(&text);
                    (ok, note, model.clone(), cost)
                })
            });
            let _ = tx.send(r);
            c.request_repaint();
        });
        self.camera.checking = Some(rx);
    }

    /// Runs the stream while the window is open, the checks while printing, and takes in results.
    pub(super) fn tick_camera(&mut self, ctx: &egui::Context) {
        let l = self.copilot.settings.printer_link.clone();
        let usable = l.enabled && l.kind == Kind::Carbon2 && !l.host.trim().is_empty();
        if !self.camera.open || !usable {
            self.camera.stream = None;
            self.camera.asked_on = false;
        } else if self.camera.stream.as_ref().is_none_or(|s| s.host != l.host.trim()) {
            let stop = Arc::new(AtomicBool::new(false));
            let latest: Latest = Arc::new(Mutex::new((0, None, None)));
            let (st, lt, host) = (stop.clone(), latest.clone(), l.host.trim().to_string());
            std::thread::Builder::new()
                .name("camera".into())
                .spawn(move || {
                    while !st.load(Ordering::Relaxed) {
                        let r = cc2::camera_stream(&host, cc2::CAMERA_PORT, &st, &mut |jpeg| {
                            if let Ok(mut g) = lt.lock() {
                                g.0 += 1;
                                g.1 = Some(jpeg);
                                g.2 = None;
                            }
                            !st.load(Ordering::Relaxed)
                        });
                        if let Err(e) = r {
                            if let Ok(mut g) = lt.lock() {
                                g.2 = Some(e);
                            }
                        }
                        for _ in 0..12 {
                            if st.load(Ordering::Relaxed) {
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(250));
                        }
                    }
                })
                .expect("could not start the camera thread");
            self.camera.stream = Some(Stream { stop, latest, host: l.host.trim().to_string() });
        }
        // turn the camera on once the link is up (a command sent before then is dropped)
        if self.camera.stream.is_some() && !self.camera.asked_on && self.printer.status().is_some() {
            self.printer.send(Control::Camera { int: false });
            self.camera.asked_on = true;
        }
        // a new frame, at most ~6 a second
        if let Some(s) = &self.camera.stream {
            let due = self.camera.decoded_at.is_none_or(|t| t.elapsed() >= Duration::from_millis(160));
            let fresh = s.latest.lock().ok().and_then(|g| (g.0 != self.camera.shown).then(|| (g.0, g.1.clone())));
            if let (true, Some((n, Some(jpeg)))) = (due, fresh) {
                if let Ok(img) = image::load_from_memory(&jpeg) {
                    let rgba = img.to_rgba8();
                    let ci = egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw());
                    match &mut self.camera.tex {
                        Some(t) => t.set(ci, Default::default()),
                        None => self.camera.tex = Some(ctx.load_texture("chamber-camera", ci, Default::default())),
                    }
                    self.camera.jpeg = Some(jpeg);
                }
                self.camera.shown = n;
                self.camera.decoded_at = Some(Instant::now());
            }
            ctx.request_repaint_after(Duration::from_millis(160));
        }
        // the print check
        if let Some(rx) = &self.camera.checking {
            if let Ok(r) = rx.try_recv() {
                self.camera.checking = None;
                if let Ok((ok, note, model, cost)) = &r {
                    if let (true, Some(c)) = (openrouter::is_remote(model), cost) {
                        self.month_spend();
                        self.copilot.settings.spend_usd += c;
                        self.copilot.save_settings();
                    }
                    if !ok {
                        let text = if note.is_empty() { "The camera picture looks like the print is failing.".to_string() } else { note.clone() };
                        sdcp_notify("Print may be failing", &text);
                        self.camera.warning = Some(text);
                        self.camera.open = true;
                    }
                }
                self.camera.last_check = Some((Instant::now(), r));
            }
        }
        let cs = &self.copilot.settings.camera_check;
        let printing = self.printer.status().is_some_and(|s| s.active() && s.code == 13);
        let due = self.camera.last_check.as_ref().is_none_or(|(t, _)| t.elapsed() >= Duration::from_secs(cs.every_min.max(1) as u64 * 60));
        if cs.enabled && printing && due && self.camera.checking.is_none() && self.camera.jpeg.is_some() && self.camera.warning.is_none() {
            self.start_check(ctx);
        }
    }

    fn save_snapshot(&mut self) {
        let Some(jpeg) = &self.camera.jpeg else { return };
        let design = self.design_stem();
        let dir = history::snapshot_dir(&design);
        let now = history::now();
        let stamp = format!("{}-{:02}", history::when_text(now).replace([':', ' '], "-").replace("-UTC", ""), now % 60);
        let file = dir.join(format!("{stamp}.jpg"));
        let r = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&file, jpeg));
        self.status = match r {
            Ok(()) => {
                let mut list = history::load();
                let attached = history::attach(&mut list, &design, &file.to_string_lossy()) && history::save(&list).is_ok();
                if attached {
                    self.printer_history_changed();
                    format!("Snapshot saved to {} and added to the print history.", file.display())
                } else {
                    format!("Snapshot saved to {}.", file.display())
                }
            }
            Err(e) => format!("Could not save the snapshot: {e}"),
        };
    }

    pub(super) fn camera_window(&mut self, ctx: &egui::Context) {
        if !self.camera.open {
            return;
        }
        let l = self.copilot.settings.printer_link.clone();
        let mut open = true;
        let mut snapshot = false;
        let mut check_now = false;
        let mut pause = false;
        let mut open_folder = false;
        let model = self.check_model();
        let estimate = model.as_deref().and_then(|m| self.check_cost_estimate(m));
        let mut choices: Vec<String> = self.copilot.local.iter().filter(|m| m.vision).map(|m| m.name.clone()).collect();
        choices.extend(self.copilot.settings.remote_models.iter().filter(|m| self.copilot.remote.iter().any(|c| c.vision && format!("{}{}", openrouter::PREFIX, c.id) == **m)).cloned());
        let printing = self.printer.status().is_some_and(|s| s.active());
        let budget = self.copilot.settings.budget_usd;
        let spent = self.month_spend();
        egui::Window::new("Camera").open(&mut open).default_width(520.0).default_pos([ctx.screen_rect().left() + 260.0, 110.0]).show(ctx, |ui| {
            let cam = &mut self.camera;
            if !(l.enabled && l.kind == Kind::Carbon2) {
                ui.label("The camera works with the Centauri Carbon 2. Connect it in the Printer window first.");
                return;
            }
            if let Some(w) = cam.warning.clone() {
                ui.group(|ui| {
                    ui.colored_label(ink(240, 90, 90), RichText::new(format!("The print check thinks something is wrong: {w}")).strong());
                    ui.horizontal(|ui| {
                        if ui.add_enabled(printing, egui::Button::new("Pause the print")).clicked() {
                            pause = true;
                        }
                        if ui.button("It's fine, keep checking").clicked() {
                            cam.warning = None;
                        }
                    });
                });
            }
            match &cam.tex {
                Some(t) => {
                    let w = ui.available_width().min(640.0);
                    let size = t.size_vec2();
                    ui.image(egui::load::SizedTexture::new(t.id(), egui::vec2(w, w * size.y / size.x.max(1.0))));
                }
                None => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(format!("Connecting to the camera at {}:{}...", l.host, cc2::CAMERA_PORT));
                    });
                }
            }
            if let Some(e) = cam.stream.as_ref().and_then(|s| s.latest.lock().ok().and_then(|g| g.2.clone())) {
                ui.colored_label(ink(240, 190, 80), format!("{e}. Trying again..."));
            }
            ui.horizontal(|ui| {
                snapshot = ui.add_enabled(cam.jpeg.is_some(), egui::Button::new("Snapshot")).on_hover_text("Save this picture with the design's print history").clicked();
                open_folder = ui.button("Snapshots folder").clicked();
            });
            ui.separator();
            let cs = &mut self.copilot.settings.camera_check;
            ui.horizontal(|ui| {
                ui.checkbox(&mut cs.enabled, "Check the print every");
                ui.add(egui::DragValue::new(&mut cs.every_min).range(1..=60).suffix(" min"));
                ui.label("with");
                let shown = if cs.model.is_empty() { format!("local: {}", model.clone().unwrap_or_else(|| "none installed".into())) } else { cs.model.clone() };
                egui::ComboBox::from_id_salt("check_model").selected_text(shown).show_ui(ui, |ui| {
                    ui.selectable_value(&mut cs.model, String::new(), "local (automatic)");
                    for m in &choices {
                        ui.selectable_value(&mut cs.model, m.clone(), m);
                    }
                });
            });
            match (&model, estimate) {
                (None, _) => {
                    ui.label(RichText::new("No local vision model is installed. Install one in a terminal, for example `ollama pull qwen2.5vl:3b` (about 3.2 GB), or add a cloud vision model in the Copilot settings.").color(ink(240, 190, 80)));
                }
                (Some(m), Some(c)) if openrouter::is_remote(m) => {
                    let per_hour = c * 60.0 / cs.every_min.max(1) as f64;
                    ui.label(RichText::new(format!("Cloud model: about ${c:.4} per check (${per_hour:.3} per hour of printing). Counts toward the Copilot's ${budget:.2} monthly cloud budget (${spent:.4} used).")).color(ink(240, 190, 80)));
                }
                (Some(m), None) if openrouter::is_remote(m) => {
                    ui.label(RichText::new("Cloud model: open the model catalogue in the Copilot settings to see its price. Each check sends one picture.").color(ink(240, 190, 80)));
                }
                _ => {
                    ui.label(RichText::new("Runs on this PC with Ollama; the pictures stay here.").weak());
                }
            }
            ui.horizontal(|ui| {
                if cam.checking.is_some() {
                    ui.spinner();
                    ui.label("Checking...");
                } else {
                    check_now = ui.add_enabled(cam.jpeg.is_some() && model.is_some(), egui::Button::new("Check now")).clicked();
                }
                match &cam.last_check {
                    Some((t, Ok((ok, note, m, cost)))) => {
                        let price = cost.map(|c| format!(", ${c:.4}")).unwrap_or_default();
                        let verdict = if *ok { "looks fine" } else { "may be failing" };
                        let note = if note.is_empty() { String::new() } else { format!(": {note}") };
                        ui.label(RichText::new(format!("{:.0} min ago, {m}{price}: {verdict}{note}", t.elapsed().as_secs_f32() / 60.0)).weak());
                    }
                    Some((_, Err(e))) => {
                        ui.colored_label(ink(240, 90, 90), e);
                    }
                    None => {}
                }
            });
            ui.label(RichText::new("Checks run only while printing. A bad verdict shows a warning and a notification; the print is paused only if you click Pause.").weak());
        });
        if !open {
            self.camera.open = false;
        }
        if snapshot {
            self.save_snapshot();
        }
        if check_now {
            self.start_check(ctx);
        }
        if pause {
            self.printer.send(Control::Pause);
            self.camera.warning = None;
        }
        if open_folder {
            let dir = history::snapshot_dir(&self.design_stem());
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::process::Command::new("explorer").arg(&dir).spawn();
        }
    }
}

fn sdcp_notify(title: &str, text: &str) {
    crate::sdcp::notify(title, text);
}
