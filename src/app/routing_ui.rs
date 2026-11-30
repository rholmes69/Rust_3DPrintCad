//! Routing and cost UI: quick-edit routing settings, OpenRouter spending with a monthly
//! budget, and the model benchmark window.

use super::*;
use crate::llm::{self, Request};
use crate::openrouter as orr;
use crate::routing::{self, dollars, BenchRow};

#[derive(Default)]
pub struct BenchState {
    pub open: bool,
    chosen: Vec<String>,
    rows: Vec<BenchRow>,
    running: bool,
    status: String,
}

impl App {
    /// Spending this month (resets when the month changes).
    pub(super) fn month_spend(&mut self) -> f64 {
        let m = routing::this_month();
        if self.copilot.settings.spend_month != m {
            self.copilot.settings.spend_month = m;
            self.copilot.settings.spend_usd = 0.0;
        }
        self.copilot.settings.spend_usd
    }

    /// True (with a chat note) if a cloud request must be refused because of the budget.
    pub(super) fn over_budget(&mut self, model: &str) -> bool {
        if !orr::is_remote(model) || self.copilot.settings.budget_usd <= 0.0 {
            return false;
        }
        let spent = self.month_spend();
        spent >= self.copilot.settings.budget_usd
    }

    /// Estimated cost of sending `chars` of prompt to a cloud model, if its price is known.
    pub(super) fn estimate(&self, model: &str, chars: usize) -> Option<f64> {
        if !orr::is_remote(model) {
            return None;
        }
        let id = orr::model_id(model);
        let m = self.copilot.remote.iter().find(|m| m.id == id)?;
        Some(routing::estimate_cost(chars, m.price_in, m.price_out))
    }

    pub(super) fn on_usage(&mut self, u: orr::Usage) {
        self.month_spend();
        self.copilot.settings.spend_usd += u.cost;
        self.copilot.save_settings();
        if self.bench.running {
            return;
        }
        let line = format!("{} tokens · {}", u.prompt_tokens + u.completion_tokens, dollars(u.cost));
        self.note_usage(line);
    }

    pub(super) fn routing_settings(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.strong("Routing & cost");
        let mut changed = ui
            .checkbox(&mut self.copilot.settings.route_quick, "Send quick edits to a fast model")
            .on_hover_text("\"make it red\", \"move the peg left\"... go to a small model; new builds use the main model")
            .changed();
        if self.copilot.settings.route_quick {
            let auto = llm::pick_quick(&self.copilot.local);
            let mut builders: Vec<String> = self.copilot.local.iter().filter(|m| m.builder && !m.vision).map(|m| m.name.clone()).collect();
            builders.extend(self.copilot.settings.remote_models.iter().cloned());
            // decision-only models such as tev1 refuse Ollama's chat/generate APIs, so only chat models can decide
            let mut deciders: Vec<String> = self.copilot.local.iter().filter(|m| m.builder && !m.vision).map(|m| m.name.clone()).collect();
            deciders.extend(self.copilot.settings.remote_models.iter().cloned());
            ui.horizontal(|ui| {
                ui.label("Quick model");
                let cur = self.copilot.settings.quick_model.clone();
                let shown = if cur.is_empty() { format!("Auto ({})", auto.clone().unwrap_or_else(|| "none small enough".into())) } else { llm::display_model(&cur) };
                egui::ComboBox::from_id_salt("quick-model").selected_text(shown).width(170.0).show_ui(ui, |ui| {
                    changed |= ui.selectable_value(&mut self.copilot.settings.quick_model, String::new(), "Auto").changed();
                    for m in &builders {
                        changed |= ui.selectable_value(&mut self.copilot.settings.quick_model, m.clone(), llm::display_model(m)).changed();
                    }
                });
            });
            ui.horizontal(|ui| {
                ui.label("Decided by");
                let cur = self.copilot.settings.router_model.clone();
                let shown = if cur.is_empty() { "Rules only".to_string() } else { llm::display_model(&cur) };
                egui::ComboBox::from_id_salt("router-model")
                    .selected_text(shown)
                    .width(170.0)
                    .show_ui(ui, |ui| {
                        changed |= ui.selectable_value(&mut self.copilot.settings.router_model, String::new(), "Rules only").changed();
                        for m in &deciders {
                            changed |= ui.selectable_value(&mut self.copilot.settings.router_model, m.clone(), llm::display_model(m)).changed();
                        }
                    })
                    .response
                    .on_hover_text("Clear requests are routed by rules instantly; a small decision model (e.g. tev1) settles unclear ones");
            });
        }
        let spent = self.month_spend();
        ui.horizontal(|ui| {
            ui.label("Cloud budget / month");
            changed |= ui
                .add(egui::DragValue::new(&mut self.copilot.settings.budget_usd).range(0.0..=1000.0).speed(0.1).prefix("$").max_decimals(2))
                .on_hover_text("0 = no limit. Cloud requests stop when this month's spending reaches it.")
                .changed();
        });
        let budget = self.copilot.settings.budget_usd;
        let txt = if budget > 0.0 {
            format!("Spent this month: {} of {}", dollars(spent), dollars(budget))
        } else {
            format!("Spent this month: {}", dollars(spent))
        };
        if budget > 0.0 && spent >= budget {
            ui.colored_label(Color32::from_rgb(200, 40, 30), txt);
        } else {
            ui.weak(txt);
        }
        if ui.button("Model benchmark…").on_hover_text("Score models on a fixed set of design prompts").clicked() {
            self.bench.open = true;
        }
        if changed {
            self.copilot.save_settings();
        }
    }

