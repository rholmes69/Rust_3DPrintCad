//! Editor application: panels, tools, viewport interaction and handles.

use crate::camera::{closest_param, ray_plane, Camera, View};
use crate::io;
use crate::render::{DrawItem, FrameData, Renderer};
use crate::scene::*;
use eframe::egui::{
    self, pos2, vec2, Align2, Color32, CursorIcon, FontId, Key, Modifiers, PointerButton, Pos2,
    Rect, Sense, Stroke, StrokeKind,
};
use glam::{Mat4, Quat, Vec3};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

mod copilot_ui;
mod library_ui;
mod mcp_ui;
mod multiview_ui;
mod routing_ui;
mod plate_ui;
mod print_ui;
mod printer_ui;
mod camera_ui;
mod tools;
mod voice_ui;

use tools::Tool;
pub use plate_ui::export_plates_cli;

const SNAPS: &[f32] = &[0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0];
const AXIS_COLORS: [Color32; 3] = [
    Color32::from_rgb(225, 60, 60),
    Color32::from_rgb(50, 165, 60),
    Color32::from_rgb(55, 100, 235),
];
const SEL_COLOR: Color32 = Color32::from_rgb(30, 140, 255);
const SWATCHES: &[[f32; 3]] = &[
    [0.90, 0.22, 0.20],
    [0.96, 0.55, 0.12],
    [0.98, 0.80, 0.15],
    [0.20, 0.70, 0.30],
    [0.10, 0.62, 0.62],
    [0.15, 0.55, 0.90],
    [0.20, 0.35, 0.80],
    [0.55, 0.30, 0.75],
    [0.92, 0.35, 0.60],
    [0.95, 0.95, 0.95],
    [0.45, 0.45, 0.45],
    [0.12, 0.12, 0.12],
];

fn snapv(v: f32, s: f32) -> f32 {
    if s <= 0.0 {
        v
    } else {
        (v / s).round() * s
    }
}

fn snap_size(v: f32, s: f32) -> f32 {
    let s = s.max(0.01);
    snapv(v, s).max(s)
}

fn c32(c: [f32; 3]) -> Color32 {
    Color32::from_rgb((c[0] * 255.0) as u8, (c[1] * 255.0) as u8, (c[2] * 255.0) as u8)
}

fn shade(c: Color32, f: f32) -> Color32 {
    Color32::from_rgb(
        (c.r() as f32 * f).min(255.0) as u8,
        (c.g() as f32 * f).min(255.0) as u8,
        (c.b() as f32 * f).min(255.0) as u8,
    )
}

#[derive(Clone, Copy)]
struct Xform {
    pos: Vec3,
    rot: Vec3,
    size: Vec3,
}

impl Xform {
    fn of(s: &Shape) -> Self {
        Self { pos: s.pos, rot: s.rot, size: s.size }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum HandleKind {
    Corner(i32, i32),
    Top,
    Lift,
    Rotate(usize),
}

enum Drag {
    None,
    Orbit,
    Pan,
    Move {
        normal: Vec3,
        start_hit: Vec3,
        starts: Vec<(u64, Vec3)>,
        changed: bool,
        /// selection box at the start and the other objects' boxes, for smart snapping
        sel_box: Option<(Vec3, Vec3)>,
        others: Vec<(Vec3, Vec3)>,
    },
    Resize { id: u64, sx: i32, sy: i32, start: Xform, changed: bool },
    Height { id: u64, start: Xform, offset: f32, changed: bool },
    Lift { starts: Vec<(u64, f32)>, origin: Vec3, s0: f32, dz: f32, changed: bool },
    Rotate {
        starts: Vec<(u64, Xform)>,
        axis: usize,
        center: Vec3,
        center_px: Pos2,
        last: f32,
        accum: f32,
        angle: f32,
        radius: f32,
        changed: bool,
    },
    BoxSelect { start: Pos2, cur: Pos2 },
}

struct Handles {
    points: Vec<(HandleKind, Pos2)>,
    arcs: Vec<(usize, Vec<Pos2>)>,
    center: Vec3,
    bbox: (Vec3, Vec3),
    radius: f32,
}

impl Handles {
    fn hit(&self, p: Pos2) -> Option<HandleKind> {
        let mut best: Option<(HandleKind, f32)> = None;
        for (k, q) in &self.points {
            let d = q.distance(p);
            if d < 9.0 && best.map_or(true, |(_, bd)| d < bd) {
                best = Some((*k, d));
            }
        }
        if let Some((k, _)) = best {
            return Some(k);
        }
        for (axis, pts) in &self.arcs {
            for w in pts.windows(2) {
                if seg_dist(p, w[0], w[1]) < 7.0 {
                    return Some(HandleKind::Rotate(*axis));
                }
            }
        }
        None
    }
}

fn seg_dist(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let t = ((p - a).dot(ab) / ab.length_sq().max(1e-6)).clamp(0.0, 1.0);
    p.distance(a + ab * t)
}

fn axis_basis(axis: usize) -> (Vec3, Vec3, Vec3) {
    match axis {
        0 => (Vec3::X, Vec3::Y, Vec3::Z),
        1 => (Vec3::Y, Vec3::Z, Vec3::X),
        _ => (Vec3::Z, Vec3::X, Vec3::Y),
    }
}

enum Action {
    Mirror(usize),
    Drop,
    Align(usize, i32),
    Group,
    Ungroup,
    Duplicate,
    Delete,
    Distribute(usize),
    AutoOrient,
    Split,
}

pub struct App {
    doc: Document,
    sel: Vec<u64>,
    cam: Camera,
    renderer: Arc<Mutex<Renderer>>,
    undo: Vec<Document>,
    redo: Vec<Document>,
    pending: Option<Document>,
    snap: f32,
    drag: Drag,
    placing: Option<Shape>,
    clipboard: Vec<Shape>,
    path: Option<PathBuf>,
    status: String,
    hovered: Option<u64>,
    hovered_handle: Option<HandleKind>,
    inspector_editing: bool,
    grid_half: f32,
    title: String,
    dirty: bool,
    copilot: copilot_ui::Copilot,
    /// Current workplane (identity = the ground grid).
    wp: Mat4,
    tool: Tool,
    ruler: Option<Vec3>,
    /// Smart-snap guide lines shown while moving.
    guides: Vec<(Vec3, Vec3)>,
    /// Sketch tool points (workplane-local mm).
    sketch: Vec<[f32; 2]>,
    print: print_ui::PrintState,
    plate: plate_ui::PlateState,
    printer: printer_ui::PrinterState,
    camera: camera_ui::CameraState,
    /// Named versions saved inside the design file.
    versions: Vec<io::Version>,
    lib: library_ui::LibState,
    mv: multiview_ui::MvState,
    bench: routing_ui::BenchState,
    mcp: mcp_ui::McpState,
    voice: voice_ui::VoiceState,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        cc.egui_ctx.set_visuals(egui::Visuals::light());
        let gl = cc
            .gl
            .as_ref()
            .expect("TinkerRust requires the glow (OpenGL) renderer");
        let renderer = Arc::new(Mutex::new(Renderer::new(gl)));
        let mut app = Self {
            doc: Document::default(),
            sel: Vec::new(),
            cam: Camera::default(),
            renderer,
            undo: Vec::new(),
            redo: Vec::new(),
            pending: None,
            snap: 1.0,
            drag: Drag::None,
            placing: None,
            clipboard: Vec::new(),
            path: None,
            status: "Pick a shape on the left, then click the workplane to place it.".into(),
            hovered: None,
            hovered_handle: None,
            inspector_editing: false,
            grid_half: 100.0,
            title: String::new(),
            dirty: false,
            copilot: copilot_ui::Copilot::new(&cc.egui_ctx),
            wp: Mat4::IDENTITY,
            tool: Tool::None,
            ruler: None,
            guides: Vec::new(),
            sketch: Vec::new(),
            print: Default::default(),
            plate: Default::default(),
            printer: Default::default(),
            camera: Default::default(),
            versions: Vec::new(),
            lib: Default::default(),
            mv: Default::default(),
            bench: Default::default(),
            mcp: Default::default(),
            voice: Default::default(),
        };
        if std::env::args().any(|a| a == "--mcp") {
            app.copilot.settings.mcp_enabled = true;
        }
        if let Some(p) = crate::print::printer(&app.copilot.settings.printer) {
            app.grid_half = p.bed[0].max(p.bed[1]) / 2.0;
        }
        if std::env::args().any(|a| a == "--demo") {
            app.load_demo();
        }
        // open print windows at start (handy for testing and for desktop shortcuts)
        app.plate.open = std::env::args().any(|a| a == "--plate");
        app.print.fit_open = std::env::args().any(|a| a == "--fit");
        app.printer.open = std::env::args().any(|a| a == "--printer");
        app.camera.open = std::env::args().any(|a| a == "--camera");
        app.plate.print_on_start = std::env::args().any(|a| a == "--print-plate");
        app.plate.slice_on_start = app.plate.print_on_start || std::env::args().any(|a| a == "--slice");
        if app.plate.slice_on_start {
            app.plate.open = true;
        }
        // `tinkerrust design.trd` (also how Explorer's "Open with" passes files)
        let mut skip = false;
        for a in std::env::args().skip(1) {
            if skip {
                skip = false;
                continue;
            }
            if a == "--copilot" || a == "--copilot-model" {
                skip = true;
                continue;
            }
            let lower = a.to_lowercase();
            if lower.ends_with(".png") || lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
                // pictures open the Pictures -> parts window
                if let Ok(bytes) = std::fs::read(&a) {
                    let name = PathBuf::from(&a).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                    app.mv_add_picture(&cc.egui_ctx, name, &bytes);
                }
                continue;
            }
            if a.to_lowercase().ends_with(".trd") {
                let p = PathBuf::from(&a);
                match io::load_with_versions(&p) {
                    Ok((d, v)) => {
                        app.doc = d;
                        app.versions = v;
                        app.status = format!("Opened {}", p.display());
                        app.path = Some(p);
                        app.fit_view();
                    }
                    Err(e) => app.status = format!("Open failed: {e}"),
                }
            }
        }
        app
    }

    /// Sample scene: a box with a cylindrical hole (grouped) plus a few shapes.
    fn load_demo(&mut self) {
        let def = |kind: PrimKind, hole: bool| {
            PALETTE.iter().find(|d| d.kind == kind && d.hole == hole).unwrap()
        };
        let add = |doc: &mut Document, kind, hole, pos: Vec3, size: Option<Vec3>, rot: Vec3| {
            let id = doc.alloc_id();
            let mut s = Shape::new_prim(id, def(kind, hole));
            s.pos = pos;
            s.rot = rot;
            if let Some(sz) = size {
                s.size = sz;
            }
            doc.shapes.push(s);
            id
        };
        let d = &mut self.doc;
        let a = add(d, PrimKind::Box, false, Vec3::new(-30.0, 0.0, 0.0), Some(Vec3::new(40.0, 30.0, 20.0)), Vec3::ZERO);
        let b = add(d, PrimKind::Cylinder, true, Vec3::new(-30.0, 0.0, -5.0), Some(Vec3::new(16.0, 16.0, 30.0)), Vec3::ZERO);
        let c = add(d, PrimKind::Box, true, Vec3::new(-15.0, -10.0, 10.0), Some(Vec3::new(16.0, 16.0, 16.0)), Vec3::new(0.0, 0.0, 45.0));
        d.group(&[a, b, c]);
        add(d, PrimKind::Sphere, false, Vec3::new(20.0, 20.0, 0.0), None, Vec3::ZERO);
        add(d, PrimKind::Star, false, Vec3::new(30.0, -25.0, 0.0), Some(Vec3::new(24.0, 23.0, 6.0)), Vec3::ZERO);
        add(d, PrimKind::Torus, false, Vec3::new(55.0, 10.0, 0.0), None, Vec3::ZERO);
        add(d, PrimKind::Roof, false, Vec3::new(-10.0, 40.0, 0.0), None, Vec3::new(0.0, 0.0, 30.0));
        add(d, PrimKind::Cylinder, true, Vec3::new(0.0, -45.0, 0.0), None, Vec3::ZERO);
        self.sel.clear();
        self.fit_view();
        self.status = "Demo scene loaded".into();
    }

