//! AI Copilot panel: chat UI, model selection (local Ollama or OpenRouter cloud),
//! picture attachments, and applying streamed commands as one undo step.

use super::*;
use crate::copilot::{self as cp, Command, Effect};
use crate::llm::{self, ChatMsg, Event, LocalModel, Request};
use crate::openrouter as orr;
use crate::settings::Settings;

const MAX_PICTURES: usize = 9;
const SUGGESTIONS: &[&str] = &[
    "A 50 x 30 mm name tag, 3 mm thick, with a 5 mm keyring hole",
    "A simple house: a box with a roof on top and a door hole",
    "A phone stand: a base plate with a 70° back rest and a front lip",
    "A pencil cup: a tube 70 mm tall with a closed bottom",
    "6 pegs in a circle of radius 30 mm on a round base",
];

#[derive(Clone, Copy, PartialEq)]
enum LogKind {
    Ok,
    Err,
    Warn,
}

#[derive(Clone, Copy, PartialEq)]
enum Role {
    User,
    Ai,
    Note,
}

struct Msg {
    role: Role,
    text: String,
    /// one line per applied command (and check warning)
    log: Vec<(LogKind, String)>,
    status: String,
    meta: String,
    described: Option<String>,
    pictures: usize,
    error: bool,
    streaming: bool,
}

impl Msg {
    fn new(role: Role, text: impl Into<String>) -> Self {
        Self {
            role,
            text: text.into(),
            log: vec![],
            status: String::new(),
            meta: String::new(),
            described: None,
            pictures: 0,
            error: false,
            streaming: false,
        }
    }
}

struct Attachment {
    name: String,
    b64: String,
    tex: egui::TextureHandle,
}

pub struct Copilot {
    pub open: bool,
    pub(super) client: llm::Client,
    pub(super) settings: Settings,
    pub(super) local: Vec<LocalModel>,
    local_err: Option<String>,
    local_loaded: bool,
    pub(super) remote: Vec<orr::ModelInfo>,
    remote_err: Option<String>,
    remote_loading: bool,
    key_status: Option<Result<String, String>>,
    show_settings: bool,
    browse: bool,
    query: String,
    msgs: Vec<Msg>,
    input: String,
    pub(super) busy: bool,
    turn_model: String,
    turn_prompt: String,
    attachments: Vec<Attachment>,
    /// Document before the current answer; pushed to undo on the first change.
    before: Option<Document>,
    pushed: bool,
    last: Vec<u64>,
    focus: bool,
    history: Vec<ChatMsg>,
    /// `--copilot "<prompt>"` on the command line: sent once the model list arrives.
    startup_prompt: Option<String>,
    /// The auto-picked model was too big for memory this session; use this one instead.
    mem_fallback: Option<String>,
    /// Commands applied in the current answer (for the review round).
    turn_cmds: Vec<Command>,
    turn_warnings: Vec<String>,
    turn_described: Option<String>,
    review_round: u8,
}

impl Copilot {
    pub fn new(ctx: &egui::Context) -> Self {
        let mut settings = Settings::load();
        let args: Vec<String> = std::env::args().collect();
        let arg = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned();
        let startup_prompt = arg("--copilot");
        // session-only model override (not saved)
        if let Some(m) = arg("--copilot-model") {
            settings.model = m;
        }
        orr::set_key(&settings.openrouter_key);
        let repaint_ctx = ctx.clone();
        let client = llm::Client::new(settings.ollama_host.clone(), move || repaint_ctx.request_repaint());
        client.send(Request::ListLocal);
        // prices for cost estimates
        let remote_loading = orr::has_key();
        if remote_loading {
            client.send(Request::ListRemote);
        }
        Self {
            open: settings.copilot_open,
            client,
            settings,
            local: vec![],
            local_err: None,
            local_loaded: false,
            remote: vec![],
            remote_err: None,
            remote_loading,
            key_status: None,
            show_settings: false,
            browse: false,
            query: String::new(),
            msgs: vec![],
            input: String::new(),
            busy: false,
            turn_model: String::new(),
            turn_prompt: String::new(),
            attachments: vec![],
            before: None,
            pushed: false,
            last: vec![],
            focus: false,
            history: vec![],
            startup_prompt,
            mem_fallback: None,
            turn_cmds: vec![],
            turn_warnings: vec![],
            turn_described: None,
            review_round: 0,
        }
    }

    pub fn focus(&mut self) {
        self.open = true;
        self.focus = true;
    }

    pub(super) fn builder_model(&self) -> Option<String> {
        if !self.settings.model.is_empty() {
            return Some(self.settings.model.clone());
        }
        self.mem_fallback.clone().or_else(|| llm::pick_builder(&self.local))
    }

    pub(super) fn vision_model(&self, builder: &str) -> Option<String> {
        if !self.settings.vision_model.is_empty() {
            return Some(self.settings.vision_model.clone());
        }
        if orr::is_remote(builder) {
            let id = orr::model_id(builder);
            // a cloud builder that can see reads the pictures itself
            if self.remote.iter().find(|m| m.id == id).is_none_or(|m| m.vision) {
                return Some(builder.to_string());
            }
        }
        llm::pick_vision(&self.local)
    }

