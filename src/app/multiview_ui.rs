//! Pictures -> parts: tag 1-9 views of a real object, set a scale, pick the vision and
//! planner models, review the planned parts in an editable table, then build them
//! exactly (one undo step, one named group per piece) or hand the list to the Copilot.
//! Tagged views can be shown as ghost backdrops in the viewport for checking and tracing.

use super::*;
use crate::copilot::{self as cp, Command};
use crate::llm::{self, Component, Request};
use crate::openrouter as orr;
use serde_json::json;

pub const TAGS: &[&str] = &["Front", "Back", "Left", "Right", "Top", "Bottom", "Iso", "Detail"];
const MAX_VIEWS: usize = 9;

pub struct ViewPic {
    name: String,
    b64: String,
    tex: egui::TextureHandle,
    aspect: f32,
    tag: usize,
    backdrop: bool,
}

pub struct MvState {
    pub open: bool,
    views: Vec<ViewPic>,
    width_mm: f32,
    note: String,
    /// Empty = automatic.
    vision: String,
    planner: String,
    busy: bool,
    status: String,
    error: Option<String>,
    description: Option<String>,
    parts: Vec<Component>,
    backdrop_opacity: f32,
}

impl Default for MvState {
    fn default() -> Self {
        Self {
            open: false,
            views: vec![],
            width_mm: 80.0,
            note: String::new(),
            vision: String::new(),
            planner: String::new(),
            busy: false,
            status: String::new(),
            error: None,
            description: None,
            parts: vec![],
            backdrop_opacity: 0.35,
        }
    }
}

/// Guess the view from a file name ("bracket_top.jpg" -> Top).
fn tag_from_name(name: &str) -> Option<usize> {
    let n = name.to_lowercase();
    TAGS.iter().position(|t| n.contains(&t.to_lowercase())).or_else(|| {
        [("side", 3), ("iso", 6), ("persp", 6), ("plan", 4), ("under", 5)]
            .iter()
            .find(|(k, _)| n.contains(k))
            .map(|(_, i)| *i)
    })
}

/// Unique names for the table rows, also avoiding names already in the design.
fn unique_names(parts: &[Component], taken: &[String]) -> Vec<String> {
    let mut used: Vec<String> = taken.iter().map(|s| s.to_lowercase()).collect();
    parts
        .iter()
        .map(|p| {
            let base = if p.name.trim().is_empty() { "Part".to_string() } else { p.name.trim().to_string() };
            let mut name = base.clone();
            let mut k = 2;
            while used.contains(&name.to_lowercase()) {
                name = format!("{base} {k}");
                k += 1;
            }
            used.push(name.to_lowercase());
            name
        })
        .collect()
}

/// Commands that build the table exactly: every part, then one group per group name.
pub fn plan_commands(parts: &[Component], taken: &[String]) -> Vec<Command> {
    let names = unique_names(parts, taken);
    let mut cmds = Vec::new();
    for (p, name) in parts.iter().zip(&names) {
        let mut c = Command::new("add");
        c.shape = Some(p.shape.clone());
        c.name = Some(name.clone());
        c.size = Some(json!(p.size));
        c.position = Some(json!(p.position));
        if p.rotation != [0.0; 3] {
            c.rotation = Some(json!(p.rotation));
        }
        c.hole = Some(p.hole);
        if !p.color.trim().is_empty() {
            c.color = Some(p.color.clone());
        }
        cmds.push(c);
    }
    let mut groups: Vec<String> = Vec::new();
    for p in parts {
        let g = p.group.trim().to_string();
        if !g.is_empty() && !groups.contains(&g) {
            groups.push(g);
        }
    }
    let taken_groups: Vec<String> = taken.iter().chain(names.iter()).cloned().collect();
    let group_names = unique_names(
        &groups.iter().map(|g| Component { name: g.clone(), ..Default::default() }).collect::<Vec<_>>(),
        &taken_groups,
    );
    for (g, gname) in groups.iter().zip(group_names) {
        let members: Vec<String> = parts.iter().zip(&names).filter(|(p, _)| p.group.trim() == g).map(|(_, n)| n.clone()).collect();
        if members.len() >= 2 || parts.iter().any(|p| p.group.trim() == g && p.hole) {
            let mut c = Command::new("group");
            c.targets = Some(members);
            c.name = Some(gname);
            cmds.push(c);
        }
    }
    cmds
}

