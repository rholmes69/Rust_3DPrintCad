//! Background worker that talks to language models: local Ollama, or cloud models
//! through OpenRouter. Replies are streamed and parsed incrementally so the app can
//! apply each command the moment it has been generated.

use crate::copilot::{self, Command, StreamParser};
use crate::openrouter as orr;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

/// Builder models, best first (good JSON / spatial reasoning at workstation sizes).
pub const PREFERRED_MODELS: &[&str] = &[
    "qwen3:8b", "qwen3:14b", "qwen3", "qwen2.5:7b", "qwen2.5", "qwen3:4b", "llama3.1:8b", "llama3.1",
    "mistral-nemo", "gemma3", "llama3.2", "phi4", "mistral",
];
pub const RECOMMENDED_MODEL: &str = "qwen3:8b";
/// Vision models, best first.
pub const VISION_MODELS: &[&str] = &["qwen2.5vl", "qwen3-vl", "gemma3", "llama3.2-vision", "minicpm-v", "llava-llama3", "llava", "moondream"];
pub const RECOMMENDED_VISION: &str = "qwen2.5vl:7b";
/// Give up only if the server sends nothing at all for this long.
const STALL_SECS: u64 = 300;

#[derive(Clone, Debug, PartialEq)]
pub struct ChatMsg {
    pub role: String,
    pub content: String,
}

#[derive(Clone, Debug)]
pub struct LocalModel {
    pub name: String,
    pub vision: bool,
    /// Can't build (e.g. decision-only or embedding models).
    pub builder: bool,
    pub params: String,
}

pub struct ChatReq {
    pub model: String,
    pub vision_model: Option<String>,
    pub history: Vec<ChatMsg>,
    pub scene: String,
    pub prompt: String,
    /// Base64 PNG pictures to read first with the vision model.
    pub images: Vec<String>,
    /// Smaller local model to retry with if `model` doesn't fit in memory.
    pub fallback: Option<String>,
    /// Fast model for quick edits (routing on), and an optional model that decides.
    pub quick_model: Option<String>,
    pub router_model: Option<String>,
}

pub enum Request {
    ListLocal,
    ListRemote,
    CheckKey,
    Chat(ChatReq),
    Plan(PlanReq),
    /// Run the benchmark prompts on these models.
    Bench(Vec<String>),
}

/// Pictures -> parts list: read tagged views with a vision model, then plan components.
pub struct PlanReq {
    pub vision_model: String,
    pub planner_model: String,
    /// (view tag such as "front", base64 PNG)
    pub views: Vec<(String, String)>,
    /// Overall width of the object in mm, if known.
    pub width_mm: Option<f32>,
    /// Free-text hints ("the hole is 8 mm", "it's a wall bracket").
    pub note: String,
}

/// One part of a planned object (sizes in mm, position = centre of its bottom face).
#[derive(Clone, Debug, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct Component {
    pub name: String,
    pub shape: String,
    pub size: [f32; 3],
    pub position: [f32; 3],
    #[serde(default)]
    pub rotation: [f32; 3],
    #[serde(default)]
    pub hole: bool,
    #[serde(default)]
    pub color: String,
    /// Parts with the same group are combined into one named group.
    #[serde(default)]
    pub group: String,
}

#[derive(Debug)]
pub struct Plan {
    pub description: String,
    pub components: Vec<Component>,
    pub secs: f32,
}

#[derive(Debug)]
pub enum Event {
    LocalModels(Result<Vec<LocalModel>, String>),
    RemoteModels(Result<Vec<orr::ModelInfo>, String>),
    KeyStatus(Result<String, String>),
    /// Progress note shown in the chat ("Reading the picture with ...").
    Status(String),
    Described { model: String, text: String, secs: f32 },
    /// Reply text so far plus commands completed since the last delta.
    Delta { reply: String, commands: Vec<Command> },
    /// End of the answer; `commands` are any not already sent in a delta.
    /// `model` is the one that actually answered (may be the fallback).
    Done { model: String, reply: String, commands: Vec<Command>, secs: f32 },
    Error(String),
    /// Progress of a pictures -> parts plan.
    PlanStatus(String),
    Planned(Result<Plan, String>),
    /// The request was routed to this (quick) model.
    Routed(String),
    /// OpenRouter tokens and cost of the request that just finished.
    Usage(orr::Usage),
    BenchStatus(String),
    BenchRow(crate::routing::BenchRow),
    BenchDone,
}

pub struct Client {
    tx: Sender<Request>,
    pub rx: Receiver<Event>,
    pub cancel: Arc<AtomicBool>,
    pub host: Arc<RwLock<String>>,
}

