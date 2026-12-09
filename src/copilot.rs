//! AI Copilot command layer: the JSON command language the language model speaks,
//! the system prompt, a streaming parser that yields each command as soon as it is
//! complete, an instant rule-based parser for simple requests, and `apply`, which
//! executes a command against the document.

use crate::scene::*;
use glam::Vec3;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// One editor command. Vector fields stay as JSON values so we can be lenient
/// (models sometimes write `20` instead of `[20,20,20]`, or 2-element arrays).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Command {
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub targets: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shape: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<Value>,
    /// Centre of the whole part (alternative to `position`, which is the base centre).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub center: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rotation: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vector: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hole: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sides: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ratio: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub axis: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
    /// Words for a "text" shape.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Font file for a "text" shape (e.g. "arialbd.ttf").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font: Option<String>,
    /// Settings for a generator shape, e.g. {"teeth": 24, "bore": 6}.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

impl Command {
    pub fn new(action: &str) -> Self {
        Self { action: action.into(), ..Default::default() }
    }
    fn with_target(mut self, t: &str) -> Self {
        self.target = Some(t.into());
        self
    }
}

pub const ACTIONS: &[&str] = &[
    "add", "delete", "select", "move", "set_transform", "rotate", "scale", "set_color", "set_hole",
    "set_param", "rename", "duplicate", "group", "ungroup", "mirror", "align", "drop", "view",
    "clear_scene", "undo", "redo", "chat",
];

pub const SHAPES: &[&str] = &[
    "box", "cylinder", "sphere", "cone", "pyramid", "roof", "wedge", "half_sphere", "torus", "tube",
    "polygon", "star", "text", "gear", "bolt", "nut", "spring", "hinge", "box_with_lid", "honeycomb",
    "rounded_box", "countersink",
];

/// JSON schema for Ollama's structured output.
pub fn command_schema() -> Value {
    let vec3 = json!({"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3});
    json!({
        "type": "object",
        "properties": {
            "reply": {"type": "string"},
            "commands": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "action": {"type": "string", "enum": ACTIONS},
                        "target": {"type": "string"},
                        "targets": {"type": "array", "items": {"type": "string"}},
                        "shape": {"type": "string", "enum": SHAPES},
                        "name": {"type": "string"},
                        "position": vec3,
                        "center": vec3,
                        "size": vec3,
                        "rotation": vec3,
                        "vector": vec3,
                        "color": {"type": "string"},
                        "hole": {"type": "boolean"},
                        "sides": {"type": "number"},
                        "ratio": {"type": "number"},
                        "number": {"type": "number"},
                        "axis": {"type": "string", "enum": ["x", "y", "z"]},
                        "mode": {"type": "string", "enum": ["min", "center", "max"]},
                        "view": {"type": "string", "enum": ["home", "top", "front", "right", "fit"]},
                        "text": {"type": "string"},
                        "font": {"type": "string"},
                        "params": {"type": "object"}
                    },
                    "required": ["action"]
                }
            }
        },
        "required": ["reply", "commands"]
    })
}