    // ---------------------------------------------------------------- history

    fn push_undo(&mut self, d: Document) {
        self.undo.push(d);
        if self.undo.len() > 200 {
            self.undo.remove(0);
        }
        self.redo.clear();
        self.dirty = true;
    }

    fn checkpoint(&mut self) {
        self.push_undo(self.doc.clone());
    }

    fn commit_pending(&mut self) {
        if let Some(d) = self.pending.take() {
            self.push_undo(d);
        }
    }

    fn undo(&mut self) {
        if let Some(d) = self.undo.pop() {
            self.redo.push(std::mem::replace(&mut self.doc, d));
            self.fix_selection();
            self.dirty = true;
            self.status = "Undo".into();
        }
    }

    fn redo(&mut self) {
        if let Some(d) = self.redo.pop() {
            self.undo.push(std::mem::replace(&mut self.doc, d));
            self.fix_selection();
            self.dirty = true;
            self.status = "Redo".into();
        }
    }

    fn fix_selection(&mut self) {
        let doc = &self.doc;
        self.sel.retain(|id| doc.find(*id).is_some());
    }

    // ---------------------------------------------------------------- editing

    fn selected_in_order(&self) -> Vec<u64> {
        self.doc
            .shapes
            .iter()
            .filter(|s| self.sel.contains(&s.id))
            .map(|s| s.id)
            .collect()
    }

    fn group_selected(&mut self) {
        if self.sel.len() < 2 {
            self.status = "Select two or more shapes to group.".into();
            return;
        }
        self.checkpoint();
        let ids = self.sel.clone();
        let t = std::time::Instant::now();
        if let Some(id) = self.doc.group(&ids) {
            self.sel = vec![id];
            self.status = format!("Grouped {} shapes ({} ms)", ids.len(), t.elapsed().as_millis());
        }
    }

    fn ungroup_selected(&mut self) {
        if !self.sel.iter().any(|id| self.doc.find(*id).is_some_and(|s| s.is_group())) {
            self.status = "Select a group to ungroup.".into();
            return;
        }
        self.checkpoint();
        let mut new_sel = Vec::new();
        for id in self.sel.clone() {
            new_sel.extend(self.doc.ungroup(id));
        }
        self.sel = new_sel;
        self.status = "Ungrouped".into();
    }

    fn duplicate_raw(&mut self, offset: Vec3) -> Vec<u64> {
        let mut new_ids = Vec::new();
        for id in self.selected_in_order() {
            let Some(idx) = self.doc.shapes.iter().position(|s| s.id == id) else { continue };
            let mut c = self.doc.shapes[idx].clone();
            c.reassign_ids(&mut self.doc.next_id);
            c.pos += offset;
            new_ids.push(c.id);
            self.doc.shapes.push(c);
        }
        self.sel = new_ids.clone();
        new_ids
    }

    fn duplicate(&mut self) {
        if self.sel.is_empty() {
            return;
        }
        self.checkpoint();
        let n = self.duplicate_raw(Vec3::ZERO).len();
        self.status = format!("Duplicated {n} shape(s) in place - drag to move them.");
    }

    fn delete_selected(&mut self) {
        if self.sel.is_empty() {
            return;
        }
        self.checkpoint();
        let sel = std::mem::take(&mut self.sel);
        self.doc.shapes.retain(|s| !sel.contains(&s.id));
        self.status = format!("Deleted {} shape(s)", sel.len());
    }

    fn copy(&mut self) {
        let ids = self.selected_in_order();
        if ids.is_empty() {
            return;
        }
        self.clipboard = ids.iter().filter_map(|id| self.doc.find(*id).cloned()).collect();
        self.status = format!("Copied {} shape(s)", self.clipboard.len());
    }

    fn paste(&mut self) {
        if self.clipboard.is_empty() {
            return;
        }
        self.checkpoint();
        let off = Vec3::new(10.0, 10.0, 0.0);
        let mut ids = Vec::new();
        for c in &mut self.clipboard {
            c.pos += off;
            let mut n = c.clone();
            n.reassign_ids(&mut self.doc.next_id);
            ids.push(n.id);
            self.doc.shapes.push(n);
        }
        self.sel = ids;
        self.status = "Pasted".into();
    }

    fn set_hole(&mut self, hole: bool) {
        self.checkpoint();
        for id in self.sel.clone() {
            if let Some(s) = self.doc.find_mut(id) {
                s.hole = hole;
            }
        }
    }

    fn toggle_hole(&mut self) {
        if self.sel.is_empty() {
            return;
        }
        let all_holes = self.sel.iter().all(|id| self.doc.find(*id).is_some_and(|s| s.hole));
        self.set_hole(!all_holes);
    }

    fn drop_to_workplane(&mut self) {
        if self.sel.is_empty() {
            return;
        }
        self.checkpoint();
        for id in self.sel.clone() {
            if let Some(s) = self.doc.find_mut(id) {
                if !s.locked {
                    let (mn, _) = s.world_bbox();
                    s.pos.z -= mn.z;
                }
            }
        }
        self.status = "Dropped to workplane".into();
    }

    fn mirror(&mut self, axis: usize) {
        if self.sel.is_empty() {
            return;
        }
        self.checkpoint();
        for id in self.sel.clone() {
            if let Some(s) = self.doc.find_mut(id) {
                if !s.locked {
                    s.mirror[axis] = !s.mirror[axis];
                }
            }
        }
    }

    fn align(&mut self, axis: usize, mode: i32) {
        if self.sel.len() < 2 {
            return;
        }
        let boxes: Vec<(u64, (Vec3, Vec3))> = self
            .sel
            .iter()
            .filter_map(|id| self.doc.find(*id).map(|s| (*id, s.world_bbox())))
            .collect();
        let mn = boxes.iter().map(|(_, b)| b.0[axis]).fold(f32::INFINITY, f32::min);
        let mx = boxes.iter().map(|(_, b)| b.1[axis]).fold(f32::NEG_INFINITY, f32::max);
        let target = match mode {
            0 => mn,
            1 => (mn + mx) * 0.5,
            _ => mx,
        };
        self.checkpoint();
        for (id, (bmn, bmx)) in boxes {
            let cur = match mode {
                0 => bmn[axis],
                1 => (bmn[axis] + bmx[axis]) * 0.5,
                _ => bmx[axis],
            };
            if let Some(s) = self.doc.find_mut(id) {
                if !s.locked {
                    s.pos[axis] += target - cur;
                }
            }
        }
    }

    fn nudge(&mut self, d: Vec3) {
        if self.sel.is_empty() {
            return;
        }
        self.checkpoint();
        for id in self.sel.clone() {
            if let Some(s) = self.doc.find_mut(id) {
                if !s.locked {
                    s.pos += d;
                }
            }
        }
    }

    fn select_all(&mut self) {
        self.sel = self.doc.shapes.iter().filter(|s| !s.hidden).map(|s| s.id).collect();
    }

    fn fit_view(&mut self) {
        let ids: Vec<u64> = if self.sel.is_empty() {
            self.doc.shapes.iter().map(|s| s.id).collect()
        } else {
            self.sel.clone()
        };
        let mut b = None;
        for id in ids {
            if let Some(s) = self.doc.find(id) {
                b = Some(crate::mesh::bbox_union(b, s.world_bbox()));
            }
        }
        let (mn, mx) = b.unwrap_or((Vec3::splat(-60.0), Vec3::splat(60.0)));
        self.cam.fit(mn, mx);
    }

    fn start_placing(&mut self, d: &PrimDef) {
        let mut s = Shape::new_prim(0, d);
        s.ensure_mesh();
        self.placing = Some(s);
        self.status = format!("Click on the workplane to place the {}. Esc to cancel.", d.label);
    }

    fn start_placing_shape(&mut self, mut s: Shape, what: &str) {
        s.ensure_mesh();
        self.tool = Tool::None;
        self.placing = Some(s);
        self.status = format!("Click on the workplane to place the {what}. Esc to cancel.");
    }

    fn add_generator(&mut self, g: crate::generators::GenKind) {
        // new parts get the clearances measured with the fit coupon
        let mut params = g.defaults();
        crate::printer::apply_fit(g, &mut params, self.copilot.settings.fit());
        match Shape::new_gen(0, g, params) {
            Ok(s) => self.start_placing_shape(s, &format!("{} (change its settings in the Inspector)", g.label())),
            Err(e) => self.status = format!("{} failed: {e}", g.label()),
        }
    }

    fn add_text(&mut self) {
        match Shape::new_text(0, "TEXT", crate::outline::DEFAULT_FONT, 10.0, 5.0) {
            Ok(s) => self.start_placing_shape(s, "text (edit the words in the Inspector)"),
            Err(e) => self.status = format!("Text unavailable: {e}"),
        }
    }