impl Client {
    pub fn new(host: String, repaint: impl Fn() + Send + 'static) -> Self {
        let (tx, req_rx) = channel::<Request>();
        let (ev_tx, rx) = channel::<Event>();
        let cancel = Arc::new(AtomicBool::new(false));
        let host = Arc::new(RwLock::new(host));
        let (cancel2, host2) = (cancel.clone(), host.clone());
        std::thread::Builder::new()
            .name("copilot-llm".into())
            .spawn(move || {
                let agent: ureq::Agent = ureq::Agent::config_builder()
                    .timeout_connect(Some(Duration::from_secs(4)))
                    .timeout_per_read(Some(Duration::from_secs(STALL_SECS)))
                    .http_status_as_error(false)
                    .build()
                    .into();
                for req in req_rx {
                    let host = host2.read().map(|h| h.trim_end_matches('/').to_string()).unwrap_or_default();
                    let ev = match req {
                        Request::ListLocal => Event::LocalModels(list_local(&agent, &host)),
                        Request::ListRemote => Event::RemoteModels(orr::list_models(&agent)),
                        Request::CheckKey => Event::KeyStatus(orr::check_key(&agent)),
                        Request::Chat(r) => {
                            cancel2.store(false, Ordering::Relaxed);
                            run_chat(&agent, &host, r, &ev_tx, &repaint, &cancel2)
                        }
                        Request::Plan(r) => Event::Planned(run_plan(&agent, &host, r, &ev_tx, &repaint)),
                        Request::Bench(models) => {
                            cancel2.store(false, Ordering::Relaxed);
                            run_bench(&agent, &host, &models, &ev_tx, &repaint, &cancel2);
                            Event::BenchDone
                        }
                    };
                    let usage = orr::take_usage();
                    if !usage.is_empty() {
                        let _ = ev_tx.send(Event::Usage(usage));
                    }
                    let _ = ev_tx.send(ev);
                    repaint();
                }
            })
            .expect("spawn copilot thread");
        Self { tx, rx, cancel, host }
    }

    pub fn send(&self, r: Request) {
        let _ = self.tx.send(r);
    }

    pub fn set_host(&self, h: &str) {
        if let Ok(mut g) = self.host.write() {
            *g = h.trim().to_string();
        }
    }
}

fn is_memory_error(e: &str) -> bool {
    let l = e.to_lowercase();
    l.contains("failed to allocate")
        || l.contains("unable to allocate")
        || l.contains("out of memory")
        || l.contains("process has terminated")
        || l.contains("forcibly closed")
        || l.contains("connection reset")
}

fn friendly_error(e: &str, model: &str) -> String {
    let l = e.to_lowercase();
    if is_memory_error(e) {
        format!("Ollama couldn't run {model}; the computer probably doesn't have enough free memory for it. Close some programs or pick a smaller model such as qwen3:4b in Copilot settings. ({e})")
    } else if l.contains("timeout") || l.contains("timed out") {
        format!("Ollama stopped responding while running {model}. The model may not fit in GPU memory; try a smaller one such as qwen3:4b. ({e})")
    } else if l.contains("connect") || l.contains("refused") {
        format!("Can't reach Ollama. Start the Ollama app or run `ollama serve`. ({e})")
    } else if l.contains("not found") {
        format!("Ollama doesn't have {model}. Install it with `ollama pull {model}`. ({e})")
    } else {
        e.to_string()
    }
}

fn list_local(agent: &ureq::Agent, host: &str) -> Result<Vec<LocalModel>, String> {
    let mut resp = agent
        .get(&format!("{host}/api/tags"))
        .call()
        .map_err(|e| format!("Ollama not reachable at {host} ({e}). Is Ollama running?"))?;
    let v: Value = resp.body_mut().read_json().map_err(|e| e.to_string())?;
    Ok(v["models"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|m| {
                    let name = m["name"].as_str()?.to_string();
                    let caps: Vec<&str> = m["capabilities"].as_array().map(|c| c.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default();
                    let vision = caps.contains(&"vision") || VISION_MODELS.iter().any(|v| name.starts_with(v) && *v != "gemma3");
                    let builder = if caps.is_empty() {
                        !name.contains("embed")
                    } else {
                        caps.contains(&"completion")
                    };
                    Some(LocalModel { name, vision, builder, params: m["details"]["parameter_size"].as_str().unwrap_or("").to_string() })
                })
                .collect()
        })
        .unwrap_or_default())
}

/// Best installed builder model.
pub fn pick_builder(models: &[LocalModel]) -> Option<String> {
    let usable: Vec<&LocalModel> = models.iter().filter(|m| m.builder).collect();
    for pref in PREFERRED_MODELS {
        if let Some(m) = usable.iter().find(|m| m.name == *pref || m.name.starts_with(&format!("{pref}:")) || (pref.contains(':') && m.name.starts_with(pref))) {
            return Some(m.name.clone());
        }
    }
    usable.iter().find(|m| !m.vision).or(usable.first()).map(|m| m.name.clone())
}

/// Billions of parameters from Ollama's "8.2B" style label.
fn param_billions(m: &LocalModel) -> Option<f32> {
    let p = m.params.trim().to_uppercase();
    if let Some(b) = p.strip_suffix('B') {
        b.parse().ok()
    } else {
        p.strip_suffix('M').and_then(|x| x.parse::<f32>().ok()).map(|x| x / 1000.0)
    }
}

/// The best installed builder that is clearly smaller than `model` (low-memory retry).
pub fn pick_smaller(models: &[LocalModel], model: &str) -> Option<String> {
    let cur = models.iter().find(|m| m.name == model).and_then(param_billions)?;
    let smaller: Vec<LocalModel> = models
        .iter()
        .filter(|m| param_billions(m).is_some_and(|b| b < cur * 0.8))
        .cloned()
        .collect();
    pick_builder(&smaller)
}

/// Best installed vision model.
pub fn pick_vision(models: &[LocalModel]) -> Option<String> {
    for pref in VISION_MODELS {
        if let Some(m) = models.iter().find(|m| m.vision && (m.name == *pref || m.name.starts_with(&format!("{pref}:")))) {
            return Some(m.name.clone());
        }
    }
    models.iter().find(|m| m.vision).map(|m| m.name.clone())
}

