//! Local MCP (Model Context Protocol) server so external AI agents (Claude Code, Claude
//! Desktop, Cursor, VS Code...) can design in the running app. Streamable-HTTP transport,
//! JSON responses only, bound to 127.0.0.1. Each tool call is handed to the UI thread
//! through a channel and answered when the app has carried it out.

use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

pub const DEFAULT_PORT: u16 = 47801;
pub const PROTOCOL_VERSION: &str = "2025-06-18";
const CALL_TIMEOUT: Duration = Duration::from_secs(600);

/// One piece of a tool result.
#[derive(Clone, Debug, PartialEq)]
pub enum Content {
    Text(String),
    /// Base64 PNG.
    Png(String),
}

pub type ToolResult = Result<Vec<Content>, String>;

/// A tool call waiting for the app.
pub struct Call {
    pub tool: String,
    pub args: Value,
    pub reply: Sender<ToolResult>,
}

pub fn tools() -> Value {
    json!([
        {
            "name": "get_scene",
            "description": "Describe the current TinkerRust 3D design: every object with its name, kind, position (centre of its bottom face, mm), size, rotation, colour and whether it is a hole. Z is up; the workplane is z = 0.",
            "inputSchema": {"type": "object", "properties": {}}
        },
        {
            "name": "run_commands",
            "description": "Edit the design with the TinkerRust command language (the same JSON the built-in Copilot uses). All commands of one call are a single undo step. Examples: {\"action\":\"add\",\"shape\":\"box\",\"name\":\"Plate\",\"size\":[40,40,4],\"position\":[0,0,0]}, {\"action\":\"add\",\"shape\":\"cylinder\",\"name\":\"Hole\",\"hole\":true,\"size\":[10,10,6],\"position\":[0,0,-1]}, {\"action\":\"group\",\"targets\":[\"Plate\",\"Hole\"],\"name\":\"Plate with hole\"}. Shapes: box, cylinder, sphere, cone, pyramid, roof, wedge, half_sphere, torus, tube, polygon, star, text (with \"text\"), and generators gear, bolt, nut, spring, hinge, box_with_lid, honeycomb, rounded_box, countersink, insert_boss, nut_pocket, teardrop_hole, snap_fit (with \"params\"). Other actions: delete, select, move (vector), set_transform, rotate, scale, set_color, set_hole, set_param, rename, duplicate, ungroup, mirror, align, drop, clear_scene, undo, redo. Holes only cut once grouped with the solid. Returns a log line per command plus geometry warnings.",
            "inputSchema": {
                "type": "object",
                "properties": {"commands": {"type": "array", "items": {"type": "object"}, "description": "Commands, each with an \"action\""}},
                "required": ["commands"]
            }
        },
        {
            "name": "check_scene",
            "description": "Printability check of the design for the chosen printer and material: surface cracks, overhangs needing support, walls too thin for the nozzle, fit on the bed, floating or sunken parts, snap-fit hooks that would crack.",
            "inputSchema": {"type": "object", "properties": {}}
        },
        {
            "name": "ask_copilot",
            "description": "Ask the app's own AI Copilot (the model chosen in the app) to make a change in plain words, e.g. \"add four 3 mm mounting holes in the corners\". Waits for it to finish and returns its answer and what it changed.",
            "inputSchema": {"type": "object", "properties": {"prompt": {"type": "string"}}, "required": ["prompt"]}
        },
        {
            "name": "render_image",
            "description": "A PNG picture of the 3D view as the user sees it now. Optionally set the view first: home, top, front, right or fit.",
            "inputSchema": {"type": "object", "properties": {"view": {"type": "string", "enum": ["home", "top", "front", "right", "fit"]}}}
        },
        {
            "name": "export_stl",
            "description": "Export the printable objects (holes cut, seams repaired) as a binary STL file. Returns the file path and triangle count.",
            "inputSchema": {"type": "object", "properties": {"path": {"type": "string", "description": "Where to write the .stl (default: Documents\\\\TinkerRust\\\\<name>.stl)"}}}
        },
        {
            "name": "printer_status",
            "description": "The 3D printer's live status (read-only): state, file, progress, layer, time left, nozzle/bed/chamber temperatures. Needs the printer connection turned on in TinkerRust's Printer window.",
            "inputSchema": {"type": "object", "properties": {}}
        }
    ])
}

