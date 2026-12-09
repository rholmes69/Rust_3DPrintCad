//! App side of the MCP server: carry out external agents' tool calls on the UI thread,
//! show them in the Copilot chat, and the settings section that turns the server on.

use super::*;
use crate::copilot::{self as cp, Command, Effect};
use crate::mcp::{self, Call, Content, ToolResult};
use std::sync::mpsc::Sender;
use std::time::Instant;

#[derive(Default)]
pub struct McpState {
    server: Option<mcp::Server>,
    error: Option<String>,
    /// An ask_copilot call waiting for the Copilot to finish (and the chat length before it).
    ask: Option<(Sender<ToolResult>, Instant)>,
    /// A render_image call waiting for the screenshot.
    pub shot: Option<(Sender<ToolResult>, Instant)>,
    calls: usize,
}

fn text(s: impl Into<String>) -> ToolResult {
    Ok(vec![Content::Text(s.into())])
}

impl App {
    /// Start or stop the server to match the settings.
    pub(super) fn mcp_sync(&mut self, ctx: &egui::Context) {
        let want = self.copilot.settings.mcp_enabled;
        let port = self.copilot.settings.mcp_port;
        if want && self.mcp.server.as_ref().is_some_and(|s| s.port != port) {
            self.mcp.server = None;
        }
        if want && self.mcp.server.is_none() && self.mcp.error.is_none() {
            let c = ctx.clone();
            match mcp::Server::start(port, move || c.request_repaint()) {
                Ok(s) => self.mcp.server = Some(s),
                Err(e) => self.mcp.error = Some(e),
            }
        }
        if !want {
            self.mcp.server = None;
            self.mcp.error = None;
        }
    }

    pub(super) fn mcp_poll(&mut self, ctx: &egui::Context) {
        if let Some((_, t)) = &self.mcp.ask {
            if !self.copilot.busy {
                let (tx, _) = self.mcp.ask.take().unwrap();
                let _ = tx.send(text(self.copilot_last_answer()));
            } else if t.elapsed().as_secs() > 590 {
                let (tx, _) = self.mcp.ask.take().unwrap();
                let _ = tx.send(Err("the Copilot is still working; check get_scene later".into()));
            }
        }
        if self.mcp.shot.as_ref().is_some_and(|(_, t)| t.elapsed().as_secs() > 15) {
            let (tx, _) = self.mcp.shot.take().unwrap();
            let _ = tx.send(Err("no picture: is the TinkerRust window minimised?".into()));
        }
        let calls: Vec<Call> = match &self.mcp.server {
            Some(s) => s.calls.try_iter().collect(),
            None => return,
        };
        for c in calls {
            self.mcp.calls += 1;
            self.mcp_call(ctx, c);
        }
    }