const DESCRIBE_PROMPT: &str = "You are helping rebuild what is shown as a 3D-printable model made of simple solid \
shapes (box, cylinder, sphere, cone, pyramid, roof/triangular prism, wedge, half sphere, torus, tube, polygon prism, \
star) combined with holes (cut-outs). List the parts (at most 20). For each give: a name, the shape that approximates \
it, its approximate size in millimetres (width x depth x height; pick a sensible real-world scale), its position \
relative to the object's base centre (x = right, y = away from the viewer, z = up), its colour, and whether it is a \
hole or cut-out. Be concrete and brief; no introduction.";

fn strip_think(s: &str) -> String {
    match s.find("</think>") {
        Some(i) => s[i + 8..].trim().to_string(),
        None => s.trim().to_string(),
    }
}

fn describe(agent: &ureq::Agent, host: &str, model: &str, images: &[String], request: &str) -> Result<String, String> {
    let mut prompt = DESCRIBE_PROMPT.to_string();
    if images.len() > 1 {
        prompt += &format!(" There are {} pictures: they show the SAME object from different views (e.g. front, side, top); combine them into one consistent description.", images.len());
    }
    if !request.trim().is_empty() {
        prompt += &format!("\nThe user wants: {request}");
    }
    let text = if orr::is_remote(model) {
        orr::complete(agent, model, &[orr::image_message(&prompt, images)], &orr::Opts { temperature: 0.2, json: false })?
    } else {
        let body = json!({
            "model": model,
            "messages": [{"role": "user", "content": prompt, "images": images}],
            "stream": false,
            "keep_alive": "30m",
            "options": {"temperature": 0.2, "num_ctx": 8192}
        });
        let mut resp = agent.post(&format!("{host}/api/chat")).send_json(&body).map_err(|e| friendly_error(&e.to_string(), model))?;
        let v: Value = resp.body_mut().read_json().map_err(|e| format!("bad response from {model}: {e}"))?;
        if let Some(e) = v["error"].as_str() {
            return Err(friendly_error(e, model));
        }
        v["message"]["content"].as_str().unwrap_or("").to_string()
    };
    let text = strip_think(&text);
    if text.is_empty() {
        return Err(format!("{model} returned an empty description"));
    }
    Ok(text)
}

/// Asks a vision model one question about one picture (base64 PNG). Returns the answer and, for
/// a cloud model, what it cost (USD).
pub fn ask_about_image(agent: &ureq::Agent, host: &str, model: &str, b64: &str, prompt: &str) -> Result<(String, Option<f64>), String> {
    let images = [b64.to_string()];
    let (text, cost) = if orr::is_remote(model) {
        orr::take_usage();
        let t = orr::complete(agent, model, &[orr::image_message(prompt, &images)], &orr::Opts { temperature: 0.1, json: false })?;
        (t, Some(orr::take_usage().cost))
    } else {
        let body = json!({
            "model": model,
            "messages": [{"role": "user", "content": prompt, "images": images}],
            "stream": false,
            "keep_alive": "10m",
            "options": {"temperature": 0.1, "num_ctx": 4096}
        });
        let mut resp = agent.post(&format!("{host}/api/chat")).send_json(&body).map_err(|e| friendly_error(&e.to_string(), model))?;
        let v: Value = resp.body_mut().read_json().map_err(|e| format!("bad response from {model}: {e}"))?;
        if let Some(e) = v["error"].as_str() {
            return Err(friendly_error(e, model));
        }
        (v["message"]["content"].as_str().unwrap_or("").to_string(), None)
    };
    let text = strip_think(&text);
    if text.is_empty() {
        return Err(format!("{model} returned an empty answer"));
    }
    Ok((text, cost))
}

const PLAN_PROMPT: &str = r##"You turn a description of a real object into a parts list for a 3D-printing CAD app.
Output ONE JSON object: {"components":[{"name","shape","size":[x,y,z],"position":[x,y,z],"rotation":[0,0,0],"hole":false,"color":"#rrggbb","group":"..."}]}
Units are millimetres. Z is up, the object stands on z = 0, X is right, -Y is the front. "size" is the bounding box
[width x, depth y, height z]; "position" is the centre of the part's BOTTOM face. Parts that touch must overlap a little.
shape is one of: box, cylinder, sphere, cone, pyramid, roof, wedge, half_sphere, torus, tube, polygon, star.
Cut-outs (holes, slots, pockets) are parts with "hole": true that overlap the solid they cut and extend ~1 mm past
its faces. Give every part a clear unique name. Parts that form one rigid piece (including their holes) share the
same "group" name; separate moving pieces get different groups. At most 30 components."##;