/// The parts list as text for the Copilot.
fn plan_prompt(parts: &[Component]) -> String {
    let mut s = String::from("Build this object exactly from this parts list (mm; position = centre of the bottom face). Group parts that share a group name, holes included.\n");
    for p in parts {
        s += &format!(
            "- {}: {}{}, size [{:.1}, {:.1}, {:.1}], position [{:.1}, {:.1}, {:.1}]{}{}{}\n",
            p.name,
            p.shape,
            if p.hole { " HOLE" } else { "" },
            p.size[0],
            p.size[1],
            p.size[2],
            p.position[0],
            p.position[1],
            p.position[2],
            if p.rotation != [0.0; 3] { format!(", rotation {:?}", p.rotation) } else { String::new() },
            if p.color.is_empty() { String::new() } else { format!(", colour {}", p.color) },
            if p.group.is_empty() { String::new() } else { format!(", group \"{}\"", p.group) },
        );
    }
    s
}

/// Backdrop plane corners (top-left, top-right, bottom-right, bottom-left) for a view tag.
pub fn backdrop_quad(tag: usize, w: f32, h: f32) -> Option<[Vec3; 4]> {
    let (a, d) = (w / 2.0, w / 2.0);
    Some(match TAGS.get(tag)? {
        // seen from the front: the picture stands behind the object
        &"Front" => [Vec3::new(-a, d, h), Vec3::new(a, d, h), Vec3::new(a, d, 0.0), Vec3::new(-a, d, 0.0)],
        &"Back" => [Vec3::new(a, -d, h), Vec3::new(-a, -d, h), Vec3::new(-a, -d, 0.0), Vec3::new(a, -d, 0.0)],
        &"Right" => [Vec3::new(-d, -a, h), Vec3::new(-d, a, h), Vec3::new(-d, a, 0.0), Vec3::new(-d, -a, 0.0)],
        &"Left" => [Vec3::new(d, a, h), Vec3::new(d, -a, h), Vec3::new(d, -a, 0.0), Vec3::new(d, a, 0.0)],
        // seen from above: on the workplane, picture top = +Y
        &"Top" => [Vec3::new(-a, h / 2.0, 0.0), Vec3::new(a, h / 2.0, 0.0), Vec3::new(a, -h / 2.0, 0.0), Vec3::new(-a, -h / 2.0, 0.0)],
        &"Bottom" => [Vec3::new(a, h / 2.0, 0.0), Vec3::new(-a, h / 2.0, 0.0), Vec3::new(-a, -h / 2.0, 0.0), Vec3::new(a, -h / 2.0, 0.0)],
        _ => return None,
    })
}