    /// Import an SVG as an extruded outline (asks for a file when `path` is None).
    fn import_svg(&mut self, path: Option<PathBuf>, bytes: Option<Vec<u8>>) {
        let (name, data) = match (path, bytes) {
            (p, Some(b)) => (p.and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_string())), b),
            (Some(p), None) => match std::fs::read(&p) {
                Ok(b) => (p.file_stem().map(|s| s.to_string_lossy().to_string()), b),
                Err(e) => {
                    self.status = format!("Can't read {}: {e}", p.display());
                    return;
                }
            },
            (None, None) => {
                let Some(p) = rfd::FileDialog::new().add_filter("SVG", &["svg"]).pick_file() else {
                    return;
                };
                return self.import_svg(Some(p), None);
            }
        };
        let name = name.unwrap_or_else(|| "SVG".into());
        let text = String::from_utf8_lossy(&data);
        let mut rings = match crate::outline::svg_rings(&text) {
            Ok(r) => r,
            Err(e) => {
                self.status = format!("SVG import failed: {e}");
                return;
            }
        };
        // keep the drawing's own size unless it is tiny or huge; then fit it to 50 mm
        let (mut mn, mut mx) = ([f32::MAX; 2], [f32::MIN; 2]);
        for p in rings.iter().flatten() {
            for k in 0..2 {
                mn[k] = mn[k].min(p[k]);
                mx[k] = mx[k].max(p[k]);
            }
        }
        let big = (mx[0] - mn[0]).max(mx[1] - mn[1]);
        if big > 0.0 && !(2.0..=200.0).contains(&big) {
            let k = 50.0 / big;
            for p in rings.iter_mut().flatten() {
                p[0] *= k;
                p[1] *= k;
            }
        }
        let n = rings.len();
        match Shape::new_outline(0, &name, rings, 5.0) {
            Ok(s) => {
                self.start_placing_shape(s, &format!("SVG \"{name}\" ({n} outlines)"));
            }
            Err(e) => self.status = format!("SVG import failed: {e}"),
        }
    }

    fn place(&mut self) {
        if let Some(mut g) = self.placing.take() {
            self.checkpoint();
            g.id = self.doc.alloc_id();
            self.sel = vec![g.id];
            self.status = format!("Placed {}", g.name);
            self.doc.shapes.push(g);
        }
    }

    // ---------------------------------------------------------------- files

    fn new_doc(&mut self) {
        self.checkpoint();
        self.doc = Document::default();
        self.versions.clear();
        self.sel.clear();
        self.path = None;
        self.dirty = false;
        self.status = "New design".into();
    }

    fn open(&mut self) {
        let Some(p) = rfd::FileDialog::new()
            .add_filter("TinkerRust design", &["trd", "json"])
            .pick_file()
        else {
            return;
        };
        match io::load_with_versions(&p) {
            Ok((d, v)) => {
                self.checkpoint();
                self.doc = d;
                self.versions = v;
                self.sel.clear();
                self.status = format!("Opened {}", p.display());
                self.path = Some(p);
                self.dirty = false;
                self.fit_view();
            }
            Err(e) => self.status = format!("Open failed: {e}"),
        }
    }

    fn save(&mut self, save_as: bool) {
        let path = match (&self.path, save_as) {
            (Some(p), false) => p.clone(),
            _ => {
                let Some(p) = rfd::FileDialog::new()
                    .add_filter("TinkerRust design", &["trd"])
                    .set_file_name("design.trd")
                    .save_file()
                else {
                    return;
                };
                p
            }
        };
        match io::save_with_versions(&path, &self.doc, &self.versions) {
            Ok(()) => {
                self.clear_autosave();
                self.status = format!("Saved {}", path.display());
                self.path = Some(path);
                self.dirty = false;
            }
            Err(e) => self.status = format!("Save failed: {e}"),
        }
    }

    fn export_stl(&mut self) {
        self.doc.ensure_meshes();
        let (tris, fixed) = self.repaired_export_tris();
        if tris.is_empty() {
            self.status = "Nothing to export (holes and hidden shapes are skipped).".into();
            return;
        }
        let Some(p) = rfd::FileDialog::new()
            .add_filter("STL", &["stl"])
            .set_file_name("design.stl")
            .save_file()
        else {
            return;
        };
        match io::export_stl(&p, &tris) {
            Ok(()) => {
                self.status = format!("Exported {} triangles to {}", tris.len(), p.display());
                if fixed > 0 {
                    self.status.push_str(&format!(" ({fixed} object(s) had CSG cracks, repaired)"));
                }
            }
            Err(e) => self.status = format!("Export failed: {e}"),
        }
    }

    fn import_stl(&mut self) {
        let Some(p) = rfd::FileDialog::new().add_filter("STL", &["stl"]).pick_file() else {
            return;
        };
        match io::import_stl(&p) {
            Ok(tris) => {
                self.checkpoint();
                let name = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or("Import".into());
                if let Some(id) = self.doc.add_imported(&name, &tris) {
                    self.sel = vec![id];
                    self.status = format!("Imported {} triangles", tris.len());
                }
            }
            Err(e) => self.status = format!("Import failed: {e}"),
        }
    }

    // ---------------------------------------------------------------- input

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.wants_keyboard_input() {
            return;
        }
        let events = ctx.input(|i| i.events.clone());
        for ev in events {
            match ev {
                egui::Event::Copy => self.copy(),
                egui::Event::Cut => {
                    self.copy();
                    self.delete_selected();
                }
                egui::Event::Paste(_) => self.paste(),
                egui::Event::Key { key, pressed: true, modifiers, .. } => self.on_key(key, modifiers),
                _ => {}
            }
        }
    }

    fn on_key(&mut self, key: Key, m: Modifiers) {
        let cmd = m.command;
        let step = if m.shift { self.snap.max(0.1) * 10.0 } else { self.snap.max(0.1) };
        match key {
            Key::Z if cmd && m.shift => self.redo(),
            Key::Z if cmd => self.undo(),
            Key::Y if cmd => self.redo(),
            Key::G if cmd && m.shift => self.ungroup_selected(),
            Key::G if cmd => self.group_selected(),
            Key::D if cmd => self.duplicate(),
            Key::A if cmd => self.select_all(),
            Key::S if cmd => self.save(m.shift),
            Key::O if cmd => self.open(),
            Key::N if cmd => self.new_doc(),
            Key::E if cmd => self.export_stl(),
            Key::L if cmd => self.copilot.focus(),
            Key::Delete | Key::Backspace if self.tool == Tool::Sketch => {
                self.sketch.pop();
            }
            Key::Enter if self.tool == Tool::Sketch => self.finish_sketch(),
            Key::Delete | Key::Backspace => self.delete_selected(),
            Key::Escape => {
                self.sketch.clear();
                if self.tool != Tool::None {
                    self.tool = Tool::None;
                    self.status = "Tool cancelled".into();
                } else if self.placing.take().is_some() {
                    self.status = "Placement cancelled".into();
                } else {
                    self.sel.clear();
                }
            }
            Key::H if !cmd => self.toggle_hole(),
            Key::D if !cmd => self.drop_to_workplane(),
            Key::F if !cmd => self.fit_view(),
            Key::M if !cmd => self.mirror(0),
            Key::W if !cmd => self.set_tool(Tool::Workplane),
            Key::R if !cmd => self.set_tool(Tool::Ruler),
            Key::L if !cmd => self.set_tool(Tool::Align),
            Key::K if !cmd => self.set_tool(Tool::Sketch),
            Key::T if !cmd => self.add_text(),
            Key::ArrowUp | Key::ArrowDown if cmd => {
                let s = if key == Key::ArrowUp { step } else { -step };
                self.nudge(Vec3::new(0.0, 0.0, s));
            }
            Key::ArrowUp | Key::ArrowDown | Key::ArrowLeft | Key::ArrowRight => {
                // move relative to the view direction, snapped to world axes
                let fwd = self.cam.target - self.cam.eye();
                let f = if fwd.x.abs() > fwd.y.abs() {
                    Vec3::new(fwd.x.signum(), 0.0, 0.0)
                } else {
                    Vec3::new(0.0, fwd.y.signum(), 0.0)
                };
                let r = Vec3::new(f.y, -f.x, 0.0);
                let d = match key {
                    Key::ArrowUp => f,
                    Key::ArrowDown => -f,
                    Key::ArrowRight => r,
                    _ => -r,
                };
                self.nudge(d * step);
            }
            _ => {}
        }
    }

    fn pick(&self, view: &View, p: Pos2) -> Option<(u64, f32, Vec3)> {
        let (o, d) = view.ray(p);
        let mut best: Option<(u64, f32, Vec3)> = None;
        for s in &self.doc.shapes {
            if s.hidden {
                continue;
            }
            let inv = s.matrix().inverse();
            let lo = inv.transform_point3(o);
            let ld = inv.transform_vector3(d);
            if let Some(t) = s.mesh().raycast(lo, ld) {
                if best.as_ref().map_or(true, |b| t < b.1) {
                    best = Some((s.id, t, o + d * t));
                }
            }
        }
        best
    }

    fn selection_bbox(&self) -> Option<(Vec3, Vec3)> {
        let mut b = None;
        for id in &self.sel {
            if let Some(s) = self.doc.find(*id) {
                if !s.hidden {
                    b = Some(crate::mesh::bbox_union(b, s.world_bbox()));
                }
            }
        }
        b
    }

    fn compute_handles(&self, view: &View) -> Option<Handles> {
        let (mn, mx) = self.selection_bbox()?;
        let shapes: Vec<&Shape> = self.sel.iter().filter_map(|id| self.doc.find(*id)).collect();
        if shapes.iter().all(|s| s.locked) {
            return None;
        }
        let center = (mn + mx) * 0.5;
        let mut points = Vec::new();
        if shapes.len() == 1 {
            let s = shapes[0];
            let l = s.local_frame();
            let h = s.size;
            for sx in -1..=1 {
                for sy in -1..=1 {
                    if (sx, sy) == (0, 0) {
                        continue;
                    }
                    let p = l.transform_point3(Vec3::new(sx as f32 * h.x / 2.0, sy as f32 * h.y / 2.0, 0.0));
                    if let Some(pp) = view.project(p) {
                        points.push((HandleKind::Corner(sx, sy), pp));
                    }
                }
            }
            if let Some(pp) = view.project(l.transform_point3(Vec3::new(0.0, 0.0, h.z))) {
                points.push((HandleKind::Top, pp));
            }
        }
        if let Some(pp) = view.project(Vec3::new(center.x, center.y, mx.z)) {
            points.push((HandleKind::Lift, pp - vec2(0.0, 34.0)));
        }
        let radius = ((mx - mn).length() * 0.5 * 1.15).max(6.0);
        let mut arcs = Vec::new();
        for axis in 0..3 {
            let (a, u, v) = axis_basis(axis);
            let c = if axis == 2 { Vec3::new(center.x, center.y, mn.z) } else { center };
            let d = view.eye - c;
            let d = d - a * d.dot(a);
            let phi = d.dot(v).atan2(d.dot(u));
            let phi = phi + if axis == 2 { 0.0 } else if axis == 0 { -0.45 } else { 0.45 };
            let pts: Vec<Pos2> = (0..=18)
                .filter_map(|k| {
                    let ang = phi - 0.5 + k as f32 / 18.0;
                    view.project(c + (u * ang.cos() + v * ang.sin()) * radius)
                })
                .collect();
            if pts.len() > 1 {
                arcs.push((axis, pts));
            }
        }
        Some(Handles { points, arcs, center, bbox: (mn, mx), radius })
    }

    fn begin_drag(&mut self, o: Pos2, view: &View, handles: Option<&Handles>, mods: Modifiers) {
        if let Some(h) = handles {
            if let Some(k) = h.hit(o) {
                self.begin_handle_drag(k, o, view, h);
                return;
            }
        }
        if let Some((id, _, hit)) = self.pick(view, o) {
            if !self.sel.contains(&id) {
                if mods.shift {
                    self.sel.push(id);
                } else {
                    self.sel = vec![id];
                }
            }
            self.pending = Some(self.doc.clone());
            let mut changed = false;
            if mods.alt {
                self.duplicate_raw(Vec3::ZERO);
                changed = true;
                self.status = "Alt-drag: duplicated selection".into();
            }
            let starts = self
                .sel
                .iter()
                .filter_map(|id| self.doc.find(*id))
                .filter(|s| !s.locked)
                .map(|s| (s.id, s.pos))
                .collect();
            let others = self
                .doc
                .shapes
                .iter()
                .filter(|s| !s.hidden && !self.sel.contains(&s.id))
                .map(|s| s.world_bbox())
                .collect();
            self.guides.clear();
            self.drag = Drag::Move {
                normal: self.wp.z_axis.truncate(),
                start_hit: hit,
                starts,
                changed,
                sel_box: self.selection_bbox(),
                others,
            };
        } else {
            self.drag = Drag::BoxSelect { start: o, cur: o };
        }
    }

    fn begin_handle_drag(&mut self, k: HandleKind, p: Pos2, view: &View, h: &Handles) {
        let (o, d) = view.ray(p);
        self.pending = Some(self.doc.clone());
        let unlocked: Vec<&Shape> = self
            .sel
            .iter()
            .filter_map(|id| self.doc.find(*id))
            .filter(|s| !s.locked)
            .collect();
        self.drag = match k {
            HandleKind::Corner(sx, sy) => {
                let s = unlocked[0];
                Drag::Resize { id: s.id, sx, sy, start: Xform::of(s), changed: false }
            }
            HandleKind::Top => {
                let s = unlocked[0];
                let dir = s.quat() * Vec3::Z;
                let sp = closest_param(o, d, s.pos, dir).unwrap_or(s.size.z);
                Drag::Height { id: s.id, start: Xform::of(s), offset: sp - s.size.z, changed: false }
            }
            HandleKind::Lift => {
                let origin = Vec3::new(h.center.x, h.center.y, h.bbox.1.z);
                let s0 = closest_param(o, d, origin, Vec3::Z).unwrap_or(0.0);
                Drag::Lift {
                    starts: unlocked.iter().map(|s| (s.id, s.pos.z)).collect(),
                    origin,
                    s0,
                    dz: 0.0,
                    changed: false,
                }
            }
            HandleKind::Rotate(axis) => {
                let center = h.center;
                let center_px = view.project(center).unwrap_or(p);
                let a0 = (p.y - center_px.y).atan2(p.x - center_px.x);
                Drag::Rotate {
                    starts: unlocked.iter().map(|s| (s.id, Xform::of(s))).collect(),
                    axis,
                    center,
                    center_px,
                    last: a0,
                    accum: 0.0,
                    angle: 0.0,
                    radius: h.radius,
                    changed: false,
                }
            }
        };
    }

    fn update_drag(&mut self, p: Pos2, view: &View, mods: Modifiers) {
        let shift = mods.shift;
        let snap = self.snap;
        let (o, d) = view.ray(p);
        let wq = self.wp_rotation();
        let smart = self.wp_is_default() && !mods.command;
        let tol = (self.cam.dist * 0.006).clamp(0.4, 4.0);
        let doc = &mut self.doc;
        match &mut self.drag {
            Drag::Move { normal, start_hit, starts, changed, sel_box, others } => {
                if let Some(hit) = ray_plane(o, d, *start_hit, *normal).or_else(|| ray_plane(o, d, *start_hit, -*normal)) {
                    // move within the workplane, snapping in its own axes
                    let local = wq.inverse() * (hit - *start_hit);
                    let mut delta = wq * Vec3::new(snapv(local.x, snap), snapv(local.y, snap), 0.0);
                    // keep things from flying off to the horizon
                    if delta.length() > 5000.0 {
                        return;
                    }
                    self.guides.clear();
                    if smart {
                        if let Some(b) = sel_box {
                            let (d2, g) = tools::smart_snap(*b, others, delta, tol);
                            delta = d2;
                            self.guides = g;
                        }
                    }
                    for (id, sp) in starts.iter() {
                        if let Some(s) = doc.find_mut(*id) {
                            s.pos = *sp + delta;
                        }
                    }
                    if delta != Vec3::ZERO {
                        *changed = true;
                    }
                }
            }
            Drag::Resize { id, sx, sy, start, changed } => {
                let q = euler_quat(start.rot);
                let l = Mat4::from_rotation_translation(q, start.pos);
                let n = q * Vec3::Z;
                let Some(hit) = ray_plane(o, d, start.pos, n).or_else(|| ray_plane(o, d, start.pos, -n)) else {
                    return;
                };
                let local = l.inverse().transform_point3(hit);
                let sgn = [*sx as f32, *sy as f32];
                let half = [start.size.x / 2.0, start.size.y / 2.0];
                let loc = [local.x, local.y];
                let mut size = start.size;
                let mut c = [0.0f32; 2];
                for k in 0..2 {
                    if sgn[k] != 0.0 {
                        let anchor = -sgn[k] * half[k];
                        let ext = snap_size((loc[k] - anchor) * sgn[k], snap);
                        size[k] = ext;
                        c[k] = anchor + sgn[k] * ext / 2.0;
                    }
                }
                if shift && sgn[0] != 0.0 && sgn[1] != 0.0 {
                    let f = (size.x / start.size.x).max(size.y / start.size.y);
                    size = start.size * f;
                    for k in 0..2 {
                        let anchor = -sgn[k] * half[k];
                        c[k] = anchor + sgn[k] * size[k] / 2.0;
                    }
                }
                if let Some(s) = doc.find_mut(*id) {
                    s.size = size;
                    s.pos = l.transform_point3(Vec3::new(c[0], c[1], 0.0));
                    *changed = true;
                }
            }
            Drag::Height { id, start, offset, changed } => {
                let dir = euler_quat(start.rot) * Vec3::Z;
                if let Some(sp) = closest_param(o, d, start.pos, dir) {
                    let h = snap_size(sp - *offset, snap);
                    if let Some(s) = doc.find_mut(*id) {
                        s.size.z = h;
                        if shift {
                            s.size = start.size * (h / start.size.z);
                        }
                        *changed = true;
                    }
                }
            }
            Drag::Lift { starts, origin, s0, dz, changed } => {
                if let Some(sp) = closest_param(o, d, *origin, Vec3::Z) {
                    *dz = snapv(sp - *s0, snap);
                    for (id, z0) in starts.iter() {
                        if let Some(s) = doc.find_mut(*id) {
                            s.pos.z = z0 + *dz;
                        }
                    }
                    *changed = true;
                }
            }
            Drag::Rotate { starts, axis, center, center_px, last, accum, angle, changed, .. } => {
                let a = (p.y - center_px.y).atan2(p.x - center_px.x);
                let mut da = a - *last;
                while da > std::f32::consts::PI {
                    da -= std::f32::consts::TAU;
                }
                while da < -std::f32::consts::PI {
                    da += std::f32::consts::TAU;
                }
                *accum += da;
                *last = a;
                let (av, _, _) = axis_basis(*axis);
                let facing = av.dot(view.eye - *center) > 0.0;
                let sign = if facing { -1.0 } else { 1.0 };
                let raw = (*accum * sign).to_degrees();
                let deg = if shift { raw.round() } else { (raw / 15.0).round() * 15.0 };
                *angle = deg;
                let q = Quat::from_axis_angle(av, deg.to_radians());
                for (id, x) in starts.iter() {
                    if let Some(s) = doc.find_mut(*id) {
                        s.set_quat(q * euler_quat(x.rot));
                        s.pos = *center + q * (x.pos - *center);
                    }
                }
                *changed = true;
            }
            Drag::BoxSelect { cur, .. } => *cur = p,
            Drag::None | Drag::Orbit | Drag::Pan => {}
        }
    }

    fn end_drag(&mut self, view: &View, shift: bool) {
        self.guides.clear();
        let drag = std::mem::replace(&mut self.drag, Drag::None);
        match drag {
            Drag::BoxSelect { start, cur } => {
                let r = Rect::from_two_pos(start, cur);
                if r.area() > 16.0 {
                    if !shift {
                        self.sel.clear();
                    }
                    for s in &self.doc.shapes {
                        if s.hidden || self.sel.contains(&s.id) {
                            continue;
                        }
                        let (mn, mx) = s.world_bbox();
                        if view.project((mn + mx) * 0.5).is_some_and(|p| r.contains(p)) {
                            self.sel.push(s.id);
                        }
                    }
                    self.status = format!("{} shape(s) selected", self.sel.len());
                }
            }
            Drag::Move { changed, .. }
            | Drag::Resize { changed, .. }
            | Drag::Height { changed, .. }
            | Drag::Lift { changed, .. }
            | Drag::Rotate { changed, .. } => {
                if changed {
                    self.commit_pending();
                } else {
                    self.pending = None;
                }
            }
            Drag::None | Drag::Orbit | Drag::Pan => {}
        }
    }

    fn click(&mut self, p: Pos2, view: &View, handles: Option<&Handles>, shift: bool) {
        if handles.is_some_and(|h| h.hit(p).is_some()) {
            return;
        }
        match self.pick(view, p) {
            Some((id, _, _)) => {
                if shift {
                    if let Some(i) = self.sel.iter().position(|x| *x == id) {
                        self.sel.remove(i);
                    } else {
                        self.sel.push(id);
                    }
                } else {
                    self.sel = vec![id];
                }
            }
            None => {
                if !shift {
                    self.sel.clear();
                }
            }
        }
    }

    fn update_placing(&mut self, p: Pos2, view: &View) {
        if !self.wp_is_default() {
            let snap = self.snap;
            if let Some(l) = self.wp_hit_local(view, p) {
                let w = self.wp.transform_point3(Vec3::new(snapv(l.x, snap), snapv(l.y, snap), 0.0));
                let q = self.wp_rotation();
                if let Some(g) = &mut self.placing {
                    g.pos = w;
                    g.set_quat(q);
                }
            }
            return;
        }
        if let Some(g) = &mut self.placing {
            g.rot = Vec3::ZERO;
        }
        let (o, d) = view.ray(p);
        let hit = self
            .pick(view, p)
            .map(|h| h.2)
            .or_else(|| ray_plane(o, d, Vec3::ZERO, Vec3::Z));
        let snap = self.snap;
        if let (Some(h), Some(g)) = (hit, &mut self.placing) {
            g.pos = Vec3::new(snapv(h.x, snap), snapv(h.y, snap), if h.z.abs() < 1e-3 { 0.0 } else { h.z });
        }
    }

    // ---------------------------------------------------------------- viewport

    fn viewport(&mut self, ui: &mut egui::Ui) {
        let rect = ui.max_rect();
        let resp = ui.allocate_rect(rect, Sense::click_and_drag());
        let (hover, scroll, mods, press_origin) = ui.input(|i| {
            (i.pointer.hover_pos(), i.smooth_scroll_delta.y, i.modifiers, i.pointer.press_origin())
        });
        let hover = hover.filter(|p| rect.contains(*p));

        // camera navigation
        if resp.hovered() && scroll != 0.0 {
            self.cam.zoom(scroll);
        }
        if resp.drag_started_by(PointerButton::Secondary) {
            self.drag = if mods.shift { Drag::Pan } else { Drag::Orbit };
        }
        if resp.drag_started_by(PointerButton::Middle) {
            self.drag = Drag::Pan;
        }
        if resp.dragged() {
            let d = resp.drag_delta();
            match self.drag {
                Drag::Orbit => self.cam.orbit(d.x, d.y),
                Drag::Pan => self.cam.pan(d.x, d.y, rect.height()),
                _ => {}
            }
        }

        let view = self.cam.view(rect);
        let handles = self.compute_handles(&view);

        if self.placing.is_some() {
            if let Some(p) = hover {
                self.update_placing(p, &view);
            }
            if resp.clicked() {
                self.place();
            }
        } else {
            if resp.drag_started_by(PointerButton::Primary) {
                if let Some(o) = press_origin {
                    self.begin_drag(o, &view, handles.as_ref(), mods);
                }
            }
            if resp.dragged_by(PointerButton::Primary) {
                if let Some(p) = resp.interact_pointer_pos() {
                    self.update_drag(p, &view, mods);
                }
            }
            if resp.clicked() {
                if let Some(p) = resp.interact_pointer_pos() {
                    if !self.tool_click(p, &view) {
                        self.click(p, &view, handles.as_ref(), mods.shift);
                    }
                }
            }
        }
        if resp.drag_stopped() {
            self.end_drag(&view, mods.shift);
        }

        // hover feedback
        self.hovered = None;
        self.hovered_handle = None;
        if matches!(self.drag, Drag::None) && self.placing.is_none() {
            if let Some(p) = hover {
                if let Some(k) = handles.as_ref().and_then(|h| h.hit(p)) {
                    self.hovered_handle = Some(k);
                    ui.ctx().set_cursor_icon(match k {
                        HandleKind::Corner(sx, sy) if sx * sy > 0 => CursorIcon::ResizeNeSw,
                        HandleKind::Corner(sx, sy) if sx * sy < 0 => CursorIcon::ResizeNwSe,
                        HandleKind::Corner(0, _) | HandleKind::Top | HandleKind::Lift => CursorIcon::ResizeVertical,
                        HandleKind::Corner(..) => CursorIcon::ResizeHorizontal,
                        HandleKind::Rotate(_) => CursorIcon::Alias,
                    });
                } else if let Some((id, _, _)) = self.pick(&view, p) {
                    self.hovered = Some(id);
                    ui.ctx().set_cursor_icon(CursorIcon::Move);
                }
            }
        } else if matches!(self.drag, Drag::Move { .. }) {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        }
        if matches!(self.tool, Tool::Workplane | Tool::Ruler) && hover.is_some() {
            ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
        }

        // 3D scene
        let mut items = Vec::new();
        for s in &self.doc.shapes {
            if s.hidden {
                continue;
            }
            let selected = self.sel.contains(&s.id);
            let highlight = if selected {
                0.16
            } else if self.hovered == Some(s.id) {
                0.07
            } else {
                0.0
            };
            items.push(DrawItem {
                mesh: s.mesh().clone(),
                model: s.matrix(),
                color: [s.color[0], s.color[1], s.color[2], 1.0],
                vcolor: s.uses_vertex_colors(),
                hole: s.hole,
                highlight,
            });
        }
        if let Some(g) = &self.placing {
            if hover.is_some() {
                items.push(DrawItem {
                    mesh: g.mesh().clone(),
                    model: g.matrix(),
                    color: [g.color[0], g.color[1], g.color[2], 0.55],
                    vcolor: false,
                    hole: g.hole,
                    highlight: 0.0,
                });
            }
        }
        items.extend(self.print_items());
        let frame = FrameData {
            vp: view.vp,
            eye: view.eye,
            items,
            grid_half: if self.wp_is_default() { self.grid_half } else { (self.grid_half * 0.5).max(40.0) },
            grid_model: self.wp,
            grid_custom: !self.wp_is_default(),
        };
        let renderer = self.renderer.clone();
        let cb = eframe::egui_glow::CallbackFn::new(move |_info, painter| {
            if let Ok(mut r) = renderer.lock() {
                r.paint(painter.gl(), &frame);
            }
        });
        ui.painter().add(egui::PaintCallback { rect, callback: Arc::new(cb) });
        self.lib.view_rect = rect;

        let handles = self.compute_handles(&view);
        let painter = ui.painter_at(rect);
        self.draw_overlay(&painter, &view, handles.as_ref(), hover);
    }

    fn draw_local_box(&self, painter: &egui::Painter, view: &View, s: &Shape, color: Color32) {
        let l = s.local_frame();
        let h = s.size;
        let corner = |i: usize| {
            let x = if i & 1 == 0 { -0.5 } else { 0.5 } * h.x;
            let y = if i & 2 == 0 { -0.5 } else { 0.5 } * h.y;
            let z = if i & 4 == 0 { 0.0 } else { h.z };
            view.project(l.transform_point3(Vec3::new(x, y, z)))
        };
        let pts: Vec<Option<Pos2>> = (0..8).map(corner).collect();
        let edges = [
            (0, 1), (1, 3), (3, 2), (2, 0), (4, 5), (5, 7), (7, 6), (6, 4), (0, 4), (1, 5), (2, 6), (3, 7),
        ];
        for (a, b) in edges {
            if let (Some(a), Some(b)) = (pts[a], pts[b]) {
                painter.line_segment([a, b], Stroke::new(1.2_f32, color));
            }
        }
    }

    fn draw_overlay(&self, painter: &egui::Painter, view: &View, handles: Option<&Handles>, hover: Option<Pos2>) {
        let rect = view.rect;
        self.draw_backdrops(painter, view);
        self.draw_bed(painter, view);
        for id in &self.sel {
            if let Some(s) = self.doc.find(*id) {
                if !s.hidden {
                    let col = if s.locked { Color32::GRAY } else { SEL_COLOR };
                    self.draw_local_box(painter, view, s, col);
                }
            }
        }

        let active_rot = match &self.drag {
            Drag::Rotate { axis, .. } => Some(*axis),
            _ => None,
        };

        if let Some(h) = handles {
            // full protractor ring while rotating
            if let Drag::Rotate { axis, center, radius, angle, .. } = &self.drag {
                let (_, u, v) = axis_basis(*axis);
                let ring: Vec<Pos2> = (0..=72)
                    .filter_map(|k| {
                        let a = k as f32 / 72.0 * std::f32::consts::TAU;
                        view.project(*center + (u * a.cos() + v * a.sin()) * *radius)
                    })
                    .collect();
                painter.add(egui::Shape::line(ring, Stroke::new(1.5_f32, AXIS_COLORS[*axis].gamma_multiply(0.6))));
                for k in 0..24 {
                    let a = k as f32 / 24.0 * std::f32::consts::TAU;
                    let dir = u * a.cos() + v * a.sin();
                    if let (Some(p0), Some(p1)) = (
                        view.project(*center + dir * *radius),
                        view.project(*center + dir * *radius * 0.93),
                    ) {
                        painter.line_segment([p0, p1], Stroke::new(1.0_f32, AXIS_COLORS[*axis]));
                    }
                }
                if let Some(c) = view.project(*center) {
                    painter.text(
                        c,
                        Align2::CENTER_CENTER,
                        format!("{angle:.0}°"),
                        FontId::proportional(22.0),
                        Color32::BLACK,
                    );
                }
            } else {
                for (axis, pts) in &h.arcs {
                    let hov = self.hovered_handle == Some(HandleKind::Rotate(*axis)) || active_rot == Some(*axis);
                    let col = AXIS_COLORS[*axis];
                    painter.add(egui::Shape::line(
                        pts.clone(),
                        Stroke::new(if hov { 6.0 } else { 3.5_f32 }, if hov { shade(col, 1.2) } else { col }),
                    ));
                    for end in [pts[0], *pts.last().unwrap()] {
                        painter.circle_filled(end, if hov { 5.0 } else { 3.5 }, col);
                    }
                }
            }

            if !matches!(self.drag, Drag::Rotate { .. }) {
                for (k, p) in &h.points {
                    let hov = self.hovered_handle == Some(*k);
                    match k {
                        HandleKind::Corner(sx, sy) => {
                            let corner = *sx != 0 && *sy != 0;
                            let sz = if corner { 10.0 } else { 8.0 };
                            let fill = if hov {
                                SEL_COLOR
                            } else if corner {
                                Color32::WHITE
                            } else {
                                Color32::from_gray(30)
                            };
                            let r = Rect::from_center_size(*p, vec2(sz, sz));
                            painter.rect_filled(r, 1.0, fill);
                            painter.rect_stroke(r, 1.0, Stroke::new(1.0_f32, Color32::from_gray(40)), StrokeKind::Outside);
                        }
                        HandleKind::Top => {
                            let r = Rect::from_center_size(*p, vec2(10.0, 10.0));
                            painter.rect_filled(r, 1.0, if hov { SEL_COLOR } else { Color32::WHITE });
                            painter.rect_stroke(r, 1.0, Stroke::new(1.0_f32, Color32::from_gray(40)), StrokeKind::Outside);
                        }
                        HandleKind::Lift => {
                            let col = if hov { SEL_COLOR } else { Color32::from_gray(25) };
                            let tri = vec![*p + vec2(0.0, -9.0), *p + vec2(7.0, 6.0), *p + vec2(-7.0, 6.0)];
                            painter.add(egui::Shape::convex_polygon(tri, col, Stroke::NONE));
                            painter.line_segment([*p + vec2(0.0, 6.0), *p + vec2(0.0, 26.0)], Stroke::new(1.0_f32, col));
                        }
                        HandleKind::Rotate(_) => {}
                    }
                }
            }
        }

        // live dimension / value labels
        let label_at = hover.unwrap_or(rect.center()) + vec2(16.0, -18.0);
        let mut label = None;
        match &self.drag {
            Drag::Resize { id, .. } | Drag::Height { id, .. } => {
                if let Some(s) = self.doc.find(*id) {
                    label = Some(format!("{:.2} x {:.2} x {:.2} mm", s.size.x, s.size.y, s.size.z));
                }
            }
            Drag::Lift { dz, starts, .. } => {
                let z = starts.first().map(|(_, z)| z + dz).unwrap_or(0.0);
                label = Some(format!("Z = {z:.2} mm"));
            }
            Drag::Move { starts, .. } => {
                if let Some(s) = starts.first().and_then(|(id, _)| self.doc.find(*id)) {
                    label = Some(format!("X {:.2}  Y {:.2}", s.pos.x, s.pos.y));
                }
            }
            _ => {
                if let (Some(HandleKind::Corner(..) | HandleKind::Top), [id]) = (self.hovered_handle, self.sel.as_slice()) {
                    if let Some(s) = self.doc.find(*id) {
                        label = Some(format!("{:.2} x {:.2} x {:.2} mm", s.size.x, s.size.y, s.size.z));
                    }
                }
            }
        }
        if let Some(text) = label {
            let galley = painter.layout_no_wrap(text, FontId::proportional(13.0), Color32::BLACK);
            let r = Rect::from_min_size(label_at, galley.size()).expand(4.0);
            painter.rect_filled(r, 3.0, Color32::from_white_alpha(230));
            painter.rect_stroke(r, 3.0, Stroke::new(1.0_f32, Color32::from_gray(160)), StrokeKind::Inside);
            painter.galley(label_at, galley, Color32::BLACK);
        }

        if let Drag::BoxSelect { start, cur } = &self.drag {
            let r = Rect::from_two_pos(*start, *cur);
            painter.rect_filled(r, 0.0, SEL_COLOR.gamma_multiply(0.12));
            painter.rect_stroke(r, 0.0, Stroke::new(1.0_f32, SEL_COLOR), StrokeKind::Inside);
        }

        // axis gizmo
        let origin = rect.left_bottom() + vec2(48.0, -48.0);
        painter.circle_filled(origin, 40.0, Color32::from_white_alpha(150));
        let mut axes: Vec<(usize, f32)> = (0..3).map(|i| (i, axis_basis(i).0.dot(view.fwd))).collect();
        axes.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());
        for (i, _) in axes {
            let a = axis_basis(i).0;
            let tip = origin + vec2(a.dot(view.right), -a.dot(view.up)) * 30.0;
            painter.line_segment([origin, tip], Stroke::new(2.5_f32, AXIS_COLORS[i]));
            painter.text(tip, Align2::CENTER_CENTER, ["X", "Y", "Z"][i], FontId::proportional(13.0), AXIS_COLORS[i]);
        }

        self.draw_tools_overlay(painter, view, hover);

        if self.doc.shapes.is_empty() && self.placing.is_none() {
            painter.text(
                rect.center_top() + vec2(0.0, 30.0),
                Align2::CENTER_CENTER,
                "Pick a shape from the left panel and click on the workplane",
                FontId::proportional(16.0),
                Color32::from_gray(90),
            );
        }
    }

    // ---------------------------------------------------------------- panels

    fn menu_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("menu").show(ctx, |ui| {
            egui::menu::bar(ui, |ui| {
                ui.menu_button("File", |ui| {
                    let item = |ui: &mut egui::Ui, label: &str, sc: &str| {
                        let r = ui.add(egui::Button::new(label).shortcut_text(sc)).clicked();
                        if r {
                            ui.close_menu();
                        }
                        r
                    };
                    if item(ui, "New", "Ctrl+N") {
                        self.new_doc();
                    }
                    ui.menu_button("New from template", |ui| self.templates_menu(ui));
                    if item(ui, "Open...", "Ctrl+O") {
                        self.open();
                    }
                    if item(ui, "Save", "Ctrl+S") {
                        self.save(false);
                    }
                    if item(ui, "Save As...", "Ctrl+Shift+S") {
                        self.save(true);
                    }
                    if item(ui, "Versions...", "") {
                        self.lib.versions_open = true;
                    }
                    ui.separator();
                    if item(ui, "Import STL...", "") {
                        self.import_stl();
                    }
                    if item(ui, "Import SVG...", "") {
                        self.import_svg(None, None);
                    }
                    if item(ui, "Pictures to parts...", "") {
                        self.mv.open = true;
                    }
                    if item(ui, "Export STL...", "Ctrl+E") {
                        self.export_stl();
                    }
                    if item(ui, "Export 3MF...", "") {
                        self.export_3mf();
                    }
                    if item(ui, "Export share bundle...", "") {
                        let ctx = ui.ctx().clone();
                        self.export_share_bundle(&ctx);
                    }
                    ui.separator();
                    if item(ui, "Quit", "") {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
                ui.menu_button("Edit", |ui| {
                    let item = |ui: &mut egui::Ui, label: &str, sc: &str, en: bool| {
                        let r = ui.add_enabled(en, egui::Button::new(label).shortcut_text(sc)).clicked();
                        if r {
                            ui.close_menu();
                        }
                        r
                    };
                    let has = !self.sel.is_empty();
                    if item(ui, "Undo", "Ctrl+Z", !self.undo.is_empty()) {
                        self.undo();
                    }
                    if item(ui, "Redo", "Ctrl+Y", !self.redo.is_empty()) {
                        self.redo();
                    }
                    ui.separator();
                    if item(ui, "Copy", "Ctrl+C", has) {
                        self.copy();
                    }
                    if item(ui, "Paste", "Ctrl+V", !self.clipboard.is_empty()) {
                        self.paste();
                    }
                    if item(ui, "Duplicate", "Ctrl+D", has) {
                        self.duplicate();
                    }
                    if item(ui, "Delete", "Del", has) {
                        self.delete_selected();
                    }
                    ui.separator();
                    if item(ui, "Select All", "Ctrl+A", true) {
                        self.select_all();
                    }
                    if item(ui, "Group", "Ctrl+G", self.sel.len() >= 2) {
                        self.group_selected();
                    }
                    if item(ui, "Ungroup", "Ctrl+Shift+G", has) {
                        self.ungroup_selected();
                    }
                    if item(ui, "Toggle Hole/Solid", "H", has) {
                        self.toggle_hole();
                    }
                    if item(ui, "Drop to Workplane", "D", has) {
                        self.drop_to_workplane();
                    }
                });
                ui.menu_button("View", |ui| {
                    let views: [(&str, f32, f32); 6] = [
                        ("Home", -62.0, 32.0),
                        ("Top", -90.0, 89.0),
                        ("Front", -90.0, 0.0),
                        ("Back", 90.0, 0.0),
                        ("Right", 0.0, 0.0),
                        ("Left", 180.0, 0.0),
                    ];
                    for (name, yaw, pitch) in views {
                        if ui.button(name).clicked() {
                            self.cam.set_angles(yaw, pitch);
                            if name == "Home" {
                                self.cam.target = Vec3::ZERO;
                                self.cam.dist = 280.0;
                            }
                            ui.close_menu();
                        }
                    }
                    ui.separator();
                    if ui.add(egui::Button::new("Fit to Selection").shortcut_text("F")).clicked() {
                        self.fit_view();
                        ui.close_menu();
                    }
                    ui.checkbox(&mut self.cam.ortho, "Orthographic");
                });
                ui.menu_button("Print", |ui| self.print_menu(ui));
                ui.menu_button("Help", |ui| {
                    ui.label(HELP);
                });
            });
        });
    }

    fn toolbar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("toolbar").show(ctx, |ui| {
            ui.add_space(3.0);
            ui.horizontal_wrapped(|ui| {
                let has = !self.sel.is_empty();
                let mut action = None;
                if ui.add_enabled(!self.undo.is_empty(), egui::Button::new("Undo")).on_hover_text("Ctrl+Z").clicked() {
                    self.undo();
                }
                if ui.add_enabled(!self.redo.is_empty(), egui::Button::new("Redo")).on_hover_text("Ctrl+Y").clicked() {
                    self.redo();
                }
                ui.separator();
                if ui.add_enabled(self.sel.len() >= 2, egui::Button::new("Group")).on_hover_text("Ctrl+G - combine; holes cut solids").clicked() {
                    action = Some(Action::Group);
                }
                if ui.add_enabled(has, egui::Button::new("Ungroup")).on_hover_text("Ctrl+Shift+G").clicked() {
                    action = Some(Action::Ungroup);
                }
                if ui.add_enabled(has, egui::Button::new("Duplicate")).on_hover_text("Ctrl+D (or Alt-drag)").clicked() {
                    action = Some(Action::Duplicate);
                }
                if ui.add_enabled(has, egui::Button::new("Delete")).on_hover_text("Del").clicked() {
                    action = Some(Action::Delete);
                }
                ui.separator();
                for (i, n) in ["Mirror X", "Mirror Y", "Mirror Z"].iter().enumerate() {
                    if ui.add_enabled(has, egui::Button::new(*n)).clicked() {
                        action = Some(Action::Mirror(i));
                    }
                }
                if ui.add_enabled(has, egui::Button::new("Drop")).on_hover_text("D - drop to workplane").clicked() {
                    action = Some(Action::Drop);
                }
                ui.separator();
                if ui.button("Home").clicked() {
                    self.cam = Camera { ortho: self.cam.ortho, ..Camera::default() };
                }
                if ui.button("Fit").on_hover_text("F").clicked() {
                    self.fit_view();
                }
                if ui.button("Top").clicked() {
                    self.cam.set_angles(-90.0, 89.0);
                }
                if ui.button("Front").clicked() {
                    self.cam.set_angles(-90.0, 0.0);
                }
                if ui.button("Right").clicked() {
                    self.cam.set_angles(0.0, 0.0);
                }
                ui.toggle_value(&mut self.cam.ortho, "Ortho");
                ui.separator();
                for (t, label, tip) in [
                    (Tool::Workplane, "Workplane", "W: click a face to build on it; click empty space to reset"),
                    (Tool::Ruler, "Ruler", "R: place a ruler, then edit exact distances in the Inspector"),
                    (Tool::Align, "Align", "L: click dots to align the selected objects"),
                ] {
                    if ui.selectable_label(self.tool == t, label).on_hover_text(tip).clicked() {
                        self.set_tool(t);
                    }
                }
                if !self.wp_is_default() && ui.small_button("Reset WP").on_hover_text("Put the workplane back on the ground").clicked() {
                    self.wp = Mat4::IDENTITY;
                }
                ui.separator();
                if ui.button("Export STL").clicked() {
                    self.export_stl();
                }
                if ui.selectable_label(self.plate.open, "Plate").on_hover_text("Lay the parts out on the printer's bed; copies, more plates, 3MF per plate, slicing").clicked() {
                    self.plate.open = !self.plate.open;
                }
                if ui.selectable_label(self.printer.open, "Printer").on_hover_text("The printer on the local network: live status; on a Centauri Carbon 2 also pause, resume, stop and print history").clicked() {
                    self.printer.open = !self.printer.open;
                }
                if ui.selectable_label(self.camera.open, "Camera").on_hover_text("The Centauri Carbon 2's chamber camera, snapshots and the optional print check").clicked() {
                    self.camera.open = !self.camera.open;
                }
                ui.separator();
                if ui
                    .selectable_label(self.mv.open, "Pictures to parts")
                    .on_hover_text("Rebuild a real object from 1-9 photos or sketches")
                    .clicked()
                {
                    self.mv.open = !self.mv.open;
                }
                if ui
                    .selectable_label(self.copilot.open, "✨ AI Copilot")
                    .on_hover_text("Build and edit with AI (Ctrl+L)")
                    .clicked()
                {
                    if self.copilot.open {
                        self.copilot.open = false;
                    } else {
                        self.copilot.focus();
                    }
                }
                if let Some(a) = action {
                    self.run_action(a);
                }
            });
            ui.add_space(2.0);
        });
    }

    fn run_action(&mut self, a: Action) {
        match a {
            Action::Mirror(i) => self.mirror(i),
            Action::Drop => self.drop_to_workplane(),
            Action::Align(axis, mode) => self.align(axis, mode),
            Action::Group => self.group_selected(),
            Action::Ungroup => self.ungroup_selected(),
            Action::Duplicate => self.duplicate(),
            Action::Delete => self.delete_selected(),
            Action::Distribute(axis) => self.distribute(axis),
            Action::AutoOrient => self.auto_orient_selected(),
            Action::Split => self.open_split(),
        }
    }

    fn palette(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("palette").resizable(false).exact_width(196.0).show(ctx, |ui| {
            ui.add_space(4.0);
            ui.heading("Basic Shapes");
            ui.add_space(4.0);
            let mut chosen = None;
            egui::Grid::new("palette_grid").spacing(vec2(6.0, 6.0)).show(ui, |ui| {
                for (i, d) in PALETTE.iter().enumerate() {
                    let (r, resp) = ui.allocate_exact_size(vec2(88.0, 70.0), Sense::click());
                    let active = self.placing.as_ref().is_some_and(|p| {
                        p.name == d.label.replace("Cyl.", "Cylinder") && p.hole == d.hole
                    });
                    let bg = if active {
                        Color32::from_rgb(200, 225, 255)
                    } else if resp.hovered() {
                        Color32::from_gray(232)
                    } else {
                        Color32::from_gray(246)
                    };
                    let p = ui.painter();
                    p.rect_filled(r, 6.0, bg);
                    p.rect_stroke(r, 6.0, Stroke::new(1.0_f32, Color32::from_gray(210)), StrokeKind::Inside);
                    let icon = Rect::from_center_size(r.center() - vec2(0.0, 8.0), vec2(40.0, 36.0));
                    draw_icon(p, icon, d.kind, if d.hole { Color32::from_gray(150) } else { c32(d.color) }, d.hole);
                    p.text(r.center_bottom() - vec2(0.0, 9.0), Align2::CENTER_CENTER, d.label, FontId::proportional(12.0), Color32::from_gray(40));
                    if resp.on_hover_text(format!("Add {}", d.label)).clicked() {
                        chosen = Some(i);
                    }
                    if i % 2 == 1 {
                        ui.end_row();
                    }
                }
            });
            if let Some(i) = chosen {
                self.start_placing(&PALETTE[i]);
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("  Text  ").on_hover_text("T: extruded 3D text").clicked() {
                    self.add_text();
                }
                if ui
                    .selectable_label(self.tool == Tool::Sketch, " Sketch ")
                    .on_hover_text("K: click points on the workplane, click the first point (or Enter) to extrude")
                    .clicked()
                {
                    self.set_tool(Tool::Sketch);
                }
                if ui.button(" SVG... ").on_hover_text("Import an SVG drawing as an extruded shape").clicked() {
                    self.import_svg(None, None);
                }
            });
            ui.add_space(6.0);
            ui.label(egui::RichText::new("Generators").strong());
            let mut gen_pick = None;
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                for g in crate::generators::GenKind::ALL {
                    if ui.button(g.label()).on_hover_text(g.tip()).clicked() {
                        gen_pick = Some(g);
                    }
                }
            });
            if let Some(g) = gen_pick {
                self.add_generator(g);
            }
            ui.add_space(4.0);
            self.library_palette(ui);
            ui.add_space(8.0);
            ui.separator();
            ui.heading("Objects");
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                let mut clicked = None;
                let mut toggle_hide = None;
                for s in self.doc.shapes.iter().rev() {
                    ui.horizontal(|ui| {
                        let eye = if s.hidden { "( )" } else { "(o)" };
                        if ui.small_button(eye).on_hover_text("Show/hide").clicked() {
                            toggle_hide = Some(s.id);
                        }
                        let (sw, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                        ui.painter().rect_filled(sw, 2.0, if s.hole { Color32::from_gray(150) } else { c32(s.color) });
                        let mut text = s.name.clone();
                        if s.hole {
                            text.push_str(" (hole)");
                        }
                        if s.locked {
                            text.push_str(" [locked]");
                        }
                        if ui.selectable_label(self.sel.contains(&s.id), text).clicked() {
                            clicked = Some(s.id);
                        }
                    });
                }
                if let Some(id) = toggle_hide {
                    self.checkpoint();
                    if let Some(s) = self.doc.find_mut(id) {
                        s.hidden = !s.hidden;
                    }
                    self.sel.retain(|x| *x != id);
                }
                if let Some(id) = clicked {
                    if ui.input(|i| i.modifiers.shift || i.modifiers.command) {
                        if let Some(i) = self.sel.iter().position(|x| *x == id) {
                            self.sel.remove(i);
                        } else {
                            self.sel.push(id);
                        }
                    } else {
                        self.sel = vec![id];
                    }
                }
            });
        });
    }

    fn inspector(&mut self, ctx: &egui::Context) {
        egui::SidePanel::right("inspector").resizable(false).exact_width(262.0).show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| self.inspector_contents(ui));
        });
    }

    fn inspector_contents(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        if self.sel.is_empty() {
            ui.heading("Inspector");
            ui.separator();
            ui.label("Nothing selected.");
            ui.add_space(8.0);
            ui.label(egui::RichText::new(HELP).size(12.0).color(Color32::from_gray(80)));
            return;
        }
        let before = self.doc.clone();
        let mut changed = false;
        let mut action: Option<Action> = None;

        if self.sel.len() == 1 {
            let id = self.sel[0];
            let Some(s) = self.doc.find_mut(id) else { return };
            ui.horizontal(|ui| {
                ui.heading("Shape");
                ui.add(egui::TextEdit::singleline(&mut s.name).desired_width(150.0))
                    .changed()
                    .then(|| changed = true);
            });
            ui.separator();
            ui.horizontal(|ui| {
                if ui.selectable_label(!s.hole, "  Solid  ").clicked() && s.hole {
                    s.hole = false;
                    changed = true;
                }
                if ui.selectable_label(s.hole, "  Hole  ").clicked() && !s.hole {
                    s.hole = true;
                    changed = true;
                }
            });
            if !s.hole {
                ui.horizontal(|ui| {
                    ui.label("Color");
                    if ui.color_edit_button_rgb(&mut s.color).changed() {
                        changed = true;
                    }
                    if s.is_group() && ui.checkbox(&mut s.multicolor, "Multicolor").changed() {
                        changed = true;
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(3.0, 3.0);
                    for c in SWATCHES {
                        let (r, resp) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::click());
                        ui.painter().rect_filled(r, 3.0, c32(*c));
                        ui.painter().rect_stroke(r, 3.0, Stroke::new(1.0_f32, Color32::from_gray(150)), StrokeKind::Inside);
                        if resp.clicked() {
                            s.color = *c;
                            s.multicolor = false;
                            changed = true;
                        }
                    }
                });
            }
            ui.add_space(6.0);
            egui::Grid::new("xform").num_columns(4).spacing(vec2(6.0, 4.0)).show(ui, |ui| {
                ui.label("");
                for (i, a) in ["X", "Y", "Z"].iter().enumerate() {
                    ui.colored_label(AXIS_COLORS[i], *a);
                }
                ui.end_row();
                ui.label("Position");
                for k in 0..3 {
                    changed |= ui.add(egui::DragValue::new(&mut s.pos[k]).speed(0.25).max_decimals(2)).changed();
                }
                ui.end_row();
                ui.label("Size");
                for k in 0..3 {
                    changed |= ui
                        .add(egui::DragValue::new(&mut s.size[k]).speed(0.25).range(0.01..=5000.0).max_decimals(2))
                        .changed();
                }
                ui.end_row();
                ui.label("Rotation");
                for k in 0..3 {
                    changed |= ui
                        .add(egui::DragValue::new(&mut s.rot[k]).speed(1.0).range(-360.0..=360.0).suffix("°").max_decimals(1))
                        .changed();
                }
                ui.end_row();
            });
            ui.add_space(4.0);
            let mut mesh_dirty = false;
            if let ShapeKind::Prim { kind, sides, ratio } = &mut s.kind {
                if let Some((label, lo, hi)) = kind.sides_param() {
                    mesh_dirty |= ui.add(egui::Slider::new(sides, lo..=hi).text(label)).changed();
                }
                if let Some((label, lo, hi)) = kind.ratio_param() {
                    mesh_dirty |= ui.add(egui::Slider::new(ratio, lo..=hi).text(label).max_decimals(2)).changed();
                }
            }
            let mut text_dirty = false;
            let mut gen_dirty: Option<Vec<f32>> = None;
            match &mut s.kind {
                ShapeKind::Text { text, font } => {
                    ui.horizontal(|ui| {
                        ui.label("Text");
                        text_dirty |= ui.add(egui::TextEdit::singleline(text).desired_width(190.0)).changed();
                    });
                    let shown = crate::outline::FONTS
                        .iter()
                        .find(|(_, f)| f == font)
                        .map(|(n, _)| n.to_string())
                        .unwrap_or_else(|| font.clone());
                    egui::ComboBox::from_label("Font").selected_text(shown).show_ui(ui, |ui| {
                        for (n, f) in crate::outline::FONTS {
                            text_dirty |= ui.selectable_value(font, f.to_string(), *n).changed();
                        }
                    });
                }
                ShapeKind::Outline { rings } => {
                    ui.label(format!("Extruded outline: {} closed rings", rings.len()));
                }
                ShapeKind::Gen { gen, params } => {
                    let g = *gen;
                    ui.label(egui::RichText::new(format!("{} settings (mm)", g.label())).strong());
                    let old = params.clone();
                    egui::Grid::new("gen_params").num_columns(2).spacing(vec2(8.0, 4.0)).show(ui, |ui| {
                        for (i, d) in g.params().iter().enumerate() {
                            if params.len() <= i {
                                params.push(d.default);
                            }
                            ui.label(d.label);
                            let dv = egui::DragValue::new(&mut params[i]).range(d.min..=d.max);
                            let dv = if d.int { dv.speed(0.1).max_decimals(0) } else { dv.speed(0.05).max_decimals(2) };
                            if ui.add(dv).changed() {
                                params[i] = crate::generators::clamp_param(d, params[i]);
                                gen_dirty = Some(old.clone());
                            }
                            ui.end_row();
                        }
                    });
                    if ui.small_button("Reset settings").clicked() {
                        *params = g.defaults();
                        gen_dirty = Some(old);
                    }
                }
                _ => {}
            }
            if let Some(old) = gen_dirty {
                if let ShapeKind::Gen { gen, params } = &s.kind {
                    let (g, p) = (*gen, params.clone());
                    match crate::generators::gen_mesh(g, &p) {
                        Ok((_, new_ext)) => {
                            // keep any stretching the user applied on top of the natural size
                            let scale = crate::generators::gen_mesh(g, &old).map(|r| s.size / r.1).unwrap_or(Vec3::ONE);
                            s.size = (new_ext * scale).max(Vec3::splat(0.1));
                            self.status.clear();
                        }
                        Err(e) => self.status = format!("{}: {e}", g.label()),
                    }
                    s.invalidate();
                    s.ensure_mesh();
                    changed = true;
                }
            }
            if text_dirty {
                s.invalidate();
                s.ensure_mesh();
                // keep letter proportions: width follows the new text at the same height
                if let Some(a) = s.text_aspect() {
                    s.size.x = (s.size.y * a).max(0.1);
                }
                changed = true;
            }
            if mesh_dirty {
                s.invalidate();
                s.ensure_mesh();
                changed = true;
            }
            ui.horizontal(|ui| {
                changed |= ui.checkbox(&mut s.locked, "Locked").changed();
                changed |= ui.checkbox(&mut s.hidden, "Hidden").changed();
            });
            if !s.hole {
                ui.horizontal(|ui| {
                    if ui.button("Auto-orient").on_hover_text("Turn it so it needs the least support").clicked() {
                        action = Some(Action::AutoOrient);
                    }
                    if ui.button("Split...").on_hover_text("Cut it into two pieces that join with dowel pins, a dovetail or bolts").clicked() {
                        action = Some(Action::Split);
                    }
                });
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                for (i, n) in ["Mirror X", "Mirror Y", "Mirror Z"].iter().enumerate() {
                    if ui.button(*n).clicked() {
                        action = Some(Action::Mirror(i));
                    }
                }
            });
            ui.horizontal(|ui| {
                if ui.button("Drop to workplane").clicked() {
                    action = Some(Action::Drop);
                }
                if s.is_group() && ui.button("Ungroup").clicked() {
                    action = Some(Action::Ungroup);
                }
            });
        } else {
            ui.heading(format!("{} shapes selected", self.sel.len()));
            ui.separator();
            let ids = self.sel.clone();
            let all_holes = ids.iter().all(|id| self.doc.find(*id).is_some_and(|s| s.hole));
            ui.horizontal(|ui| {
                if ui.selectable_label(!all_holes, "  Solid  ").clicked() {
                    for id in &ids {
                        if let Some(s) = self.doc.find_mut(*id) {
                            s.hole = false;
                        }
                    }
                    changed = true;
                }
                if ui.selectable_label(all_holes, "  Hole  ").clicked() {
                    for id in &ids {
                        if let Some(s) = self.doc.find_mut(*id) {
                            s.hole = true;
                        }
                    }
                    changed = true;
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.label("Color");
                ui.spacing_mut().item_spacing = vec2(3.0, 3.0);
                for c in SWATCHES {
                    let (r, resp) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::click());
                    ui.painter().rect_filled(r, 3.0, c32(*c));
                    if resp.clicked() {
                        for id in &ids {
                            if let Some(s) = self.doc.find_mut(*id) {
                                s.color = *c;
                                s.multicolor = false;
                            }
                        }
                        changed = true;
                    }
                }
            });
            ui.add_space(6.0);
            if ui.button("Group selected (Ctrl+G)").clicked() {
                action = Some(Action::Group);
            }
            ui.add_space(6.0);
            ui.label("Align");
            for axis in 0..3 {
                ui.horizontal(|ui| {
                    ui.colored_label(AXIS_COLORS[axis], ["X", "Y", "Z"][axis]);
                    for (mode, n) in ["Min", "Center", "Max"].iter().enumerate() {
                        if ui.button(*n).clicked() {
                            action = Some(Action::Align(axis, mode as i32));
                        }
                    }
                });
            }
            ui.horizontal(|ui| {
                ui.label("Distribute");
                for axis in 0..3 {
                    if ui.button(["X", "Y", "Z"][axis]).on_hover_text("Even gaps between 3+ objects").clicked() {
                        action = Some(Action::Distribute(axis));
                    }
                }
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                for (i, n) in ["Mirror X", "Mirror Y", "Mirror Z"].iter().enumerate() {
                    if ui.button(*n).clicked() {
                        action = Some(Action::Mirror(i));
                    }
                }
            });
            if ui.button("Drop to workplane").clicked() {
                action = Some(Action::Drop);
            }
        }

        if let [id] = self.sel.as_slice() {
            let id = *id;
            if self.ruler.is_some() && self.ruler_inspector(ui, id) {
                changed = true;
            }
        }

        if changed {
            if !self.inspector_editing {
                self.push_undo(before);
                self.inspector_editing = true;
            }
            self.fix_selection_visibility();
        }
        if let Some(a) = action {
            self.run_action(a);
        }
    }

    fn fix_selection_visibility(&mut self) {
        let doc = &self.doc;
        self.sel.retain(|id| doc.find(*id).is_some_and(|s| !s.hidden));
    }

    fn status_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(&self.status);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    egui::ComboBox::from_id_salt("snap")
                        .selected_text(format!("{} mm", self.snap))
                        .width(80.0)
                        .show_ui(ui, |ui| {
                            for s in SNAPS {
                                ui.selectable_value(&mut self.snap, *s, format!("{s} mm"));
                            }
                        });
                    ui.label("Snap grid");
                    ui.separator();
                    ui.add(egui::DragValue::new(&mut self.grid_half).range(25.0..=1000.0).speed(1.0).custom_formatter(|v, _| format!("{:.0} mm", v * 2.0)).custom_parser(|s| s.trim_end_matches("mm").trim().parse::<f64>().ok().map(|v| v / 2.0)));
                    ui.label("Workplane");
                    ui.separator();
                    ui.label(format!("{} objects", self.doc.shapes.len()));
                    ui.separator();
                    self.printer_badge(ui);
                    self.printer_combo(ui);
                    let out = self.out_of_bed();
                    if !out.is_empty() {
                        ui.colored_label(Color32::from_rgb(210, 30, 30), format!("Off the bed: {}", out.join(", ")))
                            .on_hover_text("These objects stick out of the printer's build volume");
                    }
                });
            });
        });
    }
}