fn plan_schema() -> Value {
    let v3 = json!({"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3});
    json!({
        "type": "object",
        "properties": {"components": {"type": "array", "items": {
            "type": "object",
            "properties": {
                "name": {"type": "string"}, "shape": {"type": "string"},
                "size": v3, "position": v3, "rotation": v3,
                "hole": {"type": "boolean"}, "color": {"type": "string"}, "group": {"type": "string"}
            },
            "required": ["name", "shape", "size", "position"]
        }}},
        "required": ["components"]
    })
}

fn num3(v: &Value, default: f32) -> Option<[f32; 3]> {
    let a = v.as_array()?;
    let n = |i: usize| a.get(i).and_then(|x| x.as_f64().or_else(|| x.as_str().and_then(|s| s.trim().parse().ok()))).map(|x| x as f32);
    Some([n(0)?, n(1)?, n(2).unwrap_or(default)])
}

/// Lenient parse of the planner's answer.
pub fn parse_components(text: &str) -> Result<Vec<Component>, String> {
    let t = strip_think(text);
    let (a, b) = (t.find('{').ok_or("the planner didn't return JSON")?, t.rfind('}').ok_or("the planner didn't return JSON")?);
    let v: Value = serde_json::from_str(&t[a..=b]).map_err(|e| format!("the planner returned broken JSON: {e}"))?;
    let list = v["components"].as_array().or_else(|| v["parts"].as_array()).ok_or("the planner returned no components")?;
    let mut out = Vec::new();
    for c in list {
        let name = c["name"].as_str().unwrap_or("").trim().to_string();
        let Some(size) = num3(&c["size"], f32::NAN) else { continue };
        let size = [size[0], size[1], if size[2].is_nan() { size[0].min(size[1]) } else { size[2] }];
        if size.iter().any(|s| !s.is_finite() || *s <= 0.0) {
            continue;
        }
        out.push(Component {
            name: if name.is_empty() { format!("Part {}", out.len() + 1) } else { name },
            shape: c["shape"].as_str().unwrap_or("box").trim().to_lowercase(),
            size,
            position: num3(&c["position"], 0.0).or_else(|| num3(&c["pos"], 0.0)).unwrap_or([0.0; 3]),
            rotation: num3(&c["rotation"], 0.0).unwrap_or([0.0; 3]),
            hole: c["hole"].as_bool().unwrap_or(false),
            color: c["color"].as_str().unwrap_or("").to_string(),
            group: c["group"].as_str().unwrap_or("").trim().to_string(),
        });
    }
    if out.is_empty() {
        return Err("the planner's parts list was empty".into());
    }
    Ok(out)
}

/// Models often give part CENTRES although bottom-face positions were asked for. If the
/// lowest solid sits exactly half its height above the bed, treat every z as a centre;
/// then rest the whole object on the workplane.
pub fn fix_centre_positions(parts: &mut [Component]) {
    let solids = || parts.iter().filter(|p| !p.hole);
    let Some(low) = solids().min_by(|a, b| a.position[2].total_cmp(&b.position[2])) else { return };
    let (z, h) = (low.position[2], low.size[2]);
    if z > 0.25 && (z - h / 2.0).abs() < 0.26 {
        for p in parts.iter_mut() {
            p.position[2] -= p.size[2] / 2.0;
        }
    }
    let min_z = parts.iter().filter(|p| !p.hole).map(|p| p.position[2]).fold(f32::INFINITY, f32::min);
    if min_z.is_finite() && min_z.abs() > 0.01 {
        for p in parts.iter_mut() {
            p.position[2] -= min_z;
        }
    }
}

fn run_plan(agent: &ureq::Agent, host: &str, r: PlanReq, tx: &Sender<Event>, repaint: &dyn Fn()) -> Result<Plan, String> {
    let t0 = Instant::now();
    let status = |s: String| {
        let _ = tx.send(Event::PlanStatus(s));
        repaint();
    };
    let mut ask = String::new();
    for (i, (tag, _)) in r.views.iter().enumerate() {
        ask += &format!("Picture {} is the {} view. ", i + 1, tag.to_uppercase());
    }
    if let Some(w) = r.width_mm {
        ask += &format!("The whole object is {w} mm wide (left to right in the front view); size every part to that scale. ");
    }
    if !r.note.trim().is_empty() {
        ask += &format!("Notes from the user: {}", r.note.trim());
    }
    ask += " Give each part's position as the centre of its BOTTOM face (z = height of its underside).";
    let images: Vec<String> = r.views.iter().map(|v| v.1.clone()).collect();
    status(format!("Reading {} view(s) with {}…", images.len(), display_model(&r.vision_model)));
    let description = describe(agent, host, &r.vision_model, &images, &ask)?;
    status(format!("Planning parts with {}…", display_model(&r.planner_model)));
    let user = format!("{ask}\n\nDescription of the object from its pictures:\n{description}");
    let text = if orr::is_remote(&r.planner_model) {
        orr::complete(
            agent,
            &r.planner_model,
            &[json!({"role": "system", "content": PLAN_PROMPT}), json!({"role": "user", "content": user})],
            &orr::Opts { temperature: 0.2, json: true },
        )?
    } else {
        let body = json!({
            "model": r.planner_model,
            "messages": [{"role": "system", "content": PLAN_PROMPT}, {"role": "user", "content": user}],
            "stream": false,
            "think": false,
            "format": plan_schema(),
            "keep_alive": "30m",
            "options": {"temperature": 0.2, "num_ctx": 8192}
        });
        let mut resp = agent
            .post(&format!("{host}/api/chat"))
            .send_json(&body)
            .map_err(|e| friendly_error(&e.to_string(), &r.planner_model))?;
        let v: Value = resp.body_mut().read_json().map_err(|e| format!("bad response from {}: {e}", r.planner_model))?;
        if let Some(e) = v["error"].as_str() {
            return Err(friendly_error(e, &r.planner_model));
        }
        v["message"]["content"].as_str().unwrap_or("").to_string()
    };
    let mut components = parse_components(&text)?;
    fix_centre_positions(&mut components);
    Ok(Plan { description, components, secs: t0.elapsed().as_secs_f32() })
}

/// Ask a (small) model whether a request is a quick edit.
fn route_with_model(agent: &ureq::Agent, host: &str, model: &str, request: &str) -> Option<bool> {
    let prompt = format!("{}{request}", crate::routing::ROUTER_PROMPT);
    let text = if orr::is_remote(model) {
        orr::complete(agent, model, &[json!({"role": "user", "content": prompt})], &orr::Opts { temperature: 0.0, json: false }).ok()?
    } else {
        // structured output forces a one-word answer instead of an explanation
        let body = json!({
            "model": model,
            "messages": [{"role": "user", "content": prompt}],
            "stream": false,
            "think": false,
            "format": {"type": "object", "properties": {"route": {"type": "string", "enum": ["QUICK", "BUILD"]}}, "required": ["route"]},
            "keep_alive": "30m",
            "options": {"temperature": 0.0, "num_predict": 24}
        });
        let mut resp = agent.post(&format!("{host}/api/chat")).send_json(&body).ok()?;
        let v: Value = resp.body_mut().read_json().ok()?;
        v["message"]["content"].as_str()?.to_string()
    };
    crate::routing::parse_router(&strip_think(&text))
}

/// Smallest installed builder up to ~4.5B parameters (the automatic quick-edit model).
pub fn pick_quick(models: &[LocalModel]) -> Option<String> {
    models
        .iter()
        .filter(|m| m.builder && !m.vision)
        .filter_map(|m| param_billions(m).filter(|b| *b <= 4.5).map(|b| (b, m)))
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, m)| m.name.clone())
}