    pub(super) fn save_settings(&mut self) {
        self.settings.copilot_open = self.open;
        // don't persist a --copilot-model override
        let mut s = self.settings.clone();
        if let Some(m) = std::env::args().skip_while(|a| a != "--copilot-model").nth(1) {
            if s.model == m {
                s.model = Settings::load().model;
            }
        }
        // nor a --mcp switch
        if std::env::args().any(|a| a == "--mcp") {
            s.mcp_enabled = Settings::load().mcp_enabled;
        }
        s.save();
    }
}

impl App {
    // ------------------------------------------------------------ events

    pub(super) fn copilot_poll(&mut self) {
        if self.copilot.local_loaded {
            if let Some(p) = self.copilot.startup_prompt.take() {
                self.copilot.open = true;
                self.copilot_send(p);
            }
        }
        while let Ok(ev) = self.copilot.client.rx.try_recv() {
            match ev {
                Event::LocalModels(r) => {
                    self.copilot.local_loaded = true;
                    match r {
                        Ok(m) => {
                            self.copilot.local = m;
                            self.copilot.local_err = None;
                        }
                        Err(e) => {
                            self.copilot.local.clear();
                            self.copilot.local_err = Some(e);
                        }
                    }
                }
                Event::RemoteModels(r) => {
                    self.copilot.remote_loading = false;
                    match r {
                        Ok(m) => {
                            self.copilot.remote = m;
                            self.copilot.remote_err = None;
                        }
                        Err(e) => self.copilot.remote_err = Some(e),
                    }
                }
                Event::KeyStatus(r) => self.copilot.key_status = Some(r),
                Event::PlanStatus(s) => self.mv_status(s),
                Event::Routed(m) => {
                    self.copilot.turn_model = m.clone();
                    if let Some(msg) = self.streaming_msg() {
                        msg.meta = format!("quick edit → {}", llm::display_model(&m));
                    }
                }
                Event::Usage(u) => self.on_usage(u),
                e @ (Event::BenchStatus(_) | Event::BenchRow(_) | Event::BenchDone) => self.bench_event(e),
                Event::Planned(r) => self.mv_planned(r),
                Event::Status(s) => {
                    if let Some(m) = self.streaming_msg() {
                        m.status = s;
                    }
                }
                Event::Described { model, text, secs } => {
                    self.copilot.turn_described = Some(text.clone());
                    if let Some(m) = self.streaming_msg() {
                        m.described = Some(text);
                        m.meta = format!("picture read by {} in {secs:.0}s", llm::display_model(&model));
                    }
                }
                Event::Delta { reply, commands } => {
                    if let Some(m) = self.streaming_msg() {
                        m.text = reply;
                    }
                    self.copilot_apply_all(&commands);
                }
                Event::Done { model, reply, commands, secs } => {
                    self.copilot_apply_all(&commands);
                    if self.copilot_maybe_review(&model, &reply, secs) {
                        continue;
                    }
                    if model != self.copilot.turn_model && self.copilot.settings.model.is_empty() {
                        // the auto-picked model didn't fit in memory: keep using the one that worked
                        self.copilot.mem_fallback = Some(model.clone());
                    }
                    let model = llm::display_model(&model);
                    let mut summary = String::new();
                    if let Some(m) = self.streaming_msg() {
                        if !reply.trim().is_empty() {
                            m.text = reply;
                        }
                        if m.text.trim().is_empty() {
                            m.text = if m.log.is_empty() { "(no changes)".into() } else { "Done.".into() };
                        }
                        m.streaming = false;
                        m.status.clear();
                        let lead = if m.meta.is_empty() { String::new() } else { format!("{} · ", m.meta) };
                        m.meta = format!("{lead}{model} · {secs:.1}s");
                        summary = m.text.clone();
                        let ok: Vec<&str> = m.log.iter().filter(|(k, _)| *k == LogKind::Ok).map(|(_, l)| l.as_str()).collect();
                        if !ok.is_empty() {
                            summary += &format!(" (did: {})", ok.join("; "));
                        }
                    }
                    let prompt = std::mem::take(&mut self.copilot.turn_prompt);
                    self.copilot.history.push(ChatMsg { role: "user".into(), content: prompt });
                    self.copilot.history.push(ChatMsg { role: "assistant".into(), content: summary });
                    self.copilot_finish();
                }
                Event::Error(e) => {
                    let cancelled = e == "cancelled";
                    if let Some(m) = self.streaming_msg() {
                        m.streaming = false;
                        m.status.clear();
                        m.error = !cancelled;
                        let applied = m.log.iter().filter(|(k, _)| *k == LogKind::Ok).count();
                        m.text = if cancelled {
                            if applied > 0 {
                                format!("Stopped. {applied} change(s) were made; Undo reverts them all.")
                            } else {
                                "Stopped.".into()
                            }
                        } else {
                            e
                        };
                    }
                    self.copilot_finish();
                }
            }
        }
    }