pub fn system_prompt(scene: &str) -> String {
    format!(
        r##"You are the AI copilot inside "TinkerRust 3D", a TinkerCad-style solid modeling app for 3D printing.
Turn the user's request into editor commands.

COORDINATES: millimetres. Z is up and the workplane is z = 0. X is right, -Y is toward the viewer (front), +Y is back.
Every shape is described by its bounding box: "size" is [width x, depth y, height z] and you place it with EITHER
"position" = the centre of its BOTTOM face, OR "center" = the centre of the whole part. A shape resting on the
workplane has position z = 0. A part standing on top of a 6 mm plate has position z = 6 (not its middle height):
e.g. a 50 mm tall upright on that plate: position [x,y,6] or center [x,y,31]. Objects side by side: offset x by about
the sum of their half widths.
ORIENTATION: round and long shapes (cylinder, cone, tube, polygon, star, ...) stand upright along Z by default. Add
"axis": "x" or "axis": "y" to lay one along that world axis (pins, axles, horizontal holes); "size" stays in world
axes, so a hole 8 mm wide running 70 mm along X is {{"shape":"cylinder","axis":"x","size":[70,8,8],"center":[0,0,40]}}.
Use "center" with "axis".

SHAPES: box, cylinder, sphere, cone, pyramid, roof (triangular prism, ridge along Y), wedge (ramp; tall side at -X),
half_sphere (dome), torus (ring; size z = tube thickness), tube (hollow cylinder; ratio = wall thickness as a fraction
of the radius, 0.02-0.95), polygon (prism; sides = number of sides, 6 = hexagon), star (sides = points, ratio = inner
radius 0.1-0.95). Round shapes: sides = smoothness (default 32; 64 for large parts). Cone: ratio = top radius / bottom
radius (0 = pointed).
TEXT: {{"action":"add","shape":"text","text":"HELLO","size":[0,10,3],"position":[0,-20,0]}} makes raised letters lying
on the workplane: size y = letter height, size z = thickness, size x = total width (0 = automatic from the letters).
Optional "font": arialbd.ttf (default), arial.ttf, impact.ttf, consola.ttf, georgiab.ttf, comic.ttf, verdana.ttf.
Engraved text = a text hole sunk ~1 mm into the top face, then group it with the solid.

HOLES: any shape can be a hole ("hole": true). A hole only cuts material once it is GROUPED with the solids: add the
solid part(s), add the hole shape(s) overlapping them, then {{"action":"group","targets":[names...],"name":"..."}}.
Make holes extend about 1 mm past the faces they cut through (e.g. a through hole in a 4 mm plate: height 6, z = -1).
A hole only cuts where it overlaps a solid: a hole floating in empty space does nothing, and a hole completely buried
inside a solid only makes a hidden void. Grooves, pockets and blind holes must break through the face they cut: a
1 mm deep groove in the top of a 6 mm thick part spans z 5 to 7 (position z = 5, height 2). A pivot hole through two
upright side plates runs along the axis that crosses both plates and is long enough to pass through both.
Patterns: holes on a bolt circle of DIAMETER D sit at radius D/2 (4 holes on an 80 mm bolt circle: x,y = (+-28.28,
+-28.28) or (+-40,0),(0,+-40)); check every hole lies inside the part it should cut.

Respond ONLY with JSON: {{"reply": "<one short friendly sentence>", "commands": [ ... ]}}
Each command has "action" plus only the fields it needs:
- add: shape, name, position [x,y,z] or center [x,y,z], size [x,y,z], axis x|y|z, rotation [deg x,y,z], color
  (name or #hex), hole, sides, ratio
- delete / select / drop (rest on the workplane) / ungroup: target
- move: target, vector [dx,dy,dz] (relative, mm)
- set_transform: target + absolute position (or center) and/or size and/or rotation
- rotate: target, vector [deg x,y,z] (relative, about the object's centre)
- scale: target, vector [fx,fy,fz] factors (or number for uniform)
- set_color: target, color.   set_hole: target, hole (true = hole, false = solid)
- set_param: target, sides and/or ratio.   rename: target, name
- duplicate: target, number (copies), vector (offset between copies, mm)
- group: targets [names] (or target), name. Combines the parts; holes are subtracted from the solids.
- mirror: target, axis x|y|z.   align: targets, axis x|y|z, mode min|center|max
- view: view home|top|front|right|fit.   clear_scene.   undo.   redo
- chat: the user only asked a question; put the answer in reply and make no changes.
"target" is an object name (as you named it when adding), "selected", "all", "last" (what the previous command
made) or a kind such as "holes", "cylinders". Give every part a clear, unique name; parts added earlier in the same
answer can be targeted by name. Compute coordinates yourself for patterns (e.g. 6 holes on a circle of radius r:
x = r*cos(a), y = r*sin(a)). Keep designs printable: parts touch or overlap, nothing floats, walls at least 1.2 mm.

GENERATORS: ready-made parametric parts. {{"action":"add","shape":"gear","params":{{"teeth":24,"bore":6}},"position":[0,0,0]}}
Give only the params you need (the rest use these defaults, all in mm); "size" is not needed because the params set
the real dimensions. A countersink is a hole: put its top at the surface it cuts and group it with the solid.
{gens}

CURRENT DESIGN:
{scene}"##,
        gens = crate::generators::prompt_help()
    )
}

/// One worked example (keeps small models on-format).
pub const EXAMPLE_REQUEST: &str = "a 40 mm square plate 4 mm thick with a 10 mm hole in the middle";
pub const EXAMPLE_ANSWER: &str = r#"{"reply":"Made a 40 mm plate with a 10 mm hole through the centre.","commands":[{"action":"add","shape":"box","name":"Plate","position":[0,0,0],"size":[40,40,4],"color":"blue"},{"action":"add","shape":"cylinder","name":"Center Hole","position":[0,0,-1],"size":[10,10,6],"hole":true},{"action":"group","targets":["Plate","Center Hole"],"name":"Plate"}]}"#;

/// Text description of the design for the prompt.
pub fn describe_scene(doc: &Document, sel: &[u64]) -> String {
    if doc.shapes.is_empty() {
        return "(empty workplane)".into();
    }
    let mut out = format!("{} objects (units mm):\n", doc.shapes.len());
    for s in doc.shapes.iter().take(80) {
        let (mn, mx) = s.world_bbox();
        let kind = match &s.kind {
            ShapeKind::Prim { kind, .. } => shape_word(*kind).to_string(),
            ShapeKind::Group { children, .. } => format!("group of {}", children.len()),
            ShapeKind::Imported { .. } => "imported mesh".into(),
            ShapeKind::Text { text, .. } => format!("text {:?}", text),
            ShapeKind::Outline { rings } => format!("extruded outline ({} rings)", rings.len()),
            ShapeKind::Gen { gen, params } => format!("{} generator ({})", gen.key(), gen.summary(params)),
        };
        out += &format!(
            "- \"{}\" {}{} color {} position [{}] size [{}] rotation [{}] bbox x {:.1}..{:.1} y {:.1}..{:.1} z {:.1}..{:.1}{}{}\n",
            s.name,
            kind,
            if s.hole { " HOLE" } else { "" },
            hex(s.color),
            fmt3(s.pos),
            fmt3(s.size),
            fmt3(s.rot),
            mn.x, mx.x, mn.y, mx.y, mn.z, mx.z,
            if sel.contains(&s.id) { " [selected]" } else { "" },
            if s.hidden { " [hidden]" } else { "" },
        );
    }
    if doc.shapes.len() > 80 {
        out += &format!("... and {} more\n", doc.shapes.len() - 80);
    }
    out
}

fn fmt3(v: Vec3) -> String {
    let f = |x: f32| {
        let r = (x * 100.0).round() / 100.0;
        if r == r.trunc() { format!("{}", r as i64) } else { format!("{r}") }
    };
    format!("{},{},{}", f(v.x), f(v.y), f(v.z))
}

pub fn hex(c: [f32; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", (c[0] * 255.0) as u8, (c[1] * 255.0) as u8, (c[2] * 255.0) as u8)
}

pub fn shape_word(k: PrimKind) -> &'static str {
    match k {
        PrimKind::Box => "box",
        PrimKind::Cylinder => "cylinder",
        PrimKind::Sphere => "sphere",
        PrimKind::Cone => "cone",
        PrimKind::Pyramid => "pyramid",
        PrimKind::Roof => "roof",
        PrimKind::Wedge => "wedge",
        PrimKind::HalfSphere => "half_sphere",
        PrimKind::Torus => "torus",
        PrimKind::Tube => "tube",
        PrimKind::Polygon => "polygon",
        PrimKind::Star => "star",
    }
}

/// Shape word (with common synonyms) -> kind and an optional preset side count.
pub fn parse_shape(s: &str) -> Option<(PrimKind, Option<u32>)> {
    let s = s.trim().to_lowercase().replace([' ', '-'], "_");
    let s = s.trim_end_matches('s');
    Some(match s {
        "box" | "boxe" | "cube" | "block" | "brick" | "plate" | "slab" => (PrimKind::Box, None),
        "cylinder" | "cyl" | "rod" | "disc" | "disk" | "peg" | "post" => (PrimKind::Cylinder, None),
        "sphere" | "ball" | "orb" => (PrimKind::Sphere, None),
        "cone" => (PrimKind::Cone, None),
        "pyramid" => (PrimKind::Pyramid, None),
        "roof" | "prism" | "triangular_prism" => (PrimKind::Roof, None),
        "wedge" | "ramp" => (PrimKind::Wedge, None),
        "half_sphere" | "halfsphere" | "hemisphere" | "dome" => (PrimKind::HalfSphere, None),
        "toru" | "torus" | "ring" | "donut" | "doughnut" => (PrimKind::Torus, None),
        "tube" | "pipe" => (PrimKind::Tube, None),
        "polygon" => (PrimKind::Polygon, None),
        "hexagon" | "hex" => (PrimKind::Polygon, Some(6)),
        "octagon" => (PrimKind::Polygon, Some(8)),
        "pentagon" => (PrimKind::Polygon, Some(5)),
        "triangle" => (PrimKind::Polygon, Some(3)),
        "star" => (PrimKind::Star, None),
        _ => return None,
    })
}

const COLORS: &[(&str, [u8; 3])] = &[
    ("red", [229, 57, 51]),
    ("dark red", [150, 25, 25]),
    ("orange", [245, 140, 30]),
    ("yellow", [250, 205, 40]),
    ("gold", [212, 175, 55]),
    ("green", [50, 170, 75]),
    ("dark green", [25, 100, 45]),
    ("lime", [140, 200, 50]),
    ("teal", [25, 160, 160]),
    ("cyan", [40, 200, 220]),
    ("light blue", [120, 180, 240]),
    ("sky blue", [110, 180, 235]),
    ("blue", [40, 120, 230]),
    ("navy", [30, 50, 120]),
    ("dark blue", [30, 55, 150]),
    ("purple", [140, 75, 190]),
    ("violet", [150, 90, 210]),
    ("magenta", [220, 50, 180]),
    ("pink", [235, 90, 155]),
    ("brown", [130, 85, 45]),
    ("tan", [210, 180, 140]),
    ("beige", [225, 210, 175]),
    ("white", [242, 242, 242]),
    ("silver", [190, 192, 198]),
    ("light gray", [200, 200, 200]),
    ("light grey", [200, 200, 200]),
    ("gray", [128, 128, 128]),
    ("grey", [128, 128, 128]),
    ("dark gray", [70, 70, 70]),
    ("dark grey", [70, 70, 70]),
    ("black", [30, 30, 30]),
];

pub fn parse_color(s: &str) -> Option<[f32; 3]> {
    let s = s.trim().to_lowercase();
    if let Some(h) = s.strip_prefix('#') {
        let v = |i: usize, n: usize| u8::from_str_radix(&h[i..i + n], 16).ok();
        let rgb = match h.len() {
            6 => [v(0, 2)?, v(2, 2)?, v(4, 2)?],
            3 => [v(0, 1)? * 17, v(1, 1)? * 17, v(2, 1)? * 17],
            _ => return None,
        };
        return Some(rgb.map(|c| c as f32 / 255.0));
    }
    let s = s.replace('_', " ");
    COLORS
        .iter()
        .find(|(n, _)| *n == s)
        .or_else(|| COLORS.iter().filter(|(n, _)| s.contains(n)).max_by_key(|(n, _)| n.len()))
        .map(|(_, c)| c.map(|x| x as f32 / 255.0))
}

/// Lenient vec3: `[x,y,z]`, `[x,y]` (z = fill), or a single number (uniform).
pub fn vec3(v: &Option<Value>, fill: f32) -> Option<Vec3> {
    match v.as_ref()? {
        Value::Number(n) => Some(Vec3::splat(n.as_f64()? as f32)),
        Value::Array(a) => {
            let g = |i: usize| a.get(i).and_then(|x| x.as_f64()).map(|x| x as f32);
            let x = g(0)?;
            Some(Vec3::new(x, g(1).unwrap_or(fill), g(2).unwrap_or(fill)))
        }
        _ => None,
    }
}

// ------------------------------------------------------------------ streaming

#[derive(Deserialize)]
struct AiOut {
    #[serde(default)]
    reply: String,
    #[serde(default)]
    commands: Vec<Value>,
}

/// Incremental parser for a streamed `{"reply": "...", "commands": [ {...}, ... ]}`.
/// Yields the reply text as it grows and each command the moment its closing brace arrives.
#[derive(Default)]
pub struct StreamParser {
    pub buf: String,
    scanned: usize,
    in_string: bool,
    escape: bool,
    depth: i32,
    cmds_start: Option<usize>,
    obj_start: Option<usize>,
    pub emitted: usize,
}

impl StreamParser {
    pub fn push(&mut self, chunk: &str) -> Vec<Command> {
        self.buf.push_str(chunk);
        let mut out = vec![];
        if self.cmds_start.is_none() {
            if let Some(k) = find_key(&self.buf, "commands") {
                if let Some(b) = self.buf[k..].find('[') {
                    self.cmds_start = Some(k + b + 1);
                    self.scanned = k + b + 1;
                }
            }
        }
        if self.cmds_start.is_none() {
            return out;
        }
        let bytes = self.buf.as_bytes();
        let mut i = self.scanned;
        while i < bytes.len() {
            let c = bytes[i];
            if self.in_string {
                if self.escape {
                    self.escape = false;
                } else if c == b'\\' {
                    self.escape = true;
                } else if c == b'"' {
                    self.in_string = false;
                }
            } else {
                match c {
                    b'"' => self.in_string = true,
                    b'{' => {
                        if self.depth == 0 {
                            self.obj_start = Some(i);
                        }
                        self.depth += 1;
                    }
                    b'}' => {
                        self.depth -= 1;
                        if self.depth == 0 {
                            if let Some(s) = self.obj_start.take() {
                                if let Ok(cmd) = serde_json::from_str::<Command>(&self.buf[s..=i]) {
                                    if !cmd.action.is_empty() {
                                        out.push(cmd);
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            i += 1;
        }
        self.scanned = i;
        self.emitted += out.len();
        out
    }

    /// Best-effort decode of the (possibly unfinished) "reply" string.
    pub fn reply_so_far(&self) -> String {
        let Some(k) = find_key(&self.buf, "reply") else { return String::new() };
        let rest = &self.buf[k..];
        let Some(q) = rest.find('"') else { return String::new() };
        let mut out = String::new();
        let mut chars = rest[q + 1..].chars();
        while let Some(ch) = chars.next() {
            match ch {
                '"' => break,
                '\\' => match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('u') => {
                        let hex: String = chars.by_ref().take(4).collect();
                        if let Some(c) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                            out.push(c);
                        }
                    }
                    Some(c) => out.push(c),
                    None => break,
                },
                c => out.push(c),
            }
        }
        out
    }
}

fn find_key(s: &str, key: &str) -> Option<usize> {
    let pat = format!("\"{key}\"");
    let k = s.find(&pat)? + pat.len();
    let colon = s[k..].find(':')?;
    Some(k + colon + 1)
}

/// Parse a full model answer; tolerant of code fences, `<think>` blocks and bare arrays.
pub fn parse_ai_content(content: &str) -> Result<(String, Vec<Command>), String> {
    let mut s = content.trim();
    if let Some(end) = s.find("</think>") {
        s = s[end + 8..].trim();
    }
    let s = s.trim_start_matches("```json").trim_start_matches("```").trim_end_matches("```").trim();
    let start = s.find(['{', '[']).ok_or_else(|| "the model did not return JSON".to_string())?;
    let s = &s[start..];
    let out: AiOut = if s.starts_with('[') {
        AiOut { reply: String::new(), commands: serde_json::from_str(s).map_err(|e| e.to_string())? }
    } else {
        let mut de = serde_json::Deserializer::from_str(s).into_iter::<Value>();
        let v = de.next().ok_or("empty JSON")?.map_err(|e| format!("invalid JSON from the model: {e}"))?;
        if v.get("action").is_some() {
            AiOut { reply: String::new(), commands: vec![v] }
        } else {
            serde_json::from_value(v).map_err(|e| e.to_string())?
        }
    };
    let cmds = out
        .commands
        .into_iter()
        .filter_map(|c| serde_json::from_value::<Command>(c).ok())
        .filter(|c| !c.action.is_empty())
        .collect();
    Ok((out.reply, cmds))
}

// ------------------------------------------------------------------ instant commands

fn number_mm(words: &[&str]) -> Option<f32> {
    for (i, w) in words.iter().enumerate() {
        let t = w.trim_end_matches("mm");
        if let Ok(v) = t.parse::<f32>() {
            let unit_next = words.get(i + 1).copied();
            if w.ends_with("mm") || unit_next == Some("mm") || unit_next.is_none() || unit_next.is_some_and(|u| parse_shape(u).is_some()) {
                return Some(v);
            }
            if unit_next == Some("cm") {
                return Some(v * 10.0);
            }
        }
    }
    None
}

/// Simple requests handled instantly, without a language model.
pub fn parse_simple(text: &str) -> Option<Vec<Command>> {
    let t = text.trim().trim_end_matches(['.', '!']).to_lowercase();
    let t = t.trim_start_matches("please ").trim();
    match t {
        "undo" | "undo that" | "undo it" => return Some(vec![Command::new("undo")]),
        "redo" | "redo that" => return Some(vec![Command::new("redo")]),
        "clear" | "clear scene" | "clear the scene" | "clear all" | "delete everything" | "delete all" | "start over" => {
            return Some(vec![Command::new("clear_scene")])
        }
        "delete" | "delete it" | "delete selected" | "delete selection" | "remove it" | "delete that" => {
            return Some(vec![Command::new("delete").with_target("selected")])
        }
        "group" | "group them" | "group it" | "group selected" | "group selection" | "combine them" => {
            return Some(vec![Command::new("group").with_target("selected")])
        }
        "group all" | "group everything" => return Some(vec![Command::new("group").with_target("all")]),
        "ungroup" | "ungroup it" | "ungroup selected" => return Some(vec![Command::new("ungroup").with_target("selected")]),
        "make it a hole" | "turn it into a hole" | "hole" | "make hole" => {
            let mut c = Command::new("set_hole").with_target("selected");
            c.hole = Some(true);
            return Some(vec![c]);
        }
        "make it solid" | "solid" | "turn it into a solid" => {
            let mut c = Command::new("set_hole").with_target("selected");
            c.hole = Some(false);
            return Some(vec![c]);
        }
        "drop it" | "drop" | "drop to workplane" | "put it on the workplane" => {
            return Some(vec![Command::new("drop").with_target("selected")])
        }
        "duplicate" | "duplicate it" | "copy it" => {
            let mut c = Command::new("duplicate").with_target("selected");
            c.number = Some(1.0);
            return Some(vec![c]);
        }
        _ => {}
    }
    for v in ["top", "front", "right", "home"] {
        if t == format!("{v} view") || t == format!("view {v}") || t == format!("show {v}") {
            let mut c = Command::new("view");
            c.view = Some(v.into());
            return Some(vec![c]);
        }
    }
    if t == "fit" || t == "zoom to fit" || t == "fit view" {
        let mut c = Command::new("view");
        c.view = Some("fit".into());
        return Some(vec![c]);
    }
    // "add a red 30mm box", "add a blue sphere", "add a box hole"
    let words: Vec<&str> = t.split_whitespace().collect();
    if matches!(words.first(), Some(&"add") | Some(&"insert") | Some(&"place")) && words.len() <= 7 {
        let rest = &words[1..];
        let (kind, preset) = rest.iter().find_map(|w| parse_shape(w))?;
        let allowed = |w: &str| {
            matches!(w, "a" | "an" | "one" | "new" | "hole" | "mm" | "solid")
                || parse_shape(w).is_some()
                || parse_color(w).is_some()
                || w.trim_end_matches("mm").parse::<f32>().is_ok()
        };
        // anything more descriptive ("add a box on top of the cylinder") goes to the model
        if !rest.iter().all(|w| allowed(w)) {
            return None;
        }
        let mut c = Command::new("add");
        c.shape = Some(shape_word(kind).into());
        if let Some(n) = preset {
            c.sides = Some(n as f32);
        }
        c.hole = rest.contains(&"hole").then_some(true);
        c.color = rest.iter().find(|w| parse_color(w).is_some()).map(|w| w.to_string());
        if let Some(mm) = number_mm(rest) {
            c.size = Some(json!(mm));
        }
        return Some(vec![c]);
    }
    None
}

// ------------------------------------------------------------------ apply

/// Side effects the app handles itself.
#[derive(Debug, PartialEq)]
pub enum Effect {
    None,
    View(String),
    Undo,
    Redo,
    /// The command worked but the geometry check found problems.
    Warnings(Vec<String>),
}

/// Rotation that lays a Z-up shape along a world axis, and the matching size mapping.
fn axis_rotation(axis: &str) -> Option<Vec3> {
    match axis.trim().to_lowercase().as_str() {
        "x" => Some(Vec3::new(0.0, 90.0, 0.0)),
        "y" => Some(Vec3::new(-90.0, 0.0, 0.0)),
        "z" => Some(Vec3::ZERO),
        _ => None,
    }
}

/// World-axis extents -> the shape's own (local) size for a shape laid along `axis`.
fn local_size(axis: &str, w: Vec3) -> Vec3 {
    match axis.trim().to_lowercase().as_str() {
        "x" => Vec3::new(w.z, w.y, w.x),
        "y" => Vec3::new(w.x, w.z, w.y),
        _ => w,
    }
}

/// Base-centre position that puts the middle of `s` at `center`.
fn pos_for_center(s: &Shape, center: Vec3) -> Vec3 {
    center - s.quat() * Vec3::new(0.0, 0.0, s.size.z * 0.5)
}

fn world_tris(s: &Shape) -> Vec<crate::mesh::Tri> {
    s.mesh().transformed(s.matrix()).tris.clone()
}

fn bbox_touch(a: (Vec3, Vec3), b: (Vec3, Vec3), tol: f32) -> bool {
    (0..3).all(|k| a.0[k] <= b.1[k] + tol && b.0[k] <= a.1[k] + tol)
}

/// Geometry checks for parts about to be grouped: holes that cut nothing, holes buried
/// inside the material (hidden voids), and solid parts that don't touch the others.
pub fn check_parts(doc: &Document, ids: &[u64]) -> Vec<String> {
    let parts: Vec<&Shape> = ids.iter().filter_map(|id| doc.find(*id)).filter(|s| !s.hidden).collect();
    let solids: Vec<&Shape> = parts.iter().copied().filter(|s| !s.hole).collect();
    let holes: Vec<&Shape> = parts.iter().copied().filter(|s| s.hole).collect();
    let mut out = Vec::new();
    if solids.len() >= 2 {
        let boxes: Vec<(Vec3, Vec3)> = solids.iter().map(|s| s.world_bbox()).collect();
        for (i, s) in solids.iter().enumerate() {
            if !boxes.iter().enumerate().any(|(j, b)| j != i && bbox_touch(boxes[i], *b, 0.05)) {
                let (mn, mx) = boxes[i];
                out.push(format!(
                    "solid \"{}\" (x {:.1}..{:.1}, y {:.1}..{:.1}, z {:.1}..{:.1}) doesn't touch any other solid part, so it would float or print separately",
                    s.name, mn.x, mx.x, mn.y, mx.y, mn.z, mx.z
                ));
            }
        }
    }
    if holes.is_empty() || solids.is_empty() {
        return out;
    }
    let solid_tris: Vec<Vec<crate::mesh::Tri>> = solids.iter().map(|s| world_tris(s)).collect();
    let hole_tris: Vec<Vec<crate::mesh::Tri>> = holes.iter().map(|s| world_tris(s)).collect();
    // (hole volume, volume of the hole that overlaps solid material)
    let vols: Vec<(f32, f32)> = crate::csg::run_big_stack(move || {
        let mut all = Vec::new();
        for t in solid_tris {
            all = crate::csg::union(all, crate::csg::from_tris(&t));
        }
        hole_tris
            .iter()
            .map(|t| {
                let hv = crate::mesh::Mesh::new(t.clone()).volume();
                let inter = crate::csg::intersect(crate::csg::from_tris(t), all.clone());
                (hv, crate::mesh::Mesh::new(crate::csg::to_tris(&inter)).volume())
            })
            .collect()
    });
    let fmt_box = |(mn, mx): (Vec3, Vec3)| format!("x {:.1}..{:.1}, y {:.1}..{:.1}, z {:.1}..{:.1}", mn.x, mx.x, mn.y, mx.y, mn.z, mx.z);
    const AXES: [&str; 3] = ["X", "Y", "Z"];
    let mut missed = false;
    for (h, (hv, iv)) in holes.iter().zip(vols) {
        let hb = h.world_bbox();
        let at = fmt_box(hb);
        let dir = dominant_axis(h.quat() * Vec3::Z);
        if iv < (hv * 0.005).max(0.01) {
            missed = true;
            out.push(format!(
                "hole \"{}\" ({at}, its axis runs along {}) doesn't overlap any solid part, so it cuts nothing; move it or change its axis so it crosses the part(s) it should cut",
                h.name, AXES[dir]
            ));
        } else if iv > hv * 0.985 {
            let mut msg = format!(
                "hole \"{}\" ({at}, its axis runs along {}) is completely buried inside the material, so it only makes a hidden internal void; it must break through the surface it should cut",
                h.name, AXES[dir]
            );
            // the usual cause: a hole meant to go through a part's thickness laid along the wrong axis
            if let Some(host) = solids.iter().find(|s| bbox_touch(s.world_bbox(), hb, 0.0)) {
                let (mn, mx) = host.world_bbox();
                let ext = mx - mn;
                let thin = (0..3).min_by(|a, b| ext[*a].total_cmp(&ext[*b])).unwrap_or(2);
                if thin != dir {
                    msg += &format!(
                        ". \"{}\" is thinnest along {} ({:.1} mm), so a hole through it should run along {} ({})",
                        host.name,
                        AXES[thin],
                        ext[thin],
                        AXES[thin],
                        if thin == 2 { "the default upright axis: no axis field".to_string() } else { format!("\"axis\": \"{}\"", AXES[thin].to_lowercase()) }
                    );
                }
            }
            out.push(msg);
        }
    }
    if missed {
        let list: Vec<String> = solids.iter().map(|s| format!("\"{}\" {}", s.name, fmt_box(s.world_bbox()))).collect();
        out.push(format!("for reference, the solid parts are: {}", list.join("; ")));
    }
    out
}

/// Index of the world axis a direction mostly points along.
fn dominant_axis(v: Vec3) -> usize {
    let a = v.abs();
    if a.x >= a.y && a.x >= a.z {
        0
    } else if a.y >= a.z {
        1
    } else {
        2
    }
}

/// Follow-up request asking the model to correct its own answer.
pub fn review_prompt(request: &str, commands: &[Command], problems: &[String]) -> String {
    let prev = serde_json::to_string(&json!({ "commands": commands })).unwrap_or_default();
    format!(
        "{request}\n\nYour previous answer was:\n{prev}\n\nChecking the built geometry found these problems:\n- {}\n\nThe design has been reset to how it was before that answer. Send a corrected, COMPLETE answer (all the commands again, with the mistakes fixed).",
        problems.join("\n- ")
    )
}

/// Does this action change the document? (Those start the Copilot's undo step.)
pub fn is_mutating(action: &str) -> bool {
    !matches!(action, "chat" | "view" | "select" | "undo" | "redo")
}

fn unique_name(doc: &Document, base: &str, skip: Option<u64>) -> String {
    let base = base.trim();
    let base = if base.is_empty() { "Shape" } else { base };
    let taken = |n: &str| doc.shapes.iter().any(|s| Some(s.id) != skip && s.name.eq_ignore_ascii_case(n));
    if !taken(base) {
        return base.to_string();
    }
    (2..).map(|i| format!("{base} {i}")).find(|n| !taken(n)).unwrap()
}

/// "Name_Tag", "name-tag" and "Name Tag" all compare equal.
fn norm_name(s: &str) -> String {
    s.to_lowercase().replace(['_', '-'], " ").split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Resolve a target spec to top-level shape ids.
pub fn resolve(doc: &Document, sel: &[u64], last: &[u64], spec: &str) -> Result<Vec<u64>, String> {
    let s = spec.trim();
    let l = s.to_lowercase();
    let ids: Vec<u64> = match l.as_str() {
        "selected" | "selection" | "it" | "this" | "them" | "these" => sel.to_vec(),
        "all" | "everything" | "*" => doc.shapes.iter().map(|s| s.id).collect(),
        "last" | "previous" => last.to_vec(),
        "holes" => doc.shapes.iter().filter(|s| s.hole).map(|s| s.id).collect(),
        "solids" => doc.shapes.iter().filter(|s| !s.hole).map(|s| s.id).collect(),
        "groups" => doc.shapes.iter().filter(|s| s.is_group()).map(|s| s.id).collect(),
        _ => {
            if let Some(n) = l.strip_prefix("id:").and_then(|x| x.trim().parse::<u64>().ok()) {
                vec![n]
            } else if let Some(sh) = doc.shapes.iter().find(|x| x.name.eq_ignore_ascii_case(s) || norm_name(&x.name) == norm_name(s)) {
                vec![sh.id]
            } else if let Some((k, _)) = parse_shape(&l).filter(|_| l.ends_with('s')) {
                doc.shapes
                    .iter()
                    .filter(|x| matches!(x.kind, ShapeKind::Prim { kind, .. } if kind == k))
                    .map(|x| x.id)
                    .collect()
            } else {
                let n = norm_name(s);
                doc.shapes.iter().filter(|x| norm_name(&x.name).contains(&n)).map(|x| x.id).collect()
            }
        }
    };
    let ids: Vec<u64> = ids.into_iter().filter(|id| doc.find(*id).is_some()).collect();
    if ids.is_empty() {
        return Err(match l.as_str() {
            "selected" | "selection" | "it" | "this" | "them" | "these" => "nothing is selected".into(),
            _ => format!("no object matches \"{s}\""),
        });
    }
    Ok(ids)
}

fn targets(doc: &Document, sel: &[u64], last: &[u64], c: &Command) -> Result<Vec<u64>, String> {
    if let Some(list) = c.targets.as_ref().filter(|l| !l.is_empty()) {
        let mut out = Vec::new();
        for t in list {
            for id in resolve(doc, sel, last, t)? {
                if !out.contains(&id) {
                    out.push(id);
                }
            }
        }
        return Ok(out);
    }
    resolve(doc, sel, last, c.target.as_deref().unwrap_or("selected"))
}

fn names(doc: &Document, ids: &[u64]) -> String {
    let n: Vec<String> = ids.iter().filter_map(|id| doc.find(*id)).map(|s| format!("\"{}\"", s.name)).collect();
    if n.len() > 4 {
        format!("{} and {} more", n[..3].join(", "), n.len() - 3)
    } else {
        n.join(", ")
    }
}

fn clamp_sides(kind: PrimKind, v: f32) -> u32 {
    let (lo, hi) = kind.sides_param().map(|(_, lo, hi)| (lo, hi)).unwrap_or((3, 96));
    (v.round() as i64).clamp(lo as i64, hi as i64) as u32
}

fn clamp_ratio(kind: PrimKind, v: f32) -> f32 {
    let (lo, hi) = kind.ratio_param().map(|(_, lo, hi)| (lo, hi)).unwrap_or((0.0, 1.0));
    v.clamp(lo, hi)
}

/// Execute one command. Returns a short log line and any effect for the app.
pub fn apply(doc: &mut Document, sel: &mut Vec<u64>, last: &mut Vec<u64>, c: &Command) -> Result<(String, Effect), String> {
    let action = c.action.trim().to_lowercase();
    let r = match action.as_str() {
        "add" if c.shape.as_deref().and_then(crate::generators::GenKind::from_key).is_some() => {
            let g = crate::generators::GenKind::from_key(c.shape.as_deref().unwrap_or_default()).unwrap();
            let params = g.params_from_json(c.params.as_ref());
            let id = doc.alloc_id();
            let mut s = Shape::new_gen(id, g, params)?;
            if let Some(sz) = vec3(&c.size, f32::NAN) {
                // only explicit positive sizes stretch the part; the params already set its real size
                for k in 0..3 {
                    if sz[k].is_finite() && sz[k] > 0.0 {
                        s.size[k] = sz[k];
                    }
                }
            }
            if let Some(h) = c.hole {
                s.hole = h;
                if h {
                    s.color = HOLE_COLOR;
                }
            }
            if let Some(col) = c.color.as_deref().and_then(parse_color) {
                s.color = col;
            }
            let axis = c.axis.as_deref().filter(|a| axis_rotation(a).is_some());
            if let Some(r) = vec3(&c.rotation, 0.0) {
                s.rot = r;
            } else if let Some(r) = axis.and_then(axis_rotation) {
                s.rot = r;
            }
            if let Some(ctr) = vec3(&c.center, 0.0) {
                s.pos = pos_for_center(&s, ctr);
            } else if let Some(p) = vec3(&c.position, 0.0).or_else(|| vec3(&c.vector, 0.0)) {
                s.pos = p;
            }
            let base = c.name.clone().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| g.label().to_string());
            s.name = unique_name(doc, &base, None);
            let msg = format!("added {} \"{}\" {:.0}x{:.0}x{:.0} mm", g.key(), s.name, s.size.x, s.size.y, s.size.z);
            doc.shapes.push(s);
            *last = vec![id];
            *sel = vec![id];
            (msg, Effect::None)
        }
        "add" if c.shape.as_deref().is_some_and(|s| s.trim().eq_ignore_ascii_case("text")) || c.text.is_some() => {
            let words = c.text.clone().or_else(|| c.name.clone()).filter(|t| !t.trim().is_empty()).unwrap_or_else(|| "TEXT".into());
            let font = c
                .font
                .clone()
                .filter(|f| crate::outline::FONTS.iter().any(|(_, ff)| ff.eq_ignore_ascii_case(f)))
                .unwrap_or_else(|| crate::outline::DEFAULT_FONT.into());
            let id = doc.alloc_id();
            let mut s = Shape::new_text(id, &words, &font, 10.0, 3.0)?;
            let aspect = s.text_aspect().unwrap_or(1.0);
            if let Some(sz) = vec3(&c.size, f32::NAN) {
                let h = if sz.y.is_finite() && sz.y > 0.0 { sz.y } else { s.size.y };
                let t = if sz.z.is_finite() && sz.z > 0.0 { sz.z } else { s.size.z };
                let w = if sz.x.is_finite() && sz.x > 0.0 { sz.x } else { h * aspect };
                s.size = Vec3::new(w, h, t).max(Vec3::splat(0.1));
            }
            let hole = c.hole.unwrap_or(false);
            s.hole = hole;
            if hole {
                s.color = HOLE_COLOR;
            }
            if let Some(col) = c.color.as_deref().and_then(parse_color) {
                s.color = col;
            }
            if let Some(r) = vec3(&c.rotation, 0.0) {
                s.rot = r;
            }
            if let Some(ctr) = vec3(&c.center, 0.0) {
                s.pos = pos_for_center(&s, ctr);
            } else if let Some(p) = vec3(&c.position, 0.0).or_else(|| vec3(&c.vector, 0.0)) {
                s.pos = p;
            }
            let base = c.name.clone().filter(|n| !n.trim().is_empty() && *n != words).unwrap_or_else(|| format!("Text {words}"));
            s.name = unique_name(doc, &base, None);
            let msg = format!("added text \"{}\" {:.0}x{:.0}x{:.0} mm", words, s.size.x, s.size.y, s.size.z);
            doc.shapes.push(s);
            *last = vec![id];
            *sel = vec![id];
            (msg, Effect::None)
        }
        "add" => {
            let shape = c.shape.as_deref().unwrap_or("box");
            let (kind, preset) = parse_shape(shape).ok_or_else(|| format!("unknown shape \"{shape}\""))?;
            let d = PALETTE.iter().find(|d| d.kind == kind && !d.hole).expect("palette entry");
            let id = doc.alloc_id();
            let mut s = Shape::new_prim(id, d);
            // small models sometimes put the name in "target" and the position in "vector"
            let given_name = c.name.clone().or_else(|| c.target.clone()).filter(|n| !n.trim().is_empty());
            let hole = c.hole.unwrap_or_else(|| given_name.as_deref().is_some_and(|n| n.to_lowercase().contains("hole")));
            s.hole = hole;
            if hole {
                s.color = HOLE_COLOR;
            }
            if let Some(col) = c.color.as_deref().and_then(parse_color) {
                s.color = col;
            }
            let sides = c.sides.map(|v| clamp_sides(kind, v)).or(preset);
            if let ShapeKind::Prim { sides: ps, ratio: pr, .. } = &mut s.kind {
                if let Some(n) = sides.filter(|_| kind.sides_param().is_some()) {
                    *ps = n;
                }
                if let Some(r) = c.ratio.filter(|_| kind.ratio_param().is_some()) {
                    *pr = clamp_ratio(kind, r);
                }
            }
            s.invalidate();
            s.ensure_mesh();
            let axis = c.axis.as_deref().filter(|a| axis_rotation(a).is_some());
            if let Some(sz) = vec3(&c.size, f32::NAN) {
                // a 2-element size keeps the default height
                let z = if sz.z.is_nan() { s.size.z } else { sz.z };
                let w = Vec3::new(sz.x, sz.y, z);
                s.size = match axis {
                    Some(a) => local_size(a, w),
                    None => w,
                }
                .max(Vec3::splat(0.05));
            } else if let Some(a) = axis {
                // default-size shape laid down: keep its proportions in world axes
                s.size = local_size(a, s.size);
            }
            if let Some(r) = vec3(&c.rotation, 0.0) {
                s.rot = r;
            } else if let Some(r) = axis.and_then(axis_rotation) {
                s.rot = r;
            }
            if let Some(ctr) = vec3(&c.center, 0.0) {
                s.pos = pos_for_center(&s, ctr);
            } else if let Some(p) = vec3(&c.position, 0.0).or_else(|| vec3(&c.vector, 0.0)) {
                s.pos = p;
            }
            let base = given_name.unwrap_or_else(|| {
                let mut n = s.name.clone();
                if hole {
                    n.push_str(" Hole");
                }
                n
            });
            s.name = unique_name(doc, &base, None);
            let msg = format!(
                "added {} \"{}\" {:.0}x{:.0}x{:.0} mm",
                if hole { "hole" } else { shape_word(kind) },
                s.name,
                s.size.x,
                s.size.y,
                s.size.z
            );
            doc.shapes.push(s);
            *last = vec![id];
            *sel = vec![id];
            (msg, Effect::None)
        }
        "delete" | "remove" => {
            let ids = targets(doc, sel, last, c)?;
            let n = names(doc, &ids);
            doc.shapes.retain(|s| !ids.contains(&s.id));
            sel.retain(|id| !ids.contains(id));
            (format!("deleted {n}"), Effect::None)
        }
        "select" => {
            let ids = targets(doc, sel, last, c)?;
            let msg = format!("selected {}", names(doc, &ids));
            *sel = ids;
            (msg, Effect::None)
        }
        "move" => {
            let ids = targets(doc, sel, last, c)?;
            let v = vec3(&c.vector, 0.0).or_else(|| vec3(&c.position, 0.0)).ok_or("move needs a vector")?;
            for id in &ids {
                if let Some(s) = doc.find_mut(*id) {
                    s.pos += v;
                }
            }
            *last = ids.clone();
            (format!("moved {} by [{}]", names(doc, &ids), fmt3(v)), Effect::None)
        }
        "set_transform" | "transform" => {
            let ids = targets(doc, sel, last, c)?;
            for id in &ids {
                if let Some(s) = doc.find_mut(*id) {
                    if let Some(p) = vec3(&c.position, f32::NAN) {
                        s.pos = Vec3::new(p.x, if p.y.is_nan() { s.pos.y } else { p.y }, if p.z.is_nan() { s.pos.z } else { p.z });
                    }
                    if let Some(sz) = vec3(&c.size, f32::NAN) {
                        let keep = s.size;
                        s.size = Vec3::new(sz.x, if sz.y.is_nan() { keep.y } else { sz.y }, if sz.z.is_nan() { keep.z } else { sz.z })
                            .max(Vec3::splat(0.05));
                    }
                    if let Some(r) = vec3(&c.rotation, 0.0) {
                        s.rot = r;
                    }
                    if let Some(ctr) = vec3(&c.center, 0.0) {
                        s.pos = pos_for_center(s, ctr);
                    }
                }
            }
            *last = ids.clone();
            (format!("set the transform of {}", names(doc, &ids)), Effect::None)
        }
        "rotate" => {
            let ids = targets(doc, sel, last, c)?;
            let v = vec3(&c.vector, 0.0).or_else(|| vec3(&c.rotation, 0.0)).ok_or("rotate needs a vector of degrees")?;
            let q = euler_quat(v);
            for id in &ids {
                if let Some(s) = doc.find_mut(*id) {
                    let (mn, mx) = s.world_bbox();
                    let center = (mn + mx) * 0.5;
                    s.set_quat(q * s.quat());
                    s.pos = center + q * (s.pos - center);
                }
            }
            *last = ids.clone();
            (format!("rotated {} by [{}]°", names(doc, &ids), fmt3(v)), Effect::None)
        }
        "scale" => {
            let ids = targets(doc, sel, last, c)?;
            let f = vec3(&c.vector, 1.0).or_else(|| c.number.map(Vec3::splat)).ok_or("scale needs factors")?;
            if f.min_element() <= 0.0 {
                return Err("scale factors must be positive".into());
            }
            for id in &ids {
                if let Some(s) = doc.find_mut(*id) {
                    s.size = (s.size * f).max(Vec3::splat(0.05));
                }
            }
            *last = ids.clone();
            (format!("scaled {} by [{}]", names(doc, &ids), fmt3(f)), Effect::None)
        }
        "set_color" | "color" => {
            let ids = targets(doc, sel, last, c)?;
            let name = c.color.as_deref().ok_or("set_color needs a color")?;
            let col = parse_color(name).ok_or_else(|| format!("unknown color \"{name}\""))?;
            for id in &ids {
                if let Some(s) = doc.find_mut(*id) {
                    s.color = col;
                    s.multicolor = false;
                }
            }
            (format!("colored {} {name}", names(doc, &ids)), Effect::None)
        }
        "set_hole" | "hole" | "solid" => {
            let ids = targets(doc, sel, last, c)?;
            let hole = if action == "solid" { false } else { c.hole.unwrap_or(true) };
            for id in &ids {
                if let Some(s) = doc.find_mut(*id) {
                    s.hole = hole;
                }
            }
            (format!("made {} {}", names(doc, &ids), if hole { "a hole" } else { "solid" }), Effect::None)
        }
        "set_param" => {
            let ids = targets(doc, sel, last, c)?;
            let mut n = 0;
            for id in &ids {
                if let Some(s) = doc.find_mut(*id) {
                    if let ShapeKind::Prim { kind, sides, ratio } = &mut s.kind {
                        if let Some(v) = c.sides.filter(|_| kind.sides_param().is_some()) {
                            *sides = clamp_sides(*kind, v);
                        }
                        if let Some(v) = c.ratio.filter(|_| kind.ratio_param().is_some()) {
                            *ratio = clamp_ratio(*kind, v);
                        }
                        s.invalidate();
                        s.ensure_mesh();
                        n += 1;
                    }
                }
            }
            if n == 0 {
                return Err("set_param only works on basic shapes".into());
            }
            (format!("updated the shape of {}", names(doc, &ids)), Effect::None)
        }
        "rename" => {
            let ids = targets(doc, sel, last, c)?;
            let new = c.name.as_deref().ok_or("rename needs a name")?;
            let id = ids[0];
            let n = unique_name(doc, new, Some(id));
            let old = doc.find(id).map(|s| s.name.clone()).unwrap_or_default();
            if let Some(s) = doc.find_mut(id) {
                s.name = n.clone();
            }
            (format!("renamed \"{old}\" to \"{n}\""), Effect::None)
        }
        "duplicate" | "copy" => {
            let ids = targets(doc, sel, last, c)?;
            let count = c.number.unwrap_or(1.0).round().clamp(1.0, 100.0) as usize;
            let mut new_ids = Vec::new();
            for id in &ids {
                let Some(src) = doc.find(*id).cloned() else { continue };
                let off = vec3(&c.vector, 0.0).unwrap_or(Vec3::new(src.size.x + 5.0, 0.0, 0.0));
                for i in 1..=count {
                    let mut n = src.clone();
                    n.reassign_ids(&mut doc.next_id);
                    n.pos += off * i as f32;
                    n.name = unique_name(doc, &src.name, None);
                    new_ids.push(n.id);
                    doc.shapes.push(n);
                }
            }
            let msg = format!("made {} cop{} of {}", new_ids.len(), if new_ids.len() == 1 { "y" } else { "ies" }, names(doc, &ids));
            *last = new_ids.clone();
            *sel = new_ids;
            (msg, Effect::None)
        }
        "group" | "combine" => {
            let ids = targets(doc, sel, last, c)?;
            if ids.len() < 2 {
                return Err(format!("group needs at least two objects (got {})", names(doc, &ids)));
            }
            let n = names(doc, &ids);
            let warnings = check_parts(doc, &ids);
            let gid = doc.group(&ids).ok_or("could not group")?;
            let gname = unique_name(doc, c.name.as_deref().unwrap_or("Group"), Some(gid));
            if let Some(g) = doc.find_mut(gid) {
                g.name = gname.clone();
                if let Some(col) = c.color.as_deref().and_then(parse_color) {
                    g.color = col;
                    g.multicolor = false;
                }
            }
            *last = vec![gid];
            *sel = vec![gid];
            let effect = if warnings.is_empty() { Effect::None } else { Effect::Warnings(warnings) };
            (format!("grouped {n} into \"{gname}\""), effect)
        }
        "ungroup" => {
            let ids = targets(doc, sel, last, c)?;
            let mut out = Vec::new();
            for id in ids {
                out.extend(doc.ungroup(id));
            }
            let msg = format!("ungrouped into {}", names(doc, &out));
            *last = out.clone();
            *sel = out;
            (msg, Effect::None)
        }
        "mirror" | "flip" => {
            let ids = targets(doc, sel, last, c)?;
            let axis = match c.axis.as_deref().unwrap_or("x").to_lowercase().as_str() {
                "y" => 1,
                "z" => 2,
                _ => 0,
            };
            for id in &ids {
                if let Some(s) = doc.find_mut(*id) {
                    s.mirror[axis] = !s.mirror[axis];
                }
            }
            (format!("mirrored {} along {}", names(doc, &ids), ["X", "Y", "Z"][axis]), Effect::None)
        }
        "align" => {
            let ids = targets(doc, sel, last, c)?;
            let axis = match c.axis.as_deref().unwrap_or("x").to_lowercase().as_str() {
                "y" => 1,
                "z" => 2,
                _ => 0,
            };
            let mode = match c.mode.as_deref().unwrap_or("center") {
                "min" => 0,
                "max" => 2,
                _ => 1,
            };
            let boxes: Vec<(u64, (Vec3, Vec3))> = ids.iter().filter_map(|id| doc.find(*id).map(|s| (*id, s.world_bbox()))).collect();
            let mn = boxes.iter().map(|(_, b)| b.0[axis]).fold(f32::INFINITY, f32::min);
            let mx = boxes.iter().map(|(_, b)| b.1[axis]).fold(f32::NEG_INFINITY, f32::max);
            let target = [mn, (mn + mx) * 0.5, mx][mode];
            for (id, (bmn, bmx)) in boxes {
                let cur = [bmn[axis], (bmn[axis] + bmx[axis]) * 0.5, bmx[axis]][mode];
                if let Some(s) = doc.find_mut(id) {
                    s.pos[axis] += target - cur;
                }
            }
            (format!("aligned {} on {}", names(doc, &ids), ["X", "Y", "Z"][axis]), Effect::None)
        }
        "drop" => {
            let ids = targets(doc, sel, last, c)?;
            for id in &ids {
                if let Some(s) = doc.find_mut(*id) {
                    let (mn, _) = s.world_bbox();
                    s.pos.z -= mn.z;
                }
            }
            (format!("dropped {} onto the workplane", names(doc, &ids)), Effect::None)
        }
        "clear_scene" | "clear" => {
            let n = doc.shapes.len();
            doc.shapes.clear();
            sel.clear();
            last.clear();
            (format!("cleared {n} objects"), Effect::None)
        }
        "view" => {
            let v = c.view.clone().or_else(|| c.target.clone()).unwrap_or_else(|| "fit".into());
            (format!("view: {v}"), Effect::View(v.to_lowercase()))
        }
        "undo" => ("undo".into(), Effect::Undo),
        "redo" => ("redo".into(), Effect::Redo),
        "chat" => (String::new(), Effect::None),
        other => return Err(format!("unknown action \"{other}\"")),
    };
    doc.ensure_meshes();
    Ok(r)
}

/// Is this a question about the 3D printer's live status ("how's my print going?")? Those are
/// answered from the printer connection, without a model.
pub fn asks_printer_status(text: &str) -> bool {
    let t = text.trim().trim_end_matches(['?', '.', '!']).to_ascii_lowercase().replace('\u{2019}', "'");
    const PHRASES: [&str; 12] = [
        "printer status",
        "print status",
        "print progress",
        "how is my print",
        "how's my print",
        "hows my print",
        "how is the print",
        "how's the print",
        "is my print done",
        "is the print done",
        "is my print finished",
        "is the print finished",
    ];
    if PHRASES.iter().any(|p| t.contains(p)) {
        return true;
    }
    t.contains("printer") && ["doing", "status", "progress", "time left", "temperature", "how long"].iter().any(|w| t.contains(w))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(doc: &mut Document, json: &str) -> Vec<Result<String, String>> {
        let (_, cmds) = parse_ai_content(json).unwrap();
        let (mut sel, mut last) = (vec![], vec![]);
        cmds.iter().map(|c| apply(doc, &mut sel, &mut last, c).map(|r| r.0)).collect()
    }

    #[test]
    fn few_shot_plate_with_hole_builds_a_group() {
        let mut doc = Document::default();
        let logs = run(&mut doc, EXAMPLE_ANSWER);
        assert!(logs.iter().all(|l| l.is_ok()), "{logs:?}");
        assert_eq!(doc.shapes.len(), 1);
        let g = &doc.shapes[0];
        assert_eq!(g.name, "Plate");
        assert!(g.is_group() && !g.hole);
        let vol = g.mesh().transformed(g.matrix()).volume();
        let expect = 40.0 * 40.0 * 4.0 - std::f32::consts::PI * 25.0 * 4.0;
        assert!((vol - expect).abs() / expect < 0.02, "vol {vol} vs {expect}");
    }

    #[test]
    fn stream_parser_yields_commands_as_they_complete() {
        let full = EXAMPLE_ANSWER;
        let mut p = StreamParser::default();
        let mut got = vec![];
        for ch in full.as_bytes().chunks(7) {
            got.extend(p.push(std::str::from_utf8(ch).unwrap()));
            if got.len() == 1 {
                assert!(p.reply_so_far().starts_with("Made a 40 mm plate"));
            }
        }
        assert_eq!(got.len(), 3);
        assert_eq!(got[2].action, "group");
        assert_eq!(got[2].targets.as_ref().unwrap().len(), 2);
    }

    #[test]
    fn lenient_parsing() {
        let (r, c) = parse_ai_content("<think>hmm</think>```json\n{\"reply\":\"ok\",\"commands\":[{\"action\":\"add\",\"shape\":\"ball\",\"size\":15}]}\n```").unwrap();
        assert_eq!(r, "ok");
        let mut doc = Document::default();
        let (mut s, mut l) = (vec![], vec![]);
        apply(&mut doc, &mut s, &mut l, &c[0]).unwrap();
        assert_eq!(doc.shapes[0].size, Vec3::splat(15.0));
        assert!(parse_ai_content("sorry I can't").is_err());
    }

    #[test]
    fn targets_by_name_kind_and_selection() {
        let mut doc = Document::default();
        run(&mut doc, r##"{"commands":[{"action":"add","shape":"cylinder","name":"Peg"},{"action":"add","shape":"cylinder","name":"Peg"},{"action":"add","shape":"box","name":"Base","color":"#ff0000"}]}"##);
        assert_eq!(doc.shapes[1].name, "Peg 2");
        assert_eq!(resolve(&doc, &[], &[], "cylinders").unwrap().len(), 2);
        assert_eq!(resolve(&doc, &[], &[], "peg").unwrap().len(), 1);
        assert!(resolve(&doc, &[], &[], "selected").is_err());
        assert_eq!(doc.shapes[2].color, [1.0, 0.0, 0.0]);
        let logs = run(&mut doc, r#"{"commands":[{"action":"duplicate","target":"Base","number":3,"vector":[25,0,0]},{"action":"align","targets":["cylinders"],"axis":"x","mode":"min"},{"action":"group","target":"nothing"}]}"#);
        assert!(logs[0].is_ok() && logs[1].is_ok() && logs[2].is_err(), "{logs:?}");
        assert_eq!(doc.shapes.len(), 6);
        assert_eq!(doc.shapes.last().unwrap().pos.x, 75.0);
    }

    #[test]
    fn tolerates_small_model_habits() {
        // what qwen3:4b actually produced in a live run
        let mut doc = Document::default();
        let logs = run(&mut doc, r#"{"reply":"ok","commands":[
            {"action":"add","target":"name_tag","shape":"box","size":[60,30,3],"vector":[0,0,0]},
            {"action":"add","target":"keyring_hole","shape":"cylinder","size":[5,5,6],"vector":[-24,0,-1]},
            {"action":"group","targets":["name_tag","keyring_hole"]}]}"#);
        assert!(logs.iter().all(|l| l.is_ok()), "{logs:?}");
        assert_eq!(doc.shapes.len(), 1);
        let g = &doc.shapes[0];
        let vol = g.mesh().transformed(g.matrix()).volume();
        assert!(vol < 60.0 * 30.0 * 3.0 - 40.0, "hole was not cut: {vol}");
        assert_eq!(resolve(&doc, &[], &[], "group").unwrap().len(), 1);
    }

    fn group_warnings(json: &str) -> (Document, Vec<String>) {
        let (_, cmds) = parse_ai_content(json).unwrap();
        let mut doc = Document::default();
        let (mut sel, mut last) = (vec![], vec![]);
        let mut warnings = vec![];
        for c in &cmds {
            if let (_, Effect::Warnings(w)) = apply(&mut doc, &mut sel, &mut last, c).unwrap() {
                warnings.extend(w);
            }
        }
        (doc, warnings)
    }

    #[test]
    fn checks_catch_real_robot_arm_mistakes() {
        // shoulder bracket: uprights float 22 mm above the base, pivot hole points up through empty space
        let (_, w) = group_warnings(r#"{"commands":[
            {"action":"add","shape":"box","name":"Base Plate","position":[0,0,0],"size":[60,40,6]},
            {"action":"add","shape":"box","name":"Left Upright","position":[-27,0,28],"size":[6,40,50]},
            {"action":"add","shape":"box","name":"Right Upright","position":[27,0,28],"size":[6,40,50]},
            {"action":"add","shape":"cylinder","name":"Pivot Hole","position":[0,0,46],"size":[8,8,10],"hole":true},
            {"action":"group","targets":["Base Plate","Left Upright","Right Upright","Pivot Hole"]}]}"#);
        assert!(w.iter().filter(|x| x.contains("doesn't touch")).count() == 3, "{w:?}");
        assert!(w.iter().any(|x| x.contains("Pivot Hole") && x.contains("cuts nothing")), "{w:?}");
        // gripper finger: grooves buried inside the finger
        let (_, w) = group_warnings(r#"{"commands":[
            {"action":"add","shape":"box","name":"Finger Body","position":[0,0,0],"size":[60,12,6]},
            {"action":"add","shape":"box","name":"Groove 1","position":[15,0,2.5],"size":[12,12,1],"hole":true},
            {"action":"group","targets":["Finger Body","Groove 1"]}]}"#);
        assert!(w.iter().any(|x| x.contains("Groove 1") && x.contains("buried")), "{w:?}");
        // a pivot hole laid along X inside a flat finger gets a hint to run it along Z
        let (_, w) = group_warnings(r#"{"commands":[
            {"action":"add","shape":"box","name":"Finger Body","position":[0,0,0],"size":[60,12,6]},
            {"action":"add","shape":"cylinder","name":"Pivot Hole","axis":"x","center":[-24,0,3],"size":[12,4,4],"hole":true},
            {"action":"group","targets":["Finger Body","Pivot Hole"]}]}"#);
        assert!(w.iter().any(|x| x.contains("thinnest along Z") && x.contains("no axis field")), "{w:?}");
        // base: mounting holes outside the 100 mm disc
        let (_, w) = group_warnings(r#"{"commands":[
            {"action":"add","shape":"cylinder","name":"Base Plate","position":[0,0,0],"size":[100,100,10]},
            {"action":"add","shape":"cylinder","name":"Mount Hole 1","position":[40,40,-1],"size":[5,5,12],"hole":true},
            {"action":"add","shape":"cylinder","name":"Mount Hole 2","position":[28.28,-28.28,-1],"size":[5,5,12],"hole":true},
            {"action":"group","targets":["Base Plate","Mount Hole 1","Mount Hole 2"]}]}"#);
        assert_eq!(w.iter().filter(|x| x.starts_with("hole")).count(), 1, "{w:?}");
        assert!(w[0].contains("Mount Hole 1"));
        assert!(w.last().unwrap().contains("the solid parts are"), "{w:?}");
        // the servo mount Haiku got right raises nothing
        let (doc, w) = group_warnings(r#"{"commands":[
            {"action":"add","shape":"box","name":"Servo Plate","position":[0,0,0],"size":[56,30,4]},
            {"action":"add","shape":"box","name":"Servo Cutout","position":[0,0,-1],"size":[41,20.5,6],"hole":true},
            {"action":"add","shape":"cylinder","name":"Screw Hole 1","position":[-24.5,-5,-1],"size":[3,3,6],"hole":true},
            {"action":"group","targets":["Servo Plate","Servo Cutout","Screw Hole 1"]}]}"#);
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(doc.shapes.len(), 1);
    }

    #[test]
    fn generator_shapes_from_ai() {
        let mut doc = Document::default();
        let (mut sel, mut last) = (vec![], vec![]);
        let c: Command = serde_json::from_value(json!({"action":"add","shape":"gear","params":{"teeth":30,"module":1},"name":"Drive gear","position":[10,0,0]})).unwrap();
        let (msg, _) = apply(&mut doc, &mut sel, &mut last, &c).unwrap();
        assert!(msg.contains("gear"), "{msg}");
        let s = &doc.shapes[0];
        assert_eq!(s.name, "Drive gear");
        assert!((s.size.x - 32.0).abs() < 0.5, "outside diameter {}", s.size.x);
        assert!(describe_scene(&doc, &[]).contains("teeth=30"));
        let c: Command = serde_json::from_value(json!({"action":"add","shape":"countersunk hole","center":[0,0,5]})).unwrap();
        apply(&mut doc, &mut sel, &mut last, &c).unwrap();
        assert!(doc.shapes[1].hole);
        assert!(system_prompt("").contains("box_with_lid"));
    }

    #[test]
    fn text_shape_from_ai() {
        let mut doc = Document::default();
        let (mut sel, mut last) = (vec![], vec![]);
        let c: Command = serde_json::from_value(json!({"action":"add","shape":"text","text":"HI","size":[0,12,2],"position":[5,0,0]})).unwrap();
        let (msg, _) = apply(&mut doc, &mut sel, &mut last, &c).unwrap();
        assert!(msg.contains("HI"), "{msg}");
        let s = &doc.shapes[0];
        assert!(matches!(&s.kind, ShapeKind::Text { text, .. } if text == "HI"));
        assert!((s.size.y - 12.0).abs() < 1e-3 && (s.size.z - 2.0).abs() < 1e-3);
        assert!(s.size.x > 5.0 && s.size.x < 40.0, "auto width {}", s.size.x);
        assert!(describe_scene(&doc, &[]).contains("HI"));
    }

    #[test]
    fn axis_and_center_place_horizontal_holes() {
        // a correct clevis: uprights on the 60 mm edges, pivot hole along Y through both
        let (doc, w) = group_warnings(r#"{"commands":[
            {"action":"add","shape":"box","name":"Base","position":[0,0,0],"size":[60,40,6]},
            {"action":"add","shape":"box","name":"Front","position":[0,-17,6],"size":[60,6,50]},
            {"action":"add","shape":"box","name":"Back","position":[0,17,6],"size":[60,6,50]},
            {"action":"add","shape":"cylinder","name":"Pivot","axis":"y","center":[0,0,46],"size":[8,50,8],"hole":true},
            {"action":"group","targets":["Base","Front","Back","Pivot"]}]}"#);
        assert!(w.is_empty(), "{w:?}");
        let g = &doc.shapes[0];
        let (mn, mx) = g.world_bbox();
        assert!((mn - Vec3::new(-30.0, -20.0, 0.0)).length() < 0.01 && (mx - Vec3::new(30.0, 20.0, 56.0)).length() < 0.01, "{mn} {mx}");
        let vol = g.mesh().transformed(g.matrix()).volume();
        let expect = 60.0 * 40.0 * 6.0 + 2.0 * 60.0 * 6.0 * 50.0 - 2.0 * std::f32::consts::PI * 16.0 * 6.0;
        assert!((vol - expect).abs() / expect < 0.01, "{vol} vs {expect}");
        // axis x: size stays in world axes and center is the middle
        let (doc, _) = group_warnings(r#"{"commands":[{"action":"add","shape":"cylinder","name":"Axle","axis":"x","center":[10,0,20],"size":[70,8,8]}]}"#);
        let (mn, mx) = doc.shapes[0].world_bbox();
        assert!((mn - Vec3::new(-25.0, -4.0, 16.0)).length() < 0.05 && (mx - Vec3::new(45.0, 4.0, 24.0)).length() < 0.05, "{mn} {mx}");
    }

    #[test]
    fn instant_commands() {
        assert_eq!(parse_simple("Undo").unwrap()[0].action, "undo");
        let c = &parse_simple("add a red 30mm box").unwrap()[0];
        assert_eq!((c.shape.as_deref(), c.color.as_deref(), c.size.clone()), (Some("box"), Some("red"), Some(json!(30.0))));
        let c = &parse_simple("add a hexagon").unwrap()[0];
        assert_eq!((c.shape.as_deref(), c.sides), (Some("polygon"), Some(6.0)));
        assert!(parse_simple("add a cylinder hole").unwrap()[0].hole == Some(true));
        assert!(parse_simple("add a box on top of the cylinder").is_none());
        assert!(parse_simple("make a phone stand").is_none());
        assert_eq!(parse_simple("top view").unwrap()[0].view.as_deref(), Some("top"));
    }

    #[test]
    fn colors() {
        assert_eq!(parse_color("#fff"), Some([1.0, 1.0, 1.0]));
        assert!(parse_color("light blue").is_some());
        assert_eq!(parse_color("dark_green"), parse_color("dark green"));
        assert!(parse_color("plaid").is_none());
    }

    #[test]
    fn printer_questions_are_not_design_commands() {
        for q in ["How's my print going?", "printer status", "what is the printer doing", "Is the print done yet?", "how long left on the printer"] {
            assert!(asks_printer_status(q), "{q}");
        }
        for q in ["make a print-in-place hinge", "add a box for the printer", "check the print", "print check"] {
            assert!(!asks_printer_status(q), "{q}");
        }
    }
}