/// Run every benchmark prompt on every model, reporting one row at a time.
fn run_bench(agent: &ureq::Agent, host: &str, models: &[String], tx: &Sender<Event>, repaint: &dyn Fn(), cancel: &AtomicBool) {
    let scene = copilot::describe_scene(&crate::scene::Document::default(), &[]);
    for model in models {
        for (i, p) in crate::routing::BENCH.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                let _ = tx.send(Event::BenchStatus("Stopped".into()));
                return;
            }
            let _ = tx.send(Event::BenchStatus(format!("{} - prompt {} of {}…", display_model(model), i + 1, crate::routing::BENCH.len())));
            repaint();
            let _ = orr::take_usage();
            let t = Instant::now();
            // deltas go to a private channel so nothing touches the user's design
            let (dtx, drx) = channel();
            let mut streamed = false;
            let res = chat(agent, host, model, &[], &scene, p.text, &dtx, &|| {}, cancel, &mut streamed);
            let mut cmds: Vec<Command> = drx.try_iter().filter_map(|e| if let Event::Delta { commands, .. } = e { Some(commands) } else { None }).flatten().collect();
            let answer = res.map(|(_, rest)| {
                cmds.extend(rest);
                cmds
            });
            let cost = orr::take_usage().cost;
            let row = crate::routing::score(model, i, answer.map_err(|e| friendly_error(&e, model)), t.elapsed().as_secs_f32(), cost);
            let _ = tx.send(Event::BenchRow(row));
            repaint();
        }
    }
}

fn run_chat(agent: &ureq::Agent, host: &str, r: ChatReq, tx: &Sender<Event>, repaint: &dyn Fn(), cancel: &AtomicBool) -> Event {
    let t0 = Instant::now();
    let mut r = r;
    if r.images.is_empty() {
        if let Some(q) = r.quick_model.clone().filter(|q| *q != r.model) {
            let quick = crate::routing::classify_rules(&r.prompt).or_else(|| {
                let m = r.router_model.clone()?;
                let _ = tx.send(Event::Status(format!("Routing with {}…", display_model(&m))));
                repaint();
                route_with_model(agent, host, &m, &r.prompt)
            });
            if quick == Some(true) {
                let _ = tx.send(Event::Routed(q.clone()));
                r.model = q;
                r.fallback = None;
            }
        }
    }
    let mut prompt = r.prompt.clone();
    if !r.images.is_empty() {
        let Some(vm) = r.vision_model.clone() else {
            return Event::Error(format!(
                "Reading pictures needs a vision model. Install one with `ollama pull {RECOMMENDED_VISION}`, or pick a cloud model with 👁 in Copilot settings."
            ));
        };
        let _ = tx.send(Event::Status(format!("Reading {} with {vm}…", if r.images.len() == 1 { "the picture".to_string() } else { format!("{} pictures", r.images.len()) })));
        repaint();
        match describe(agent, host, &vm, &r.images, &r.prompt) {
            Ok(text) => {
                let _ = tx.send(Event::Described { model: vm, text: text.clone(), secs: t0.elapsed().as_secs_f32() });
                repaint();
                let ask = if r.prompt.trim().is_empty() { "Recreate the object shown in the picture(s)." } else { r.prompt.as_str() };
                prompt = format!("{ask}\n\nA vision model described the attached picture(s) as follows. Build it from this:\n{text}");
            }
            Err(e) => return Event::Error(e),
        }
        if cancel.load(Ordering::Relaxed) {
            return Event::Error("cancelled".into());
        }
    }
    let mut model = r.model.clone();
    let mut fallback = r.fallback.clone().filter(|f| *f != model && !orr::is_remote(&model));
    loop {
        let _ = tx.send(Event::Status(format!("Thinking with {}…", display_model(&model))));
        repaint();
        let mut streamed = false;
        match chat(agent, host, &model, &r.history, &r.scene, &prompt, tx, repaint, cancel, &mut streamed) {
            Ok((reply, commands)) => return Event::Done { model, reply, commands, secs: t0.elapsed().as_secs_f32() },
            Err(e) if orr::is_remote(&model) || e == "cancelled" => return Event::Error(e),
            // the model didn't fit in memory before producing anything: try the smaller one
            Err(e) if is_memory_error(&e) && !streamed && fallback.is_some() => {
                let next = fallback.take().unwrap_or_default();
                let _ = tx.send(Event::Status(format!("Not enough memory for {model}; switching to {next}…")));
                repaint();
                model = next;
            }
            Err(e) => return Event::Error(friendly_error(&e, &model)),
        }
    }
}