    /// A note in the chat (e.g. what an external agent did), with optional log lines.
    pub(super) fn copilot_note(&mut self, text: String, log: Vec<String>) {
        let mut m = Msg::new(Role::Note, text);
        m.log = log
            .into_iter()
            .map(|l| (if l.starts_with("error") || l.starts_with("skipped") { LogKind::Err } else if l.starts_with("warning") { LogKind::Warn } else { LogKind::Ok }, l))
            .collect();
        self.copilot.msgs.push(m);
    }

    /// The Copilot's latest answer and what it changed (for ask_copilot).
    pub(super) fn copilot_last_answer(&self) -> String {
        let Some(m) = self.copilot.msgs.iter().rev().find(|m| matches!(m.role, Role::Ai) || m.error) else {
            return "(no answer)".into();
        };
        let mut s = m.text.clone();
        for (_, l) in &m.log {
            s.push_str("\n- ");
            s.push_str(l);
        }
        s
    }

    /// Add "1234 tokens · $0.002" to the answer being streamed.
    pub(super) fn note_usage(&mut self, line: String) {
        if let Some(m) = self.streaming_msg() {
            m.meta = if m.meta.is_empty() { line } else { format!("{} · {line}", m.meta) };
        }
    }

    fn streaming_msg(&mut self) -> Option<&mut Msg> {
        self.copilot.msgs.iter_mut().rev().find(|m| m.streaming)
    }

    fn copilot_finish(&mut self) {
        self.copilot.busy = false;
        self.copilot.turn_cmds.clear();
        self.copilot.turn_warnings.clear();
        self.copilot.turn_described = None;
        self.copilot.review_round = 0;
        self.copilot.before = None;
        self.copilot.pushed = false;
        if self.copilot.history.len() > 16 {
            let n = self.copilot.history.len() - 16;
            self.copilot.history.drain(..n);
        }
    }

    fn copilot_apply_all(&mut self, cmds: &[Command]) {
        for c in cmds {
            if c.action == "chat" {
                continue;
            }
            let (kind, line, warnings) = self.copilot_apply(c);
            if kind == LogKind::Ok && cp::is_mutating(&c.action) {
                self.copilot.turn_cmds.push(c.clone());
            }
            self.copilot.turn_warnings.extend(warnings.iter().cloned());
            if let Some(m) = self.streaming_msg() {
                m.log.push((kind, line));
                for w in warnings {
                    m.log.push((LogKind::Warn, w));
                }
            }
        }
    }

    /// Apply one command; the first change of an answer opens its single undo step.
    /// After an answer: if the geometry check found problems, reset the design and ask the
    /// model once for a corrected answer (still one undo step). Returns true if a review started.
    fn copilot_maybe_review(&mut self, model: &str, reply: &str, secs: f32) -> bool {
        if !self.copilot.settings.review || self.copilot.review_round > 0 || self.copilot.turn_warnings.is_empty() {
            return false;
        }
        let Some(before) = self.copilot.before.clone() else { return false };
        let problems = std::mem::take(&mut self.copilot.turn_warnings);
        let cmds = std::mem::take(&mut self.copilot.turn_cmds);
        if let Some(m) = self.streaming_msg() {
            if !reply.trim().is_empty() {
                m.text = reply.to_string();
            }
            m.streaming = false;
            m.status.clear();
            m.meta = format!("{} · {secs:.1}s · checking found {} problem(s)", llm::display_model(model), problems.len());
        }
        // reset to before this answer; the undo entry for it is already in place
        self.doc = before;
        self.sel.clear();
        self.copilot.last.clear();
        let mut request = self.copilot.turn_prompt.clone();
        if let Some(d) = &self.copilot.turn_described {
            request += &format!("\n\nPicture description from the vision model:\n{d}");
        }
        let prompt = cp::review_prompt(&request, &cmds, &problems);
        let mut m = Msg::new(Role::Ai, "");
        m.streaming = true;
        m.status = format!("Fixing {} problem(s)…", problems.len());
        self.copilot.msgs.push(m);
        self.copilot.review_round += 1;
        let scene = cp::describe_scene(&self.doc, &self.sel);
        self.copilot.client.send(Request::Chat(llm::ChatReq {
            model: model.to_string(),
            vision_model: None,
            history: self.copilot.history.clone(),
            scene,
            prompt,
            images: vec![],
            fallback: None,
            quick_model: None,
            router_model: None,
        }));
        true
    }