fn draw_icon(p: &egui::Painter, r: Rect, kind: PrimKind, col: Color32, hole: bool) {
    let dark = shade(col, 0.72);
    let light = shade(col, 1.18);
    let stroke = if hole { Stroke::new(1.0_f32, Color32::from_gray(90)) } else { Stroke::NONE };
    let c = r.center();
    let w = r.width() / 2.0;
    let h = r.height() / 2.0;
    let ellipse = |cx: Pos2, rx: f32, ry: f32, a0: f32, a1: f32| -> Vec<Pos2> {
        (0..=24)
            .map(|k| {
                let a = a0 + (a1 - a0) * k as f32 / 24.0;
                pos2(cx.x + rx * a.cos(), cx.y + ry * a.sin())
            })
            .collect()
    };
    let poly = |pts: Vec<Pos2>, fill: Color32| p.add(egui::Shape::convex_polygon(pts, fill, stroke));
    use std::f32::consts::{PI, TAU};
    match kind {
        PrimKind::Box => {
            let d = 9.0;
            poly(vec![pos2(c.x - w * 0.7, c.y - h * 0.4), pos2(c.x + w * 0.4, c.y - h * 0.4), pos2(c.x + w * 0.4, c.y + h * 0.8), pos2(c.x - w * 0.7, c.y + h * 0.8)], col);
            poly(vec![pos2(c.x - w * 0.7, c.y - h * 0.4), pos2(c.x - w * 0.7 + d, c.y - h * 0.4 - d), pos2(c.x + w * 0.4 + d, c.y - h * 0.4 - d), pos2(c.x + w * 0.4, c.y - h * 0.4)], light);
            poly(vec![pos2(c.x + w * 0.4, c.y - h * 0.4), pos2(c.x + w * 0.4 + d, c.y - h * 0.4 - d), pos2(c.x + w * 0.4 + d, c.y + h * 0.8 - d), pos2(c.x + w * 0.4, c.y + h * 0.8)], dark);
        }
        PrimKind::Cylinder | PrimKind::Tube | PrimKind::Polygon => {
            let top = c.y - h * 0.5;
            let bot = c.y + h * 0.6;
            let rx = w * 0.7;
            let mut body = ellipse(pos2(c.x, bot), rx, 6.0, 0.0, PI);
            body.push(pos2(c.x - rx, top));
            body.extend(ellipse(pos2(c.x, top), rx, 6.0, PI, TAU).into_iter().skip(1));
            body.push(pos2(c.x + rx, bot));
            poly(body, col);
            poly(ellipse(pos2(c.x, top), rx, 6.0, 0.0, TAU), light);
            if kind == PrimKind::Tube {
                poly(ellipse(pos2(c.x, top), rx * 0.6, 3.6, 0.0, TAU), dark);
            }
            if kind == PrimKind::Polygon {
                let hex: Vec<Pos2> = (0..6).map(|k| { let a = k as f32 / 6.0 * TAU; pos2(c.x + rx * 0.8 * a.cos(), top + 4.5 * a.sin()) }).collect();
                p.add(egui::Shape::closed_line(hex, Stroke::new(1.0_f32, dark)));
            }
        }
        PrimKind::Sphere => {
            p.circle_filled(c, w.min(h) * 0.85, col);
            p.circle_filled(c - vec2(5.0, 5.0), w.min(h) * 0.3, light);
            if hole {
                p.circle_stroke(c, w.min(h) * 0.85, stroke);
            }
        }
        PrimKind::HalfSphere => {
            let mut pts = ellipse(pos2(c.x, c.y + h * 0.5), w * 0.8, w * 0.8, PI, TAU);
            pts.push(pos2(c.x + w * 0.8, c.y + h * 0.5));
            poly(pts, col);
            poly(ellipse(pos2(c.x, c.y + h * 0.5), w * 0.8, 4.0, 0.0, PI), dark);
        }
        PrimKind::Cone => {
            let mut pts = vec![pos2(c.x, c.y - h * 0.8)];
            pts.extend(ellipse(pos2(c.x, c.y + h * 0.6), w * 0.7, 6.0, 0.0, PI).into_iter().rev());
            poly(pts, col);
        }
        PrimKind::Pyramid => {
            poly(vec![pos2(c.x, c.y - h * 0.8), pos2(c.x - w * 0.8, c.y + h * 0.6), pos2(c.x + w * 0.1, c.y + h * 0.8)], col);
            poly(vec![pos2(c.x, c.y - h * 0.8), pos2(c.x + w * 0.1, c.y + h * 0.8), pos2(c.x + w * 0.8, c.y + h * 0.5)], dark);
        }
        PrimKind::Roof => {
            poly(vec![pos2(c.x - w * 0.8, c.y + h * 0.7), pos2(c.x - w * 0.3, c.y - h * 0.6), pos2(c.x + w * 0.2, c.y + h * 0.7)], dark);
            poly(vec![pos2(c.x - w * 0.3, c.y - h * 0.6), pos2(c.x + w * 0.5, c.y - h * 0.8), pos2(c.x + w * 0.9, c.y + h * 0.4), pos2(c.x + w * 0.2, c.y + h * 0.7)], col);
        }
        PrimKind::Wedge => {
            poly(vec![pos2(c.x - w * 0.8, c.y - h * 0.7), pos2(c.x - w * 0.8, c.y + h * 0.7), pos2(c.x + w * 0.6, c.y + h * 0.7)], col);
            poly(vec![pos2(c.x - w * 0.8, c.y - h * 0.7), pos2(c.x - w * 0.5, c.y - h * 0.9), pos2(c.x + w * 0.9, c.y + h * 0.5), pos2(c.x + w * 0.6, c.y + h * 0.7)], light);
        }
        PrimKind::Torus => {
            p.add(egui::Shape::closed_line(ellipse(c, w * 0.62, h * 0.4, 0.0, TAU), Stroke::new(7.0_f32, col)));
        }
        PrimKind::Star => {
            let pts: Vec<Pos2> = (0..10)
                .map(|k| {
                    let a = -PI / 2.0 + k as f32 * PI / 5.0;
                    let rr = if k % 2 == 0 { w.min(h) * 0.95 } else { w.min(h) * 0.42 };
                    pos2(c.x + rr * a.cos(), c.y + rr * a.sin())
                })
                .collect();
            for k in 0..10 {
                poly(vec![c, pts[k], pts[(k + 1) % 10]], if k % 2 == 0 { col } else { light });
            }
        }
    }
}