pub fn display_model(m: &str) -> String {
    if orr::is_remote(m) {
        format!("☁ {}", orr::model_id(m))
    } else {
        m.to_string()
    }
}

fn build_messages(history: &[ChatMsg], scene: &str, prompt: &str, remote: bool) -> Vec<Value> {
    let mut sys = copilot::system_prompt(scene);
    if remote {
        sys += &format!(
            "\n\nAnswer with ONE JSON object only, no prose around it. Each command follows this JSON schema: {}",
            copilot::command_schema()["properties"]["commands"]["items"]
        );
    }
    let mut messages = vec![
        json!({"role": "system", "content": sys}),
        json!({"role": "user", "content": copilot::EXAMPLE_REQUEST}),
        json!({"role": "assistant", "content": copilot::EXAMPLE_ANSWER}),
    ];
    // newest turns first, within a character budget (keeps prompts fast on local GPUs)
    let mut budget = 6000usize;
    let mut recent = vec![];
    for m in history.iter().rev().take(8) {
        let c: String = m.content.chars().take(1500).collect();
        if c.len() > budget {
            break;
        }
        budget -= c.len();
        recent.push(json!({"role": m.role, "content": c}));
    }
    messages.extend(recent.into_iter().rev());
    messages.push(json!({"role": "user", "content": prompt}));
    messages
}

/// Stream a builder answer, sending deltas as commands complete.
#[allow(clippy::too_many_arguments)]
fn chat(
    agent: &ureq::Agent,
    host: &str,
    model: &str,
    history: &[ChatMsg],
    scene: &str,
    prompt: &str,
    tx: &Sender<Event>,
    repaint: &dyn Fn(),
    cancel: &AtomicBool,
    streamed: &mut bool,
) -> Result<(String, Vec<Command>), String> {
    let remote = orr::is_remote(model);
    let messages = build_messages(history, scene, prompt, remote);
    let mut parser = StreamParser::default();
    let mut sent = 0usize;
    let mut last_reply_len = 0usize;
    let mut on_chunk = |chunk: &str| {
        *streamed = true;
        let new_cmds = parser.push(chunk);
        let reply = parser.reply_so_far();
        if !new_cmds.is_empty() || reply.len() != last_reply_len {
            last_reply_len = reply.len();
            sent += new_cmds.len();
            let _ = tx.send(Event::Delta { reply, commands: new_cmds });
            repaint();
        }
    };

    let raw = if remote {
        let o = orr::Opts { temperature: 0.15, json: true };
        orr::stream(agent, model, &messages, &o, cancel, &mut on_chunk)?
    } else {
        stream_ollama(agent, host, model, &messages, cancel, &mut on_chunk)?
    };
    match copilot::parse_ai_content(&raw) {
        Ok((reply, cmds)) => Ok((reply, cmds.into_iter().skip(sent).collect())),
        Err(_) if sent > 0 => Ok((parser.reply_so_far(), vec![])),
        // a model that answered in plain words: show them
        Err(_) if !raw.trim().is_empty() && !raw.contains('{') => Ok((strip_think(&raw), vec![])),
        Err(e) => Err(e),
    }
}

fn stream_ollama(
    agent: &ureq::Agent,
    host: &str,
    model: &str,
    messages: &[Value],
    cancel: &AtomicBool,
    on_chunk: &mut dyn FnMut(&str),
) -> Result<String, String> {
    use std::io::BufRead;
    let mut body = json!({
        "model": model,
        "messages": messages,
        "stream": true,
        "format": copilot::command_schema(),
        "think": false,
        "keep_alive": "30m",
        "options": {"temperature": 0.15, "num_ctx": 8192}
    });
    for attempt in 0..2 {
        let resp = agent.post(&format!("{host}/api/chat")).send_json(&body).map_err(|e| format!("Ollama request failed: {e}"))?;
        let status = resp.status();
        if !status.is_success() {
            let mut resp = resp;
            let v: Value = resp.body_mut().read_json().unwrap_or_default();
            let err = v["error"].as_str().unwrap_or("unknown error").to_string();
            // older Ollama versions (and some models) reject the "think" flag
            if attempt == 0 && err.contains("think") {
                body.as_object_mut().unwrap().remove("think");
                continue;
            }
            return Err(format!("Ollama error ({status}): {err}"));
        }
        let reader = std::io::BufReader::new(resp.into_body().into_with_config().limit(64 * 1024 * 1024).reader());
        let mut all = String::new();
        for line in reader.lines() {
            if cancel.load(Ordering::Relaxed) {
                return Err("cancelled".into());
            }
            let line = line.map_err(|e| e.to_string())?;
            if line.trim().is_empty() {
                continue;
            }
            let v: Value = serde_json::from_str(&line).map_err(|e| format!("bad stream line: {e}"))?;
            if let Some(e) = v["error"].as_str() {
                return Err(format!("Ollama error: {e}"));
            }
            let chunk = v["message"]["content"].as_str().unwrap_or("");
            if !chunk.is_empty() {
                all.push_str(chunk);
                on_chunk(chunk);
            }
            if v["done"].as_bool() == Some(true) {
                break;
            }
        }
        return Ok(all);
    }
    Err("Ollama request failed".into())
}