    fn copilot_apply(&mut self, c: &Command) -> (LogKind, String, Vec<String>) {
        if cp::is_mutating(&c.action) && !self.copilot.pushed {
            if let Some(b) = self.copilot.before.clone() {
                self.push_undo(b);
                self.copilot.pushed = true;
            }
        }
        let mut last = std::mem::take(&mut self.copilot.last);
        let r = cp::apply(&mut self.doc, &mut self.sel, &mut last, c);
        self.copilot.last = last;
        match r {
            Ok((line, effect)) => {
                let mut warnings = vec![];
                match effect {
                    Effect::None => {}
                    Effect::Warnings(w) => warnings = w,
                    Effect::View(v) => self.apply_view(&v),
                    Effect::Undo | Effect::Redo => {
                        if effect == Effect::Undo {
                            self.undo();
                        } else {
                            self.redo();
                        }
                        self.copilot.before = Some(self.doc.clone());
                        self.copilot.pushed = false;
                    }
                }
                (LogKind::Ok, line, warnings)
            }
            Err(e) => (LogKind::Err, format!("{}: {e}", c.action), vec![]),
        }
    }

    pub(super) fn apply_view(&mut self, v: &str) {
        match v {
            "top" => self.cam.set_angles(-90.0, 89.0),
            "front" => self.cam.set_angles(-90.0, 0.0),
            "right" => self.cam.set_angles(0.0, 0.0),
            "home" => self.cam = Camera { ortho: self.cam.ortho, ..Camera::default() },
            _ => self.fit_view(),
        }
    }

    // ------------------------------------------------------------ sending

    pub(super) fn copilot_send(&mut self, text: String) {
        let text = text.trim().to_string();
        if self.copilot.busy || (text.is_empty() && self.copilot.attachments.is_empty()) {
            return;
        }
        self.copilot.input.clear();
        let pictures = std::mem::take(&mut self.copilot.attachments);
        let mut user = Msg::new(Role::User, if text.is_empty() { "(build what's in the picture)".to_string() } else { text.clone() });
        user.pictures = pictures.len();
        self.copilot.msgs.push(user);

        // questions about the printer are answered from the printer connection
        if pictures.is_empty() && cp::asks_printer_status(&text) {
            let mut m = Msg::new(Role::Ai, crate::sdcp::status_report(false));
            m.meta = "printer connection · no model needed".into();
            self.copilot.msgs.push(m);
            return;
        }

        // simple requests: instant, no model
        if pictures.is_empty() {
            if let Some(cmds) = cp::parse_simple(&text) {
                let mut m = Msg::new(Role::Ai, "");
                m.streaming = true;
                self.copilot.msgs.push(m);
                self.copilot.before = Some(self.doc.clone());
                self.copilot.pushed = false;
                self.copilot_apply_all(&cmds);
                if let Some(m) = self.streaming_msg() {
                    m.streaming = false;
                    m.text = if m.log.iter().all(|(k, _)| *k == LogKind::Ok) { "Done.".into() } else { "I couldn't do all of that.".into() };
                    m.meta = "instant · no model needed".into();
                }
                self.copilot_finish();
                return;
            }
        }

        let Some(model) = self.copilot.builder_model() else {
            let msg = match &self.copilot.local_err {
                Some(e) => format!("No AI model available. {e}\n\nInstall Ollama (ollama.com) and run `ollama pull {}`, or add an OpenRouter key in ⚙ settings to use a cloud model.", llm::RECOMMENDED_MODEL),
                None => format!("No AI model installed. Run `ollama pull {}` in a terminal, or add an OpenRouter key in ⚙ settings to use a cloud model.", llm::RECOMMENDED_MODEL),
            };
            let mut m = Msg::new(Role::Note, msg);
            m.error = true;
            self.copilot.msgs.push(m);
            return;
        };
        if orr::is_remote(&model) && !orr::has_key() {
            let mut m = Msg::new(Role::Note, "That's a cloud model: add your OpenRouter API key in ⚙ settings first.");
            m.error = true;
            self.copilot.msgs.push(m);
            return;
        }
        if self.over_budget(&model) {
            let mut m = Msg::new(
                Role::Note,
                format!(
                    "This month's cloud budget ({}) is used up. Raise it in ⚙ settings, or pick a local model.",
                    crate::routing::dollars(self.copilot.settings.budget_usd)
                ),
            );
            m.error = true;
            self.copilot.msgs.push(m);
            return;
        }
        let vision_model = if pictures.is_empty() { None } else { self.copilot.vision_model(&model) };
        let scene = cp::describe_scene(&self.doc, &self.sel);
        let mut m = Msg::new(Role::Ai, "");
        m.streaming = true;
        m.status = "Starting…".into();
        // system prompt (~9k chars) + scene + history + request
        let chars = 9000 + scene.len() + text.len() + self.copilot.history.iter().map(|h| h.content.len()).sum::<usize>();
        if let Some(est) = self.estimate(&model, chars) {
            m.meta = format!("≈ {} est.", crate::routing::dollars(est));
        }
        self.copilot.msgs.push(m);
        self.copilot.busy = true;
        self.copilot.before = Some(self.doc.clone());
        self.copilot.pushed = false;
        self.copilot.turn_model = model.clone();
        self.copilot.turn_prompt = text.clone();
        let fallback = if orr::is_remote(&model) { None } else { llm::pick_smaller(&self.copilot.local, &model) };
        let no_pictures = pictures.is_empty();
        self.copilot.client.send(Request::Chat(llm::ChatReq {
            model,
            vision_model,
            history: self.copilot.history.clone(),
            scene,
            prompt: text,
            images: pictures.into_iter().map(|a| a.b64).collect(),
            fallback,
            quick_model: (self.copilot.settings.route_quick && no_pictures)
                .then(|| Some(self.copilot.settings.quick_model.clone()).filter(|q| !q.is_empty()).or_else(|| llm::pick_quick(&self.copilot.local)))
                .flatten(),
            router_model: Some(self.copilot.settings.router_model.clone()).filter(|r| !r.is_empty()),
        }));
    }