impl App {
    pub(super) fn mv_add_picture(&mut self, ctx: &egui::Context, name: String, bytes: &[u8]) {
        if self.mv.views.len() >= MAX_VIEWS {
            self.status = format!("At most {MAX_VIEWS} views.");
            return;
        }
        match llm::prepare_image(bytes) {
            Ok((b64, rgba)) => {
                let img = image::imageops::thumbnail(&rgba, 512, (512.0 * rgba.height() as f32 / rgba.width().max(1) as f32).max(1.0) as u32);
                let ci = egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw());
                let tex = ctx.load_texture(format!("mv-{}-{name}", self.mv.views.len()), ci, egui::TextureOptions::LINEAR);
                let used: Vec<usize> = self.mv.views.iter().map(|v| v.tag).collect();
                let tag = tag_from_name(&name).unwrap_or_else(|| (0..TAGS.len()).find(|t| !used.contains(t)).unwrap_or(7));
                let aspect = rgba.height() as f32 / rgba.width().max(1) as f32;
                self.mv.views.push(ViewPic { name, b64, tex, aspect, tag, backdrop: tag <= 5 });
                self.mv.open = true;
            }
            Err(e) => self.status = e,
        }
    }

    fn mv_pick_files(&mut self, ctx: &egui::Context) {
        let Some(files) = rfd::FileDialog::new().add_filter("Pictures", &["png", "jpg", "jpeg"]).pick_files() else {
            return;
        };
        for p in files {
            if let Ok(b) = std::fs::read(&p) {
                let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                self.mv_add_picture(ctx, name, &b);
            }
        }
    }

    fn mv_models(&self, vision: bool) -> Vec<String> {
        let mut out: Vec<String> = self
            .copilot
            .local
            .iter()
            .filter(|m| if vision { m.vision } else { m.builder })
            .map(|m| m.name.clone())
            .collect();
        out.extend(self.copilot.settings.remote_models.iter().cloned());
        out
    }

    fn mv_model_combo(&mut self, ui: &mut egui::Ui, label: &str, vision: bool) {
        let auto = if vision {
            let planner = if self.mv.planner.is_empty() { self.copilot.builder_model().unwrap_or_default() } else { self.mv.planner.clone() };
            self.copilot.vision_model(&planner)
        } else {
            self.copilot.builder_model()
        };
        let options = self.mv_models(vision);
        let cur = if vision { self.mv.vision.clone() } else { self.mv.planner.clone() };
        let shown = if cur.is_empty() {
            format!("Auto ({})", auto.as_deref().map(llm::display_model).unwrap_or_else(|| "none installed".into()))
        } else {
            llm::display_model(&cur)
        };
        let mut pick = None;
        ui.label(label);
        egui::ComboBox::from_id_salt(format!("mv-{label}")).selected_text(shown).width(230.0).show_ui(ui, |ui| {
            if ui.selectable_label(cur.is_empty(), "Auto").clicked() {
                pick = Some(String::new());
            }
            for m in &options {
                if ui.selectable_label(&cur == m, llm::display_model(m)).clicked() {
                    pick = Some(m.clone());
                }
            }
        });
        if let Some(p) = pick {
            if vision {
                self.mv.vision = p;
            } else {
                self.mv.planner = p;
            }
        }
    }

    fn mv_start(&mut self) {
        let planner = if self.mv.planner.is_empty() { self.copilot.builder_model() } else { Some(self.mv.planner.clone()) };
        let Some(planner) = planner else {
            self.mv.error = Some(format!("No planner model: run `ollama pull {}` or add an OpenRouter model.", llm::RECOMMENDED_MODEL));
            return;
        };
        let vision = if self.mv.vision.is_empty() { self.copilot.vision_model(&planner) } else { Some(self.mv.vision.clone()) };
        let Some(vision) = vision else {
            self.mv.error = Some(format!("Reading pictures needs a vision model: `ollama pull {}` or a cloud model with vision.", llm::RECOMMENDED_VISION));
            return;
        };
        if (orr::is_remote(&planner) || orr::is_remote(&vision)) && !orr::has_key() {
            self.mv.error = Some("A cloud model is selected: add your OpenRouter key in the Copilot's settings first.".into());
            return;
        }
        self.mv.busy = true;
        self.mv.error = None;
        self.mv.status = "Starting…".into();
        self.copilot.client.send(Request::Plan(llm::PlanReq {
            vision_model: vision,
            planner_model: planner,
            views: self.mv.views.iter().map(|v| (TAGS[v.tag].to_lowercase(), v.b64.clone())).collect(),
            width_mm: (self.mv.width_mm > 0.0).then_some(self.mv.width_mm),
            note: self.mv.note.clone(),
        }));
    }

    pub(super) fn mv_status(&mut self, s: String) {
        self.mv.status = s;
    }

    pub(super) fn mv_planned(&mut self, r: Result<llm::Plan, String>) {
        self.mv.busy = false;
        match r {
            Ok(p) => {
                self.mv.status = format!("{} parts planned in {:.0}s: check the table, then build", p.components.len(), p.secs);
                self.mv.description = Some(p.description);
                self.mv.parts = p.components;
            }
            Err(e) => {
                self.mv.status.clear();
                self.mv.error = Some(e);
            }
        }
    }

    fn mv_build(&mut self) {
        let taken: Vec<String> = self.doc.shapes.iter().map(|s| s.name.clone()).collect();
        let cmds = plan_commands(&self.mv.parts, &taken);
        self.checkpoint();
        let mut last = Vec::new();
        let (mut ok, mut errs, mut warns) = (0, Vec::new(), Vec::new());
        for c in &cmds {
            match cp::apply(&mut self.doc, &mut self.sel, &mut last, c) {
                Ok((_, cp::Effect::Warnings(w))) => {
                    ok += 1;
                    warns.extend(w);
                }
                Ok(_) => ok += 1,
                Err(e) => errs.push(e),
            }
        }
        self.doc.ensure_meshes();
        self.fit_view();
        self.status = format!("Built {ok} of {} steps from the parts list (one undo step)", cmds.len());
        if !errs.is_empty() || !warns.is_empty() {
            self.mv.error = Some(errs.into_iter().chain(warns).collect::<Vec<_>>().join("\n"));
        }
    }

    pub(super) fn multiview_window(&mut self, ctx: &egui::Context) {
        if !self.mv.open {
            return;
        }
        let mut open = true;
        let mut action = None::<&str>;
        let mut remove = None;
        let mut del_row = None;
        egui::Window::new("Pictures to parts").open(&mut open).default_width(640.0).default_pos([240.0, 120.0]).show(ctx, |ui| {
            ui.label("Add 1–9 photos or sketches of the SAME object from different sides, tag each view, set the scale, then plan the parts.");
            ui.horizontal(|ui| {
                if ui.button("Add pictures…").clicked() {
                    action = Some("add");
                }
                ui.weak("or drop them on the window");
            });
            egui::ScrollArea::horizontal().id_salt("mv-views").show(ui, |ui| {
                ui.horizontal(|ui| {
                    for (i, v) in self.mv.views.iter_mut().enumerate() {
                        ui.vertical(|ui| {
                            ui.add(egui::Image::new(&v.tex).max_size(vec2(110.0, 80.0)));
                            egui::ComboBox::from_id_salt(format!("mv-tag-{i}")).selected_text(TAGS[v.tag]).width(80.0).show_ui(ui, |ui| {
                                for (t, name) in TAGS.iter().enumerate() {
                                    ui.selectable_value(&mut v.tag, t, *name);
                                }
                            });
                            ui.horizontal(|ui| {
                                ui.add_enabled(v.tag <= 5, egui::Checkbox::new(&mut v.backdrop, "ghost"))
                                    .on_hover_text("Show this view as a see-through backdrop in the 3D view");
                                if ui.small_button("x").on_hover_text(&v.name).clicked() {
                                    remove = Some(i);
                                }
                            });
                        });
                    }
                });
            });
            ui.add(egui::Slider::new(&mut self.mv.backdrop_opacity, 0.05..=0.9).text("ghost opacity"));
            ui.separator();
            egui::Grid::new("mv-settings").num_columns(2).spacing(vec2(8.0, 4.0)).show(ui, |ui| {
                ui.label("Object width");
                ui.add(egui::DragValue::new(&mut self.mv.width_mm).range(1.0..=2000.0).suffix(" mm").speed(0.5))
                    .on_hover_text("Left-to-right size in the front view: sets the scale of everything");
                ui.end_row();
                ui.label("Notes");
                ui.add(egui::TextEdit::singleline(&mut self.mv.note).hint_text("e.g. the holes are M4, wall 3 mm").desired_width(380.0));
                ui.end_row();
            });
            ui.horizontal(|ui| self.mv_model_combo(ui, "Vision model", true));
            ui.horizontal(|ui| self.mv_model_combo(ui, "Planner model", false));
            ui.horizontal(|ui| {
                let can = !self.mv.views.is_empty() && !self.mv.busy;
                if ui.add_enabled(can, egui::Button::new("1. Read views and plan parts")).clicked() {
                    action = Some("plan");
                }
                if self.mv.busy {
                    ui.spinner();
                }
                ui.label(&self.mv.status);
            });
            if let Some(e) = &self.mv.error {
                ui.colored_label(Color32::from_rgb(200, 40, 30), e);
            }
            if let Some(d) = &self.mv.description {
                egui::CollapsingHeader::new("What the vision model saw").id_salt("mv-desc").show(ui, |ui| {
                    egui::ScrollArea::vertical().max_height(120.0).show(ui, |ui| ui.label(d));
                });
            }
            ui.separator();
            ui.horizontal(|ui| {
                ui.strong(format!("Parts ({})", self.mv.parts.len()));
                if ui.small_button("+ row").clicked() {
                    self.mv.parts.push(Component { name: format!("Part {}", self.mv.parts.len() + 1), shape: "box".into(), size: [10.0; 3], ..Default::default() });
                }
            });
            egui::ScrollArea::vertical().id_salt("mv-table").max_height(260.0).show(ui, |ui| {
                egui::Grid::new("mv-parts").striped(true).spacing(vec2(4.0, 3.0)).show(ui, |ui| {
                    for h in ["Name", "Shape", "Size x/y/z", "Position x/y/z (bottom)", "Hole", "Group", ""] {
                        ui.strong(h);
                    }
                    ui.end_row();
                    for (i, p) in self.mv.parts.iter_mut().enumerate() {
                        ui.add(egui::TextEdit::singleline(&mut p.name).desired_width(100.0));
                        egui::ComboBox::from_id_salt(format!("mv-shape-{i}")).selected_text(p.shape.clone()).width(90.0).show_ui(ui, |ui| {
                            for s in cp::SHAPES {
                                ui.selectable_value(&mut p.shape, s.to_string(), *s);
                            }
                        });
                        ui.horizontal(|ui| {
                            for k in 0..3 {
                                ui.add(egui::DragValue::new(&mut p.size[k]).range(0.1..=2000.0).speed(0.25).max_decimals(1));
                            }
                        });
                        ui.horizontal(|ui| {
                            for k in 0..3 {
                                ui.add(egui::DragValue::new(&mut p.position[k]).speed(0.25).max_decimals(1));
                            }
                        });
                        ui.checkbox(&mut p.hole, "");
                        ui.add(egui::TextEdit::singleline(&mut p.group).desired_width(80.0));
                        if ui.small_button("x").clicked() {
                            del_row = Some(i);
                        }
                        ui.end_row();
                    }
                });
            });
            ui.horizontal(|ui| {
                let can = !self.mv.parts.is_empty();
                if ui.add_enabled(can, egui::Button::new("2. Build exactly")).on_hover_text("Adds every part and groups each piece; one undo step").clicked() {
                    action = Some("build");
                }
                if ui
                    .add_enabled(can && !self.copilot.busy, egui::Button::new("Ask Copilot to build it"))
                    .on_hover_text("Send the table to the Copilot's builder model (it can also refine the design)")
                    .clicked()
                {
                    action = Some("copilot");
                }
            });
        });
        self.mv.open = open;
        if let Some(i) = remove {
            self.mv.views.remove(i);
        }
        if let Some(i) = del_row {
            self.mv.parts.remove(i);
        }
        match action {
            Some("add") => self.mv_pick_files(ctx),
            Some("plan") => self.mv_start(),
            Some("build") => self.mv_build(),
            Some("copilot") => {
                let p = plan_prompt(&self.mv.parts);
                self.copilot.focus();
                self.copilot_send(p);
            }
            _ => {}
        }
    }

    /// See-through pictures of the tagged views around the workplane centre.
    pub(super) fn draw_backdrops(&self, painter: &egui::Painter, view: &View) {
        if !self.mv.open {
            return;
        }
        let alpha = (self.mv.backdrop_opacity * 255.0) as u8;
        for v in self.mv.views.iter().filter(|v| v.backdrop) {
            let w = self.mv.width_mm.max(1.0);
            let Some(q) = backdrop_quad(v.tag, w, w * v.aspect) else { continue };
            let pts: Vec<Pos2> = q.iter().filter_map(|p| view.project(*p)).collect();
            if pts.len() != 4 {
                continue;
            }
            let mut m = egui::Mesh::with_texture(v.tex.id());
            let col = Color32::from_white_alpha(alpha);
            for (p, uv) in pts.iter().zip([pos2(0.0, 0.0), pos2(1.0, 0.0), pos2(1.0, 1.0), pos2(0.0, 1.0)]) {
                m.vertices.push(egui::epaint::Vertex { pos: *p, uv, color: col });
            }
            m.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
            painter.add(egui::Shape::mesh(m));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn comp(name: &str, shape: &str, size: [f32; 3], pos: [f32; 3], hole: bool, group: &str) -> Component {
        Component { name: name.into(), shape: shape.into(), size, position: pos, hole, group: group.into(), ..Default::default() }
    }

    #[test]
    fn plan_builds_named_groups_exactly() {
        let parts = vec![
            comp("Base", "box", [60.0, 40.0, 5.0], [0.0, 0.0, 0.0], false, "Bracket"),
            comp("Upright", "box", [60.0, 5.0, 40.0], [0.0, 17.5, 4.0], false, "Bracket"),
            comp("Hole", "cylinder", [6.0, 6.0, 7.0], [20.0, 0.0, -1.0], true, "Bracket"),
            comp("Hole", "cylinder", [6.0, 6.0, 7.0], [-20.0, 0.0, -1.0], true, "Bracket"),
            comp("Knob", "sphere", [10.0, 10.0, 10.0], [0.0, -30.0, 0.0], false, ""),
        ];
        let cmds = plan_commands(&parts, &["Knob".to_string()]);
        assert_eq!(cmds.len(), 6);
        assert_eq!(cmds[3].name.as_deref(), Some("Hole 2"));
        assert_eq!(cmds[4].name.as_deref(), Some("Knob 2"));
        let mut doc = Document::default();
        let (mut sel, mut last) = (vec![], vec![]);
        for c in &cmds {
            cp::apply(&mut doc, &mut sel, &mut last, c).unwrap();
        }
        doc.ensure_meshes();
        assert_eq!(doc.shapes.len(), 2, "bracket group + knob");
        let g = doc.shapes.iter().find(|s| s.name == "Bracket").expect("group named Bracket");
        assert!(g.is_group());
        // two 6 mm holes through the 5 mm base remove material
        let vol = g.mesh().volume() * g.size.x * g.size.y * g.size.z;
        let solid = 60.0 * 40.0 * 5.0 + 60.0 * 5.0 * 40.0 - 60.0 * 5.0 * 1.0;
        assert!(vol < solid - 200.0, "holes cut: {vol} vs {solid}");
    }

    #[test]
    fn tags_and_backdrops() {
        assert_eq!(tag_from_name("bracket_TOP.jpg"), Some(4));
        assert_eq!(tag_from_name("side.png"), Some(3));
        assert_eq!(tag_from_name("IMG_001.jpg"), None);
        let q = backdrop_quad(0, 100.0, 50.0).unwrap();
        assert!(q.iter().all(|p| p.y == 50.0), "front picture stands behind the object");
        assert_eq!(q[0], Vec3::new(-50.0, 50.0, 50.0));
        assert!(backdrop_quad(6, 100.0, 50.0).is_none());
        assert!(plan_prompt(&[comp("A", "box", [1.0; 3], [0.0; 3], true, "G")]).contains("HOLE"));
    }
}