    fn mcp_call(&mut self, ctx: &egui::Context, c: Call) {
        let reply = c.reply;
        match c.tool.as_str() {
            "get_scene" => {
                self.doc.ensure_meshes();
                let _ = reply.send(text(cp::describe_scene(&self.doc, &self.sel)));
            }
            "run_commands" => {
                let list = c.args["commands"].as_array().cloned().unwrap_or_default();
                if list.is_empty() {
                    let _ = reply.send(Err("\"commands\" must be a non-empty array".into()));
                    return;
                }
                self.checkpoint();
                let mut last = Vec::new();
                let mut log = Vec::new();
                let mut failed = 0;
                for v in list {
                    let cmd: Command = match serde_json::from_value(v.clone()) {
                        Ok(c) => c,
                        Err(e) => {
                            failed += 1;
                            log.push(format!("skipped {v}: {e}"));
                            continue;
                        }
                    };
                    match cp::apply(&mut self.doc, &mut self.sel, &mut last, &cmd) {
                        Ok((line, effect)) => {
                            log.push(line);
                            match effect {
                                Effect::View(v) => self.apply_view(&v),
                                Effect::Undo => self.undo(),
                                Effect::Redo => self.redo(),
                                Effect::Warnings(w) => log.extend(w.into_iter().map(|w| format!("warning: {w}"))),
                                Effect::None => {}
                            }
                        }
                        Err(e) => {
                            failed += 1;
                            log.push(format!("error: {e}"));
                        }
                    }
                }
                self.doc.ensure_meshes();
                self.dirty = true;
                self.copilot_note(format!("Agent: an external AI agent ran {} command(s) (one undo step)", log.len()), log.clone());
                let mut out = log.join("\n");
                if failed > 0 {
                    out.push_str(&format!("\n{failed} command(s) failed"));
                }
                let _ = reply.send(text(out));
            }
            "check_scene" => {
                self.run_print_check();
                let lines = self.print.check.as_ref().map(|c| c.lines.clone()).unwrap_or_default();
                let out: Vec<String> = lines.iter().map(|(ok, l)| format!("{} {l}", if *ok { "OK" } else { "PROBLEM:" })).collect();
                let _ = reply.send(text(out.join("\n")));
            }
            "ask_copilot" => {
                let prompt = c.args["prompt"].as_str().unwrap_or("").trim().to_string();
                if prompt.is_empty() {
                    let _ = reply.send(Err("\"prompt\" is required".into()));
                } else if self.copilot.busy || self.mcp.ask.is_some() {
                    let _ = reply.send(Err("the Copilot is busy with another request; try again shortly".into()));
                } else {
                    self.copilot.focus();
                    self.copilot_send(prompt);
                    self.mcp.ask = Some((reply, Instant::now()));
                }
            }
            "render_image" => {
                if let Some(v) = c.args["view"].as_str() {
                    self.apply_view(v);
                }
                if self.mcp.shot.is_some() {
                    let _ = reply.send(Err("another picture is being taken".into()));
                    return;
                }
                self.mcp.shot = Some((reply, Instant::now()));
                self.request_mcp_shot(ctx);
            }
            "printer_status" => {
                let _ = reply.send(text(crate::sdcp::status_report(true)));
            }
            "export_stl" => {
                self.doc.ensure_meshes();
                let stem = self.path.as_ref().and_then(|p| p.file_stem()).map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "design".into());
                let mut path = match c.args["path"].as_str().filter(|p| !p.trim().is_empty()) {
                    Some(p) => PathBuf::from(p.trim()),
                    None => dirs::document_dir().unwrap_or_else(std::env::temp_dir).join("TinkerRust").join(format!("{stem}.stl")),
                };
                if path.extension().is_none_or(|e| !e.eq_ignore_ascii_case("stl")) {
                    path.set_extension("stl");
                }
                let (tris, _) = self.repaired_export_tris();
                if tris.is_empty() {
                    let _ = reply.send(Err("nothing to export: no visible solid objects".into()));
                    return;
                }
                if let Some(d) = path.parent() {
                    let _ = std::fs::create_dir_all(d);
                }
                let r = io::export_stl(&path, &tris).map(|_| vec![Content::Text(format!("Wrote {} triangles to {}", tris.len(), path.display()))]);
                if r.is_ok() {
                    self.copilot_note(format!("Agent: an external AI agent exported {}", path.display()), vec![]);
                }
                let _ = reply.send(r);
            }
            other => {
                let _ = reply.send(Err(format!("unknown tool {other}")));
            }
        }
    }

    pub(super) fn mcp_settings(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.strong("External AI agents (MCP)");
        let mut changed = ui
            .checkbox(&mut self.copilot.settings.mcp_enabled, "Let AI agents use TinkerRust")
            .on_hover_text("Runs a Model Context Protocol server on this computer only (127.0.0.1) so Claude Code, Claude Desktop, Cursor or VS Code agents can build in this window")
            .changed();
        ui.horizontal(|ui| {
            ui.label("Port");
            changed |= ui.add(egui::DragValue::new(&mut self.copilot.settings.mcp_port).range(1024..=65535)).changed();
        });
        if changed {
            self.mcp.error = None;
            self.copilot.save_settings();
        }
        if let Some(e) = &self.mcp.error {
            ui.colored_label(Color32::from_rgb(200, 40, 30), e);
        }
        if let Some(s) = &self.mcp.server {
            let url = s.url();
            ui.label(format!("Listening on {url} ({} calls)", self.mcp.calls));
            let cmd = format!("claude mcp add --transport http tinkerrust {url}");
            ui.horizontal(|ui| {
                ui.monospace(egui::RichText::new(&cmd).size(10.5));
                if ui.small_button("Copy").on_hover_text("Command that adds it to Claude Code").clicked() {
                    ui.ctx().copy_text(cmd.clone());
                }
            });
            ui.weak("Other clients: add an HTTP (streamable) MCP server with that URL.");
        }
    }
}