    pub(super) fn bench_event(&mut self, ev: llm::Event) {
        match ev {
            llm::Event::BenchStatus(s) => self.bench.status = s,
            llm::Event::BenchRow(r) => self.bench.rows.push(r),
            llm::Event::BenchDone => {
                self.bench.running = false;
                if !self.bench.status.starts_with("Stopped") {
                    self.bench.status = "Done".into();
                }
            }
            _ => {}
        }
    }

    pub(super) fn bench_window(&mut self, ctx: &egui::Context) {
        if !self.bench.open {
            return;
        }
        let mut open = true;
        let mut run = false;
        let mut stop = false;
        let mut models: Vec<String> = self.copilot.local.iter().filter(|m| m.builder && !m.vision).map(|m| m.name.clone()).collect();
        models.extend(self.copilot.settings.remote_models.iter().cloned());
        egui::Window::new("Model benchmark").open(&mut open).default_width(560.0).show(ctx, |ui| {
            ui.label(format!(
                "Runs {} design prompts on each chosen model, builds the answers in a scratch design and scores them: \
                 commands that work (60), geometry checks pass (25), holes really cut (15). Your design is not touched.",
                routing::BENCH.len()
            ));
            ui.horizontal_wrapped(|ui| {
                for m in &models {
                    let mut on = self.bench.chosen.contains(m);
                    if ui.checkbox(&mut on, llm::display_model(m)).changed() {
                        if on {
                            self.bench.chosen.push(m.clone());
                        } else {
                            self.bench.chosen.retain(|x| x != m);
                        }
                    }
                }
            });
            let cloud = self.bench.chosen.iter().filter(|m| orr::is_remote(m)).count();
            if cloud > 0 {
                ui.weak(format!("{cloud} cloud model(s): this spends OpenRouter credit (counted in this month's spending)."));
            }
            ui.horizontal(|ui| {
                if ui.add_enabled(!self.bench.running && !self.bench.chosen.is_empty() && !self.copilot.busy, egui::Button::new("Run")).clicked() {
                    run = true;
                }
                if self.bench.running {
                    if ui.button("Stop").clicked() {
                        stop = true;
                    }
                    ui.spinner();
                }
                ui.label(&self.bench.status);
            });
            ui.separator();
            // summary per model
            let mut by_model: Vec<(String, u32, f32, f64, usize)> = Vec::new();
            for r in &self.bench.rows {
                match by_model.iter_mut().find(|x| x.0 == r.model) {
                    Some(x) => {
                        x.1 += r.score;
                        x.2 += r.secs;
                        x.3 += r.cost;
                        x.4 += 1;
                    }
                    None => by_model.push((r.model.clone(), r.score, r.secs, r.cost, 1)),
                }
            }
            by_model.sort_by(|a, b| (b.1 as f32 / b.4 as f32).total_cmp(&(a.1 as f32 / a.4 as f32)));
            egui::Grid::new("bench-summary").striped(true).num_columns(5).show(ui, |ui| {
                for h in ["Model", "Score", "Avg time", "Cost", "Runs"] {
                    ui.strong(h);
                }
                ui.end_row();
                for (m, s, t, c, n) in &by_model {
                    ui.label(llm::display_model(m));
                    ui.label(format!("{:.0}/100", *s as f32 / *n as f32));
                    ui.label(format!("{:.1}s", t / *n as f32));
                    ui.label(dollars(*c));
                    ui.label(n.to_string());
                    ui.end_row();
                }
            });
            egui::CollapsingHeader::new("Details").id_salt("bench-details").show(ui, |ui| {
                egui::ScrollArea::vertical().max_height(240.0).show(ui, |ui| {
                    egui::Grid::new("bench-rows").striped(true).show(ui, |ui| {
                        for h in ["Model", "Prompt", "Score", "OK/failed", "Warnings", "Time", "Note"] {
                            ui.strong(h);
                        }
                        ui.end_row();
                        for r in &self.bench.rows {
                            ui.label(llm::display_model(&r.model));
                            ui.label(format!("{}", r.prompt + 1)).on_hover_text(routing::BENCH[r.prompt].text);
                            ui.label(r.score.to_string());
                            ui.label(format!("{}/{}", r.ok_cmds, r.failed_cmds));
                            ui.label(r.warnings.to_string());
                            ui.label(format!("{:.1}s", r.secs));
                            ui.label(&r.note);
                            ui.end_row();
                        }
                    });
                });
            });
        });
        self.bench.open = open;
        if run {
            let models = self.bench.chosen.clone();
            if models.iter().any(|m| self.over_budget(m)) {
                self.bench.status = "This month's cloud budget is used up".into();
            } else {
                self.bench.rows.clear();
                self.bench.running = true;
                self.bench.status = "Starting…".into();
                self.copilot.client.send(Request::Bench(models));
            }
        }
        if stop {
            self.copilot.client.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}