    pub(super) fn copilot_attach(&mut self, ctx: &egui::Context, name: String, bytes: &[u8]) {
        if self.copilot.attachments.len() >= MAX_PICTURES {
            self.status = format!("At most {MAX_PICTURES} pictures per request.");
            return;
        }
        match llm::prepare_image(bytes) {
            Ok((b64, rgba)) => {
                let thumb = image::imageops::thumbnail(&rgba, 96, (96.0 * rgba.height() as f32 / rgba.width().max(1) as f32).max(1.0) as u32);
                let img = egui::ColorImage::from_rgba_unmultiplied([thumb.width() as usize, thumb.height() as usize], thumb.as_raw());
                let tex = ctx.load_texture(format!("attach-{name}"), img, egui::TextureOptions::LINEAR);
                self.copilot.attachments.push(Attachment { name, b64, tex });
                self.copilot.focus();
            }
            Err(e) => self.status = e,
        }
    }

    /// Files dropped on the window: pictures go to the Copilot, STL imports, .trd opens.
    pub(super) fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let files = ctx.input(|i| i.raw.dropped_files.clone());
        for f in files {
            let name = f.path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string()).unwrap_or(f.name.clone());
            let ext = name.rsplit('.').next().unwrap_or("").to_lowercase();
            let bytes = match (&f.bytes, &f.path) {
                (Some(b), _) => b.to_vec(),
                (None, Some(p)) => match std::fs::read(p) {
                    Ok(b) => b,
                    Err(e) => {
                        self.status = format!("Can't read {name}: {e}");
                        continue;
                    }
                },
                _ => continue,
            };
            match ext.as_str() {
                "png" | "jpg" | "jpeg" if self.mv.open => self.mv_add_picture(ctx, name, &bytes),
                "png" | "jpg" | "jpeg" => self.copilot_attach(ctx, name, &bytes),
                "svg" => self.import_svg(f.path.clone().or_else(|| Some(PathBuf::from(&name))), Some(bytes)),
                "stl" => match io::parse_stl(&bytes) {
                    Ok(tris) => {
                        self.checkpoint();
                        let stem = name.trim_end_matches(".stl").trim_end_matches(".STL").to_string();
                        if let Some(id) = self.doc.add_imported(&stem, &tris) {
                            self.sel = vec![id];
                        }
                        self.status = format!("Imported {name}");
                    }
                    Err(e) => self.status = format!("Import failed: {e}"),
                },
                "trd" => {
                    if let Some(p) = &f.path {
                        match io::load_with_versions(p) {
                            Ok((d, v)) => {
                                self.checkpoint();
                                self.doc = d;
                                self.versions = v;
                                self.sel.clear();
                                self.path = Some(p.clone());
                                self.dirty = false;
                                self.fit_view();
                                self.status = format!("Opened {name}");
                            }
                            Err(e) => self.status = format!("Open failed: {e}"),
                        }
                    }
                }
                _ => self.status = format!("Don't know what to do with {name}"),
            }
        }
    }

    // ------------------------------------------------------------ panel

    pub(super) fn copilot_panel(&mut self, ctx: &egui::Context) {
        if self.copilot.settings.copilot_open != self.copilot.open {
            self.copilot.save_settings();
        }
        if !self.copilot.open {
            return;
        }
        egui::SidePanel::right("copilot")
            .resizable(true)
            .default_width(350.0)
            .width_range(280.0..=640.0)
            .show(ctx, |ui| {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.heading("AI Copilot");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("✖").on_hover_text("Close (Ctrl+L reopens)").clicked() {
                            self.copilot.open = false;
                        }
                        ui.toggle_value(&mut self.copilot.show_settings, "⚙").on_hover_text("Models & settings");
                        if ui.small_button("🗑").on_hover_text("Clear the conversation").clicked() && !self.copilot.busy {
                            self.copilot.msgs.clear();
                            self.copilot.history.clear();
                        }
                    });
                });
                self.model_row(ui);
                if self.copilot.show_settings {
                    egui::Frame::group(ui.style()).show(ui, |ui| self.copilot_settings(ui));
                }
                ui.separator();
                egui::TopBottomPanel::bottom("copilot_input").show_separator_line(false).show_inside(ui, |ui| self.copilot_input(ui));
                egui::CentralPanel::default().frame(egui::Frame::NONE).show_inside(ui, |ui| self.copilot_chat(ui));
            });
    }

    fn model_label(&self, m: &str) -> String {
        if m.is_empty() {
            match self.copilot.mem_fallback.clone().or_else(|| llm::pick_builder(&self.copilot.local)) {
                Some(b) => format!("Auto ({b})"),
                None => "Auto (none installed)".into(),
            }
        } else {
            llm::display_model(m)
        }
    }

    fn model_row(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Model");
            let current = self.copilot.settings.model.clone();
            let mut chosen = None;
            egui::ComboBox::from_id_salt("copilot_model")
                .selected_text(self.model_label(&current))
                .width(ui.available_width() - 8.0)
                .show_ui(ui, |ui| {
                    if ui.selectable_label(current.is_empty(), self.model_label("")).clicked() {
                        chosen = Some(String::new());
                    }
                    for m in self.copilot.local.iter().filter(|m| m.builder) {
                        let label = if m.params.is_empty() { m.name.clone() } else { format!("{}  ({})", m.name, m.params) };
                        if ui.selectable_label(current == m.name, label).clicked() {
                            chosen = Some(m.name.clone());
                        }
                    }
                    for r in &self.copilot.settings.remote_models {
                        if ui.selectable_label(current == *r, llm::display_model(r)).clicked() {
                            chosen = Some(r.clone());
                        }
                    }
                    if self.copilot.settings.remote_models.is_empty() {
                        ui.weak("Cloud models: ⚙ → OpenRouter");
                    }
                });
            if let Some(c) = chosen {
                self.copilot.settings.model = c;
                self.copilot.save_settings();
            }
        });
    }

    fn copilot_settings(&mut self, ui: &mut egui::Ui) {
        ui.strong("Local models (Ollama)");
        ui.horizontal(|ui| {
            ui.label("Host");
            let r = ui.add(egui::TextEdit::singleline(&mut self.copilot.settings.ollama_host).desired_width(170.0));
            if ui.button("Refresh").clicked() || r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                self.copilot.client.set_host(&self.copilot.settings.ollama_host);
                self.copilot.client.send(Request::ListLocal);
                self.copilot.save_settings();
            }
        });
        match (&self.copilot.local_err, self.copilot.local_loaded) {
            (Some(e), _) => {
                ui.colored_label(Color32::from_rgb(190, 50, 40), e);
            }
            (None, false) => {
                ui.weak("Checking Ollama…");
            }
            (None, true) => {
                let n = self.copilot.local.iter().filter(|m| m.builder).count();
                ui.weak(format!("{n} usable model(s) installed"));
                if n == 0 {
                    ui.label(format!("Install one: ollama pull {}", llm::RECOMMENDED_MODEL));
                }
            }
        }
        ui.horizontal(|ui| {
            ui.label("Vision");
            let cur = self.copilot.settings.vision_model.clone();
            let auto = match llm::pick_vision(&self.copilot.local) {
                Some(v) => format!("Auto ({v})"),
                None => "Auto (none installed)".into(),
            };
            let mut chosen = None;
            egui::ComboBox::from_id_salt("copilot_vision")
                .selected_text(if cur.is_empty() { auto.clone() } else { llm::display_model(&cur) })
                .width(ui.available_width() - 8.0)
                .show_ui(ui, |ui| {
                    if ui.selectable_label(cur.is_empty(), auto).clicked() {
                        chosen = Some(String::new());
                    }
                    for m in self.copilot.local.iter().filter(|m| m.vision) {
                        if ui.selectable_label(cur == m.name, &m.name).clicked() {
                            chosen = Some(m.name.clone());
                        }
                    }
                    for r in &self.copilot.settings.remote_models {
                        let id = orr::model_id(r);
                        if self.copilot.remote.iter().any(|m| m.id == id && m.vision) && ui.selectable_label(cur == *r, llm::display_model(r)).clicked() {
                            chosen = Some(r.clone());
                        }
                    }
                });
            if let Some(c) = chosen {
                self.copilot.settings.vision_model = c;
                self.copilot.save_settings();
            }
        });
        if llm::pick_vision(&self.copilot.local).is_none() && self.copilot.local_loaded {
            ui.weak(format!("For pictures: ollama pull {}", llm::RECOMMENDED_VISION));
        }

        ui.add_space(6.0);
        ui.strong("Cloud models (OpenRouter)");
        ui.horizontal(|ui| {
            ui.label("API key");
            ui.add(egui::TextEdit::singleline(&mut self.copilot.settings.openrouter_key).password(true).desired_width(150.0).hint_text("sk-or-…"));
            if ui.button("Save & test").clicked() {
                orr::set_key(&self.copilot.settings.openrouter_key);
                self.copilot.save_settings();
                self.copilot.key_status = None;
                self.copilot.client.send(Request::CheckKey);
            }
        });
        ui.horizontal(|ui| {
            ui.hyperlink_to("Get a key", orr::KEYS_URL);
            match &self.copilot.key_status {
                Some(Ok(s)) => {
                    ui.colored_label(Color32::from_rgb(40, 140, 60), s);
                }
                Some(Err(e)) => {
                    ui.colored_label(Color32::from_rgb(190, 50, 40), e);
                }
                None if self.copilot.settings.openrouter_key.is_empty() && orr::has_key() => {
                    ui.weak("using OPENROUTER_API_KEY");
                }
                None => {}
            }
        });
        ui.weak("The key is saved in your settings file on this computer.");
        ui.add_space(6.0);
        if ui
            .checkbox(&mut self.copilot.settings.review, "Check & fix AI builds")
            .on_hover_text("After grouping, check for holes that cut nothing, buried holes and floating parts, and ask the model once to fix them")
            .changed()
        {
            self.copilot.save_settings();
        }
        self.routing_settings(ui);
        self.mcp_settings(ui);
        self.voice_settings(ui);
        if ui.toggle_value(&mut self.copilot.browse, "Browse cloud models…").clicked() && self.copilot.browse && self.copilot.remote.is_empty() && !self.copilot.remote_loading {
            self.copilot.remote_loading = true;
            self.copilot.client.send(Request::ListRemote);
        }
        if self.copilot.browse {
            self.model_browser(ui);
        }
    }

    fn model_browser(&mut self, ui: &mut egui::Ui) {
        if self.copilot.remote_loading {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Loading the OpenRouter catalogue…");
            });
            return;
        }
        if let Some(e) = &self.copilot.remote_err {
            ui.colored_label(Color32::from_rgb(190, 50, 40), e);
            return;
        }
        ui.add(egui::TextEdit::singleline(&mut self.copilot.query).hint_text("Search, e.g. claude, gemini, qwen").desired_width(f32::INFINITY));
        let q = self.copilot.query.to_lowercase();
        let mut list: Vec<&orr::ModelInfo> = self
            .copilot
            .remote
            .iter()
            .filter(|m| q.is_empty() || m.id.to_lowercase().contains(&q) || m.name.to_lowercase().contains(&q))
            .collect();
        if q.is_empty() {
            list.sort_by_key(|m| orr::SUGGESTED.iter().position(|s| *s == m.id).unwrap_or(usize::MAX));
        }
        let mut pick: Option<(String, bool)> = None;
        egui::ScrollArea::vertical().max_height(240.0).id_salt("orr_list").show(ui, |ui| {
            for m in list.iter().take(150) {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(egui::RichText::new(&m.id).strong().size(12.0));
                        let price = if m.price_in == 0.0 && m.price_out == 0.0 {
                            "free".to_string()
                        } else {
                            format!("${:.2} / ${:.2} per M tokens", m.price_in, m.price_out)
                        };
                        ui.label(egui::RichText::new(format!("{price} · {}k ctx{}", m.context / 1000, if m.vision { " · 👁 vision" } else { "" })).size(11.0).weak());
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if m.vision && ui.small_button("Vision").on_hover_text("Use to read pictures").clicked() {
                            pick = Some((m.id.clone(), true));
                        }
                        if ui.small_button("Builder").on_hover_text("Use to build").clicked() {
                            pick = Some((m.id.clone(), false));
                        }
                    });
                });
                ui.separator();
            }
            if list.is_empty() {
                ui.weak("No matching models.");
            }
        });
        if let Some((id, vision)) = pick {
            let full = format!("{}{id}", orr::PREFIX);
            if !self.copilot.settings.remote_models.contains(&full) {
                self.copilot.settings.remote_models.push(full.clone());
            }
            if vision {
                self.copilot.settings.vision_model = full;
            } else {
                self.copilot.settings.model = full;
            }
            self.copilot.save_settings();
        }
    }

    fn copilot_chat(&mut self, ui: &mut egui::Ui) {
        let mut send: Option<String> = None;
        egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink([false, false]).show(ui, |ui| {
            ui.set_width(ui.available_width());
            if self.copilot.msgs.is_empty() {
                ui.add_space(6.0);
                ui.label("Describe what you want to build and the Copilot creates it from shapes and holes. It sees your current design, so you can also ask it to change things (\"make the hole bigger\", \"add 4 feet\").");
                ui.add_space(4.0);
                ui.weak("Attach pictures (📎, or drop them here) to build from photos or sketches; several views of the same object work best.");
                ui.add_space(8.0);
                ui.weak("Try:");
                for s in SUGGESTIONS {
                    if ui.add(egui::Button::new(egui::RichText::new(*s).size(12.0)).wrap()).clicked() {
                        send = Some(s.to_string());
                    }
                }
            }
            for m in &self.copilot.msgs {
                let (fill, stroke) = match (m.role, m.error) {
                    (_, true) => (Color32::from_rgb(253, 236, 234), Color32::from_rgb(230, 170, 160)),
                    (Role::User, _) => (Color32::from_rgb(222, 236, 255), Color32::from_rgb(180, 205, 240)),
                    (Role::Ai, _) => (Color32::from_rgb(245, 245, 247), Color32::from_rgb(215, 215, 222)),
                    (Role::Note, _) => (Color32::from_rgb(255, 248, 225), Color32::from_rgb(235, 215, 160)),
                };
                egui::Frame::new()
                    .fill(fill)
                    .stroke(Stroke::new(1.0_f32, stroke))
                    .corner_radius(8.0)
                    .inner_margin(8.0)
                    .outer_margin(egui::Margin { left: if m.role == Role::User { 24 } else { 0 }, right: if m.role == Role::User { 0 } else { 12 }, top: 3, bottom: 3 })
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        if m.role == Role::User && m.pictures > 0 {
                            ui.weak(format!("📎 {} picture(s)", m.pictures));
                        }
                        if !m.text.is_empty() {
                            ui.add(egui::Label::new(&m.text).selectable(true).wrap());
                        }
                        if m.streaming {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.weak(if m.status.is_empty() { "Working…" } else { m.status.as_str() });
                            });
                        }
                        if let Some(d) = &m.described {
                            egui::CollapsingHeader::new(egui::RichText::new("What the vision model saw").size(11.0))
                                .id_salt(d.as_ptr())
                                .show(ui, |ui| {
                                    ui.add(egui::Label::new(egui::RichText::new(d).size(11.0)).selectable(true).wrap());
                                });
                        }
                        for (kind, line) in &m.log {
                            let (icon, col) = match kind {
                                LogKind::Ok => ("✔", Color32::from_rgb(40, 130, 60)),
                                LogKind::Err => ("✖", Color32::from_rgb(190, 50, 40)),
                                LogKind::Warn => ("⚠", Color32::from_rgb(190, 120, 0)),
                            };
                            ui.label(egui::RichText::new(format!("{icon} {line}")).size(11.0).color(col));
                        }
                        if !m.meta.is_empty() {
                            ui.label(egui::RichText::new(&m.meta).size(10.0).weak());
                        }
                    });
            }
        });
        if let Some(s) = send {
            self.copilot_send(s);
        }
    }

    fn copilot_input(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        if !self.copilot.attachments.is_empty() {
            let mut remove = None;
            ui.horizontal_wrapped(|ui| {
                for (i, a) in self.copilot.attachments.iter().enumerate() {
                    ui.vertical(|ui| {
                        ui.add(egui::Image::new(&a.tex).max_size(vec2(56.0, 56.0)).corner_radius(4.0)).on_hover_text(&a.name);
                        if ui.small_button("✖").on_hover_text("Remove").clicked() {
                            remove = Some(i);
                        }
                    });
                }
            });
            if let Some(i) = remove {
                self.copilot.attachments.remove(i);
            }
            if self.copilot.attachments.len() > 1 {
                ui.weak(format!("{} views of the same object", self.copilot.attachments.len()));
            }
        }
        let id = egui::Id::new("copilot_prompt");
        let focused = ui.ctx().memory(|m| m.has_focus(id));
        let enter = focused && ui.input_mut(|i| !i.modifiers.shift && i.consume_key(Modifiers::NONE, Key::Enter));
        let resp = ui.add(
            egui::TextEdit::multiline(&mut self.copilot.input)
                .id(id)
                .desired_rows(3)
                .desired_width(f32::INFINITY)
                .hint_text("Describe what to build or change…  (Enter sends, Shift+Enter = new line)"),
        );
        if self.copilot.focus {
            resp.request_focus();
            self.copilot.focus = false;
        }
        let mut send = enter;
        ui.horizontal(|ui| {
            if ui.button("📎").on_hover_text("Attach pictures (1-9 views): PNG or JPEG").clicked() {
                if let Some(files) = rfd::FileDialog::new().add_filter("Pictures", &["png", "jpg", "jpeg"]).pick_files() {
                    let ctx = ui.ctx().clone();
                    for p in files {
                        match std::fs::read(&p) {
                            Ok(b) => {
                                let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                                self.copilot_attach(&ctx, name, &b);
                            }
                            Err(e) => self.status = format!("Can't read {}: {e}", p.display()),
                        }
                    }
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.copilot.busy {
                    if ui.button("■ Stop").clicked() {
                        self.copilot.client.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                } else if ui
                    .add_enabled(!self.copilot.input.trim().is_empty() || !self.copilot.attachments.is_empty(), egui::Button::new("Send"))
                    .clicked()
                {
                    send = true;
                }
                self.voice_buttons(ui);
                if self.copilot.busy {
                    ui.weak("Changes appear as they arrive");
                }
            });
            self.voice_status(ui);
        });
        ui.add_space(2.0);
        if send && !self.copilot.busy {
            let text = std::mem::take(&mut self.copilot.input);
            self.copilot_send(text);
        }
    }
}