const HELP: &str = "Mouse
  Left click: select (Shift: add)
  Left drag: move on workplane / box select
  Alt + drag: duplicate and move
  Right drag: orbit   Shift+Right / Middle: pan
  Wheel: zoom
Handles
  White corners: resize (Shift = uniform)
  Top square: height   Black cone: lift
  Colored arcs: rotate (Shift = 1° steps)
Keys
  Ctrl+G / Ctrl+Shift+G: group / ungroup
  H: hole/solid   D: drop   F: fit view
  W: workplane on a face   R: ruler   L: align dots
  T: text   K: sketch (Enter finishes, Backspace undoes a point)
  Ctrl while dragging: no smart snapping
  Arrows: nudge (Ctrl+Up/Down: raise/lower)
  Ctrl+D duplicate, Ctrl+C/V, Del, Ctrl+Z/Y
  Ctrl+L: AI Copilot (drop pictures on it)";

impl eframe::App for App {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // unsaved work stays recoverable; a clean design leaves nothing behind
        if self.dirty && !self.doc.shapes.is_empty() && self.lib.recover.is_none() {
            let p = library_ui::autosave_path();
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = io::save_with_versions(&p, &self.doc, &self.versions);
        } else {
            self.clear_autosave();
        }
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.doc.ensure_meshes();
        if !ctx.input(|i| i.pointer.any_down()) && ctx.memory(|m| m.focused().is_none()) {
            self.inspector_editing = false;
        }
        self.copilot_poll();
        self.handle_screenshots(ctx);
        self.mcp_sync(ctx);
        self.mcp_poll(ctx);
        self.voice_poll(ctx);
        self.autosave_tick();
        self.poll_slicer(ctx);
        self.tick_printer(ctx);
        self.tick_camera(ctx);
        self.handle_dropped_files(ctx);
        self.handle_shortcuts(ctx);

        let name = self
            .path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "Untitled".into());
        let title = format!("{}{} - TinkerRust 3D", name, if self.dirty { " *" } else { "" });
        if title != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }

        self.menu_bar(ctx);
        self.toolbar(ctx);
        self.status_bar(ctx);
        self.palette(ctx);
        self.copilot_panel(ctx);
        self.inspector(ctx);
        self.print_check_window(ctx);
        self.fit_window(ctx);
        self.split_window(ctx);
        self.plate_window(ctx);
        self.printer_window(ctx);
        self.camera_window(ctx);
        self.recovery_window(ctx);
        self.versions_window(ctx);
        self.save_to_library_window(ctx);
        self.multiview_window(ctx);
        self.bench_window(ctx);
        self.doc.ensure_meshes();
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ctx, |ui| self.viewport(ui));
    }
}