fn rpc_result(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn rpc_error(id: &Value, code: i64, msg: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": msg}})
}

fn content_json(c: &[Content]) -> Value {
    Value::Array(
        c.iter()
            .map(|c| match c {
                Content::Text(t) => json!({"type": "text", "text": t}),
                Content::Png(b) => json!({"type": "image", "data": b, "mimeType": "image/png"}),
            })
            .collect(),
    )
}

/// Answer one JSON-RPC message; `None` for notifications. `call` runs a tool.
pub fn handle_rpc(msg: &Value, call: &dyn Fn(&str, Value) -> ToolResult) -> Option<Value> {
    let id = msg.get("id")?.clone();
    let method = msg["method"].as_str().unwrap_or("");
    Some(match method {
        "initialize" => {
            let asked = msg["params"]["protocolVersion"].as_str().unwrap_or(PROTOCOL_VERSION);
            rpc_result(
                &id,
                json!({
                    "protocolVersion": asked,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": "tinkerrust", "title": "TinkerRust 3D", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": "Design 3D-printable parts in the running TinkerRust 3D app. Call get_scene first, edit with run_commands (mm, Z up, position = centre of the bottom face), group holes with solids, then check_scene and render_image to verify."
                }),
            )
        }
        "ping" => rpc_result(&id, json!({})),
        "tools/list" => rpc_result(&id, json!({"tools": tools()})),
        "tools/call" => {
            let name = msg["params"]["name"].as_str().unwrap_or("");
            if !tools().as_array().is_some_and(|t| t.iter().any(|t| t["name"] == name)) {
                return Some(rpc_error(&id, -32602, &format!("unknown tool: {name}")));
            }
            let args = msg["params"].get("arguments").cloned().unwrap_or(json!({}));
            match call(name, args) {
                Ok(c) => rpc_result(&id, json!({"content": content_json(&c), "isError": false})),
                Err(e) => rpc_result(&id, json!({"content": [{"type": "text", "text": e}], "isError": true})),
            }
        }
        _ => rpc_error(&id, -32601, &format!("method not found: {method}")),
    })
}

/// Requests from web pages are refused (DNS-rebinding protection); local agents send no Origin.
pub fn origin_allowed(origin: Option<&str>) -> bool {
    match origin {
        None => true,
        Some(o) => {
            let host = o.split("://").nth(1).unwrap_or(o).split(['/', ':']).next().unwrap_or("");
            matches!(host, "localhost" | "127.0.0.1" | "[::1]")
        }
    }
}

/// A running server; dropping it stops the thread.
pub struct Server {
    pub port: u16,
    stop: Arc<AtomicBool>,
    pub calls: Receiver<Call>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Server {
    /// Listen on 127.0.0.1:`port` (0 = any free port). `wake` is called when a call arrives.
    pub fn start(port: u16, wake: impl Fn() + Send + 'static) -> Result<Server, String> {
        let http = tiny_http::Server::http(("127.0.0.1", port)).map_err(|e| format!("can't listen on port {port}: {e}"))?;
        let port = http.server_addr().to_ip().map(|a| a.port()).unwrap_or(port);
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel::<Call>();
        let stop2 = stop.clone();
        std::thread::Builder::new()
            .name("mcp".into())
            .spawn(move || {
                while !stop2.load(Ordering::Relaxed) {
                    let Ok(Some(mut rq)) = http.recv_timeout(Duration::from_millis(250)) else { continue };
                    let origin = rq.headers().iter().find(|h| h.field.equiv("Origin")).map(|h| h.value.to_string());
                    let json_type = tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap();
                    if !origin_allowed(origin.as_deref()) {
                        let _ = rq.respond(tiny_http::Response::from_string("forbidden origin").with_status_code(403));
                        continue;
                    }
                    if *rq.method() != tiny_http::Method::Post {
                        // no server-initiated stream
                        let _ = rq.respond(tiny_http::Response::from_string("use POST").with_status_code(405));
                        continue;
                    }
                    let mut body = String::new();
                    if std::io::Read::read_to_string(rq.as_reader(), &mut body).is_err() {
                        let _ = rq.respond(tiny_http::Response::from_string("bad body").with_status_code(400));
                        continue;
                    }
                    let Ok(msg) = serde_json::from_str::<Value>(&body) else {
                        let r = rpc_error(&Value::Null, -32700, "parse error");
                        let _ = rq.respond(tiny_http::Response::from_string(r.to_string()).with_header(json_type));
                        continue;
                    };
                    let call = |tool: &str, args: Value| -> ToolResult {
                        let (rtx, rrx) = channel();
                        tx.send(Call { tool: tool.into(), args, reply: rtx }).map_err(|_| "the app is closing".to_string())?;
                        wake();
                        rrx.recv_timeout(CALL_TIMEOUT).map_err(|_| "the app didn't answer in time".to_string())?
                    };
                    let out = if let Some(batch) = msg.as_array() {
                        let r: Vec<Value> = batch.iter().filter_map(|m| handle_rpc(m, &call)).collect();
                        (!r.is_empty()).then(|| Value::Array(r))
                    } else {
                        handle_rpc(&msg, &call)
                    };
                    let _ = match out {
                        Some(v) => rq.respond(tiny_http::Response::from_string(v.to_string()).with_header(json_type)),
                        None => rq.respond(tiny_http::Response::empty(202)),
                    };
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Server { port, stop, calls: rx })
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/mcp", self.port)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_basics() {
        let call = |name: &str, args: Value| -> ToolResult {
            match name {
                "get_scene" => Ok(vec![Content::Text("2 objects".into())]),
                "run_commands" if args["commands"].is_array() => Ok(vec![Content::Text("ok".into()), Content::Png("AAAA".into())]),
                _ => Err("bad".into()),
            }
        };
        let init = handle_rpc(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}), &call).unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert!(init["result"]["capabilities"]["tools"].is_object());
        assert!(handle_rpc(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}), &call).is_none());
        let list = handle_rpc(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}), &call).unwrap();
        let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["get_scene", "run_commands", "check_scene", "ask_copilot", "render_image", "export_stl", "printer_status"]);
        let r = handle_rpc(&json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"run_commands","arguments":{"commands":[]}}}), &call).unwrap();
        assert_eq!(r["result"]["content"][1]["type"], "image");
        assert_eq!(r["result"]["isError"], false);
        let r = handle_rpc(&json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"run_commands","arguments":{}}}), &call).unwrap();
        assert_eq!(r["result"]["isError"], true);
        let r = handle_rpc(&json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"rm_rf"}}), &call).unwrap();
        assert_eq!(r["error"]["code"], -32602);
        let r = handle_rpc(&json!({"jsonrpc":"2.0","id":6,"method":"resources/list"}), &call).unwrap();
        assert_eq!(r["error"]["code"], -32601);
    }

    #[test]
    fn origins() {
        assert!(origin_allowed(None));
        assert!(origin_allowed(Some("http://localhost:3000")));
        assert!(origin_allowed(Some("http://127.0.0.1")));
        assert!(!origin_allowed(Some("https://evil.example")));
        assert!(!origin_allowed(Some("http://localhost.evil.example")));
    }

    #[test]
    fn serves_over_http() {
        let mut srv = Server::start(0, || {}).unwrap();
        let url = srv.url();
        // stand-in for the app: answer calls on another thread
        let calls = std::mem::replace(&mut srv.calls, channel().1);
        std::thread::spawn(move || {
            for c in calls {
                let _ = c.reply.send(Ok(vec![Content::Text(format!("{} called", c.tool))]));
            }
        });
        let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).build().into();
        let mut r = agent.post(&url).send_json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"get_scene"}})).unwrap();
        let v: Value = r.body_mut().read_json().unwrap();
        assert_eq!(v["result"]["content"][0]["text"], "get_scene called");
        let r = agent.post(&url).send_json(&json!({"jsonrpc":"2.0","method":"notifications/initialized"})).unwrap();
        assert_eq!(r.status().as_u16(), 202);
        let r = agent.post(&url).header("Origin", "https://evil.example").send_json(&json!({"jsonrpc":"2.0","id":2,"method":"ping"})).unwrap();
        assert_eq!(r.status().as_u16(), 403);
        let r = agent.get(&url).call().unwrap();
        assert_eq!(r.status().as_u16(), 405);
        drop(srv);
    }
}