/// Downscale (max 1024 px) and re-encode a picture for a vision model; returns base64 PNG.
pub fn prepare_image(bytes: &[u8]) -> Result<(String, image::RgbaImage), String> {
    use base64::Engine;
    let img = image::load_from_memory(bytes).map_err(|e| format!("can't read the picture: {e}"))?;
    let (w, h) = (img.width(), img.height());
    let s = (1024.0 / w.max(h) as f32).min(1.0);
    let img = if s < 1.0 {
        img.resize(((w as f32 * s) as u32).max(1), ((h as f32 * s) as u32).max(1), image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    let mut png = Vec::new();
    rgba.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).map_err(|e| e.to_string())?;
    Ok((base64::engine::general_purpose::STANDARD.encode(png), rgba))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Live pictures -> parts run (costs a few cents on OpenRouter):
    /// `TR_PLAN_IMAGE=photo.png TR_PLAN_MODEL=openrouter:anthropic/claude-haiku-4.5 cargo test live_plan -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_plan_from_a_picture() {
        let img = std::fs::read(std::env::var("TR_PLAN_IMAGE").expect("TR_PLAN_IMAGE")).unwrap();
        let model = std::env::var("TR_PLAN_MODEL").expect("TR_PLAN_MODEL");
        orr::set_key(&crate::settings::Settings::load().openrouter_key);
        let (b64, _) = prepare_image(&img).unwrap();
        let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).build().into();
        let (tx, _rx) = channel();
        let r = run_plan(
            &agent,
            "http://127.0.0.1:11434",
            PlanReq {
                vision_model: model.clone(),
                planner_model: model,
                views: vec![("iso".into(), b64)],
                width_mm: Some(80.0),
                note: std::env::var("TR_PLAN_NOTE").unwrap_or_default(),
            },
            &tx,
            &|| {},
        )
        .unwrap();
        eprintln!("--- description ({:.0}s)
{}
--- parts", r.secs, r.description);
        for c in &r.components {
            eprintln!("{c:?}");
        }
        assert!(r.components.len() >= 2);
    }

    /// `TR_ROUTER_MODEL=qwen3:4b cargo test live_router -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_router_decides() {
        let model = std::env::var("TR_ROUTER_MODEL").expect("TR_ROUTER_MODEL");
        let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).build().into();
        for (req, want) in [("a castle", false), ("the peg should be blue", true), ("a desk organiser with three pen slots and a phone dock", false), ("2 mm higher", true)] {
            let t = Instant::now();
            let got = route_with_model(&agent, "http://127.0.0.1:11434", &model, req);
            eprintln!("{req:?} -> {got:?} (want quick={want}) in {:.1}s", t.elapsed().as_secs_f32());
        }
    }

    /// `TR_BENCH_MODELS=openrouter:anthropic/claude-haiku-4.5 cargo test live_bench -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_bench() {
        orr::set_key(&crate::settings::Settings::load().openrouter_key);
        let models: Vec<String> = std::env::var("TR_BENCH_MODELS").expect("TR_BENCH_MODELS").split(',').map(|s| s.trim().to_string()).collect();
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_per_read(Some(Duration::from_secs(STALL_SECS)))
            .http_status_as_error(false)
            .build()
            .into();
        let (tx, rx) = channel();
        run_bench(&agent, "http://127.0.0.1:11434", &models, &tx, &|| {}, &AtomicBool::new(false));
        let rows: Vec<crate::routing::BenchRow> = rx.try_iter().filter_map(|e| if let Event::BenchRow(r) = e { Some(r) } else { None }).collect();
        for r in &rows {
            eprintln!("{} #{}: score {} ok {} failed {} warnings {} shapes {} hole_cut {} {:.1}s ${:.4} {}", r.model, r.prompt + 1, r.score, r.ok_cmds, r.failed_cmds, r.warnings, r.shapes, r.hole_cut, r.secs, r.cost, r.note);
        }
        assert_eq!(rows.len(), models.len() * crate::routing::BENCH.len());
    }

    #[test]
    fn quick_model_is_the_biggest_small_builder() {
        let m = |name: &str, params: &str, builder: bool, vision: bool| LocalModel { name: name.into(), params: params.into(), builder, vision };
        let models = vec![m("qwen3:8b", "8.2B", true, false), m("qwen3:4b", "4.0B", true, false), m("qwen3:1.7b", "1.7B", true, false), m("tev1", "3.2B", false, false), m("llava", "4B", true, true)];
        assert_eq!(pick_quick(&models).as_deref(), Some("qwen3:4b"));
        assert_eq!(pick_quick(&models[..1]), None);
    }

    #[test]
    fn centre_positions_are_converted() {
        let mk = |z: f32, h: f32, hole: bool| Component { size: [10.0, 10.0, h], position: [0.0, 0.0, z], hole, ..Default::default() };
        // what Claude Haiku actually returned for the robot base: centres
        let mut p = vec![mk(6.0, 12.0, false), mk(36.0, 60.0, false), mk(59.5, 21.0, true), mk(6.0, 13.0, true)];
        fix_centre_positions(&mut p);
        let z: Vec<f32> = p.iter().map(|c| c.position[2]).collect();
        assert_eq!(z, vec![0.0, 6.0, 49.0, -0.5]);
        // already bottom positions: unchanged
        let mut q = vec![mk(0.0, 12.0, false), mk(12.0, 60.0, false)];
        fix_centre_positions(&mut q);
        assert_eq!(q[1].position[2], 12.0);
        // floating object is set down
        let mut r = vec![mk(5.0, 4.0, false), mk(9.0, 4.0, false)];
        fix_centre_positions(&mut r);
        assert_eq!((r[0].position[2], r[1].position[2]), (0.0, 4.0));
    }

    #[test]
    fn planner_answers_are_parsed_leniently() {
        let t = r#"<think>hmm</think> Sure: {"components":[
            {"name":"Base","shape":"Box","size":[60,40,"5"],"position":[0,0,0],"group":"Bracket"},
            {"name":"Bolt hole","shape":"cylinder","size":[6,6],"position":[20,0,-1],"hole":true,"group":"Bracket"},
            {"name":"bad","shape":"box","size":[0,1,1],"position":[0,0,0]},
            {"shape":"sphere","size":[10,10,10],"pos":[0,0,5]}
        ]} thanks"#;
        let c = parse_components(t).unwrap();
        assert_eq!(c.len(), 3);
        assert_eq!((c[0].shape.as_str(), c[0].size, c[0].group.as_str()), ("box", [60.0, 40.0, 5.0], "Bracket"));
        assert!(c[1].hole && c[1].size[2] == 6.0);
        assert_eq!((c[2].name.as_str(), c[2].position), ("Part 3", [0.0, 0.0, 5.0]));
        assert!(parse_components("no json here").is_err());
    }

    fn lm(name: &str, vision: bool, builder: bool) -> LocalModel {
        LocalModel { name: name.into(), vision, builder, params: String::new() }
    }

    #[test]
    fn picks_models() {
        let ms = vec![lm("tev1:latest", false, false), lm("llama3.2:latest", false, true), lm("qwen3:8b", false, true), lm("llama3.2-vision:latest", true, true)];
        assert_eq!(pick_builder(&ms).as_deref(), Some("qwen3:8b"));
        assert_eq!(pick_vision(&ms).as_deref(), Some("llama3.2-vision:latest"));
        assert_eq!(pick_builder(&[lm("tev1", false, false)]), None);
        let sized = |n: &str, p: &str| LocalModel { name: n.into(), vision: false, builder: true, params: p.into() };
        let ms = vec![sized("qwen3:8b", "8.2B"), sized("qwen3:4b", "4.0B"), sized("llama3.2:latest", "3.2B")];
        assert_eq!(pick_smaller(&ms, "qwen3:8b").as_deref(), Some("qwen3:4b"));
        assert_eq!(pick_smaller(&ms, "llama3.2:latest"), None);
    }

    #[test]
    fn image_is_downscaled_png() {
        let img = image::RgbaImage::from_pixel(2048, 1024, image::Rgba([200, 10, 10, 255]));
        let mut bytes = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png).unwrap();
        let (b64, small) = prepare_image(&bytes).unwrap();
        assert_eq!((small.width(), small.height()), (1024, 512));
        assert!(b64.starts_with("iVBOR"));
    }

    /// Talks to a real local Ollama: `cargo test live_ollama -- --ignored --nocapture`
    /// Talks to a real model (local Ollama by default, or TR_TEST_MODEL=openrouter:...):
    /// `cargo test live_ollama -- --ignored --nocapture`. Runs the same check-and-fix round as the app.
    #[test]
    #[ignore]
    fn live_ollama_builds_a_plate() {
        use crate::scene::Document;
        let host = "http://127.0.0.1:11434".to_string();
        let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).build().into();
        let models = list_local(&agent, &host).unwrap_or_default();
        let model = std::env::var("TR_TEST_MODEL").ok().or_else(|| pick_builder(&models)).expect("a builder model");
        let request = std::env::var("TR_TEST_PROMPT")
            .unwrap_or_else(|_| "a 60 x 30 mm red name tag 3 mm thick with a 5 mm keyring hole near the left end".into());
        let mut prompt = request.clone();
        let mut doc = Document::default();
        for round in 0..2 {
            let (tx, rx) = channel();
            let t = Instant::now();
            let req = ChatReq {
                model: model.clone(),
                vision_model: None,
                history: vec![],
                scene: copilot::describe_scene(&doc, &[]),
                prompt: prompt.clone(),
                images: vec![],
                fallback: pick_smaller(&models, &model),
                quick_model: None,
                router_model: None,
            };
            let ev = run_chat(&agent, &host, req, &tx, &|| {}, &AtomicBool::new(false));
            let mut cmds: Vec<Command> = rx.try_iter().filter_map(|e| if let Event::Delta { commands, .. } = e { Some(commands) } else { None }).flatten().collect();
            let Event::Done { reply, commands, model, .. } = ev else { panic!("{ev:?}") };
            cmds.extend(commands);
            println!("[round {round}] {model} in {:.1}s: {reply}", t.elapsed().as_secs_f32());
            doc = Document::default();
            let (mut sel, mut last) = (vec![], vec![]);
            let mut warnings = vec![];
            for c in &cmds {
                let r = copilot::apply(&mut doc, &mut sel, &mut last, c);
                println!("  {} -> {:?}", serde_json::to_string(c).unwrap(), r.as_ref().map(|r| &r.0));
                if let Ok((_, copilot::Effect::Warnings(w))) = r {
                    warnings.extend(w);
                }
            }
            for w in &warnings {
                println!("  WARNING {w}");
            }
            if warnings.is_empty() || round == 1 {
                break;
            }
            prompt = copilot::review_prompt(&request, &cmds, &warnings);
        }
        for s in &doc.shapes {
            let v = s.mesh().transformed(s.matrix()).volume();
            let (mn, mx) = s.world_bbox();
            println!("  result \"{}\": bbox {:?}..{:?}, volume {v:.1} mm3", s.name, mn, mx);
        }
        assert!(!doc.shapes.is_empty());
        // TR_TEST_SAVE=path.trd keeps the result to open in the app
        if let Ok(p) = std::env::var("TR_TEST_SAVE") {
            crate::io::save(std::path::Path::new(&p), &doc).unwrap();
            println!("  saved {p}");
        }
    }
}
