//! Design history and sharing: autosave with crash recovery, named versions with
//! thumbnails, a personal part library, starter templates and share bundles.

use super::*;
use crate::io::Version;
use base64::Engine;
use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const AUTOSAVE_EVERY: Duration = Duration::from_secs(45);

/// What a requested screenshot is for.
#[derive(Clone)]
enum Shot {
    Version(usize),
    Bundle(PathBuf),
    LibraryThumb(PathBuf),
    /// render_image call from an external agent.
    Mcp,
}

pub struct LibState {
    last_autosave: Instant,
    /// An autosave from a session that didn't close cleanly.
    pub recover: Option<PathBuf>,
    pub versions_open: bool,
    version_name: String,
    thumbs: HashMap<String, egui::TextureHandle>,
    pending_shot: Option<Shot>,
    /// Viewport rectangle (points) for cropping screenshots.
    pub view_rect: Rect,
    save_lib_open: bool,
    lib_name: String,
    lib_items: Option<Vec<(String, PathBuf)>>,
}

impl Default for LibState {
    fn default() -> Self {
        let p = autosave_path();
        Self {
            last_autosave: Instant::now(),
            recover: p.exists().then_some(p),
            versions_open: false,
            version_name: String::new(),
            thumbs: HashMap::new(),
            pending_shot: None,
            view_rect: Rect::NOTHING,
            save_lib_open: false,
            lib_name: String::new(),
            lib_items: None,
        }
    }
}

fn data_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(std::env::temp_dir).join("tinkerrust")
}

pub fn autosave_path() -> PathBuf {
    data_dir().join("autosave.trd")
}

fn library_dir() -> PathBuf {
    data_dir().join("library")
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// "5 min ago", "3 h ago", or a UTC date.
pub fn when(t: u64) -> String {
    let age = now_secs().saturating_sub(t);
    match age {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", age / 60),
        3600..=86_399 => format!("{} h ago", age / 3600),
        _ => {
            // civil date from days since 1970-01-01 (Howard Hinnant's algorithm)
            let z = (t / 86_400) as i64 + 719_468;
            let era = z.div_euclid(146_097);
            let doe = z - era * 146_097;
            let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
            let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
            let mp = (5 * doy + 2) / 153;
            let d = doy - (153 * mp + 2) / 5 + 1;
            let m = if mp < 10 { mp + 3 } else { mp - 9 };
            let y = yoe + era * 400 + i64::from(m <= 2);
            format!("{y}-{m:02}-{d:02}")
        }
    }
}

fn safe_file_name(s: &str) -> String {
    let n: String = s.chars().map(|c| if c.is_alphanumeric() || " -_".contains(c) { c } else { '_' }).collect();
    let n = n.trim().to_string();
    if n.is_empty() {
        "part".into()
    } else {
        n
    }
}

/// Crop a screenshot to `rect` (points) and scale it to at most `max` pixels wide, as PNG bytes.
fn crop_png(img: &egui::ColorImage, rect: Rect, ppp: f32, max: u32) -> Option<Vec<u8>> {
    let [w, h] = img.size;
    let x0 = ((rect.min.x * ppp) as usize).min(w);
    let y0 = ((rect.min.y * ppp) as usize).min(h);
    let x1 = ((rect.max.x * ppp) as usize).min(w);
    let y1 = ((rect.max.y * ppp) as usize).min(h);
    if x1 <= x0 + 4 || y1 <= y0 + 4 {
        return None;
    }
    let mut buf = image::RgbaImage::new((x1 - x0) as u32, (y1 - y0) as u32);
    for y in y0..y1 {
        for x in x0..x1 {
            let c = img.pixels[y * w + x];
            buf.put_pixel((x - x0) as u32, (y - y0) as u32, image::Rgba([c.r(), c.g(), c.b(), 255]));
        }
    }
    let buf = if buf.width() > max {
        let nh = (buf.height() as f32 * max as f32 / buf.width() as f32).round().max(1.0) as u32;
        image::imageops::resize(&buf, max, nh, image::imageops::FilterType::Triangle)
    } else {
        buf
    };
    let mut out = std::io::Cursor::new(Vec::new());
    buf.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

impl App {
    // ------------------------------------------------------------ autosave

    pub(super) fn autosave_tick(&mut self) {
        if self.lib.recover.is_some() {
            return; // don't overwrite the file we may recover from
        }
        if self.dirty && self.lib.last_autosave.elapsed() >= AUTOSAVE_EVERY {
            self.lib.last_autosave = Instant::now();
            let p = autosave_path();
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = io::save_with_versions(&p, &self.doc, &self.versions);
        }
    }

    /// Called on a clean exit and after a successful save: nothing left to recover.
    pub(super) fn clear_autosave(&mut self) {
        if self.lib.recover.is_none() {
            let _ = std::fs::remove_file(autosave_path());
        }
    }

    pub(super) fn recovery_window(&mut self, ctx: &egui::Context) {
        let Some(p) = self.lib.recover.clone() else { return };
        let mut choice = None;
        egui::Window::new("Recover unsaved work?")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                let age = std::fs::metadata(&p)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| when(d.as_secs()))
                    .unwrap_or_default();
                ui.label(format!("TinkerRust didn't close normally last time. An autosaved design from {age} is available."));
                ui.horizontal(|ui| {
                    if ui.button("Recover it").clicked() {
                        choice = Some(true);
                    }
                    if ui.button("Discard").clicked() {
                        choice = Some(false);
                    }
                });
            });
        match choice {
            Some(true) => {
                match io::load_with_versions(&p) {
                    Ok((d, v)) => {
                        self.checkpoint();
                        self.doc = d;
                        self.versions = v;
                        self.sel.clear();
                        self.path = None;
                        self.dirty = true;
                        self.status = "Recovered the autosaved design: save it with Ctrl+S".into();
                        self.fit_view();
                    }
                    Err(e) => self.status = format!("Recovery failed: {e}"),
                }
                self.lib.recover = None;
            }
            Some(false) => {
                let _ = std::fs::remove_file(&p);
                self.lib.recover = None;
            }
            None => {}
        }
    }

    // ------------------------------------------------------------ screenshots

    pub(super) fn request_mcp_shot(&mut self, ctx: &egui::Context) {
        self.request_shot(ctx, Shot::Mcp);
    }

    fn request_shot(&mut self, ctx: &egui::Context, s: Shot) {
        self.lib.pending_shot = Some(s);
        ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
    }

    pub(super) fn handle_screenshots(&mut self, ctx: &egui::Context) {
        let shots: Vec<std::sync::Arc<egui::ColorImage>> = ctx.input(|i| {
            i.raw
                .events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::Screenshot { image, .. } => Some(image.clone()),
                    _ => None,
                })
                .collect()
        });
        let Some(img) = shots.last() else { return };
        let Some(shot) = self.lib.pending_shot.take() else { return };
        let ppp = ctx.pixels_per_point();
        match shot {
            Shot::Version(i) => {
                if let (Some(v), Some(png)) = (self.versions.get_mut(i), crop_png(img, self.lib.view_rect, ppp, 200)) {
                    v.thumb = base64::engine::general_purpose::STANDARD.encode(png);
                }
            }
            Shot::Bundle(png_path) => match crop_png(img, self.lib.view_rect, ppp, 1600) {
                Some(png) => match std::fs::write(&png_path, png) {
                    Ok(()) => self.status.push_str(" + PNG preview"),
                    Err(e) => self.status = format!("Preview failed: {e}"),
                },
                None => self.status.push_str(" (no preview: viewport not visible)"),
            },
            Shot::Mcp => {
                if let Some((tx, _)) = self.mcp.shot.take() {
                    let r = crop_png(img, self.lib.view_rect, ppp, 1280)
                        .map(|png| vec![crate::mcp::Content::Png(base64::engine::general_purpose::STANDARD.encode(png))])
                        .ok_or_else(|| "the 3D view isn't visible".to_string());
                    let _ = tx.send(r);
                }
            }
            Shot::LibraryThumb(p) => {
                if let Some(png) = crop_png(img, self.lib.view_rect, ppp, 200) {
                    let _ = std::fs::write(p, png);
                    self.lib.thumbs.clear();
                }
            }
        }
    }

    fn thumb_texture(&mut self, ctx: &egui::Context, key: &str, png: &[u8]) -> Option<egui::TextureHandle> {
        if let Some(t) = self.lib.thumbs.get(key) {
            return Some(t.clone());
        }
        let img = image::load_from_memory(png).ok()?.to_rgba8();
        let ci = egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw());
        let t = ctx.load_texture(key, ci, egui::TextureOptions::LINEAR);
        self.lib.thumbs.insert(key.into(), t.clone());
        Some(t)
    }

    // ------------------------------------------------------------ versions

    pub(super) fn save_version(&mut self, ctx: &egui::Context, name: &str) {
        let name = if name.trim().is_empty() { format!("Version {}", self.versions.len() + 1) } else { name.trim().to_string() };
        self.versions.push(Version { name: name.clone(), time: now_secs(), doc: self.doc.clone(), thumb: String::new() });
        self.dirty = true;
        let i = self.versions.len() - 1;
        self.request_shot(ctx, Shot::Version(i));
        self.status = format!("Saved version \"{name}\" (kept in the design file when you save)");
    }

    pub(super) fn versions_window(&mut self, ctx: &egui::Context) {
        if !self.lib.versions_open {
            return;
        }
        let mut open = true;
        let mut restore = None;
        let mut delete = None;
        let mut save = false;
        let thumbs: Vec<Option<egui::TextureHandle>> = (0..self.versions.len())
            .map(|i| {
                let v = &self.versions[i];
                let key = format!("v{}-{}", v.time, v.name);
                let png = base64::engine::general_purpose::STANDARD.decode(&v.thumb).ok();
                png.and_then(|p| self.thumb_texture(ctx, &key, &p))
            })
            .collect();
        egui::Window::new("Versions").open(&mut open).default_width(300.0).show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.lib.version_name).hint_text("Name (optional)").desired_width(170.0));
                if ui.button("Save version").clicked() {
                    save = true;
                }
            });
            ui.label(egui::RichText::new("Versions are stored inside the .trd file.").size(11.0).color(Color32::GRAY));
            ui.separator();
            if self.versions.is_empty() {
                ui.label("No versions yet.");
            }
            egui::ScrollArea::vertical().max_height(460.0).show(ui, |ui| {
                for (i, v) in self.versions.iter().enumerate().rev() {
                    ui.horizontal(|ui| {
                        match &thumbs[i] {
                            Some(t) => {
                                ui.add(egui::Image::new(t).max_size(vec2(96.0, 64.0)));
                            }
                            None => {
                                ui.allocate_exact_size(vec2(96.0, 64.0), Sense::hover());
                            }
                        }
                        ui.vertical(|ui| {
                            ui.strong(&v.name);
                            ui.label(format!("{} - {} objects", when(v.time), v.doc.shapes.len()));
                            ui.horizontal(|ui| {
                                if ui.small_button("Restore").on_hover_text("Replace the current design (undo brings it back)").clicked() {
                                    restore = Some(i);
                                }
                                if ui.small_button("Delete").clicked() {
                                    delete = Some(i);
                                }
                            });
                        });
                    });
                    ui.separator();
                }
            });
        });
        self.lib.versions_open = open;
        if save {
            let n = std::mem::take(&mut self.lib.version_name);
            self.save_version(ctx, &n);
        }
        if let Some(i) = restore {
            self.checkpoint();
            let mut d = self.versions[i].doc.clone();
            d.normalize_ids();
            d.ensure_meshes();
            self.doc = d;
            self.sel.clear();
            self.dirty = true;
            self.status = format!("Restored \"{}\" (Ctrl+Z to go back)", self.versions[i].name);
        }
        if let Some(i) = delete {
            self.versions.remove(i);
            self.dirty = true;
        }
    }

    // ------------------------------------------------------------ library

    fn library_items(&mut self) -> Vec<(String, PathBuf)> {
        if self.lib.lib_items.is_none() {
            let mut items: Vec<(String, PathBuf)> = std::fs::read_dir(library_dir())
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "trd"))
                .map(|p| (p.file_stem().unwrap_or_default().to_string_lossy().to_string(), p))
                .collect();
            items.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
            self.lib.lib_items = Some(items);
        }
        self.lib.lib_items.clone().unwrap_or_default()
    }

    /// "My Library" section of the palette.
    pub(super) fn library_palette(&mut self, ui: &mut egui::Ui) {
        let items = self.library_items();
        let ctx = ui.ctx().clone();
        egui::CollapsingHeader::new(egui::RichText::new(format!("My Library ({})", items.len())).strong())
            .id_salt("my_library")
            .default_open(false)
            .show(ui, |ui| {
                if ui
                    .add_enabled(!self.sel.is_empty(), egui::Button::new("Save selection to library"))
                    .on_hover_text("Keep the selected objects as a reusable part")
                    .clicked()
                {
                    self.lib.lib_name = self.sel.first().and_then(|id| self.doc.find(*id)).map(|s| s.name.clone()).unwrap_or_default();
                    self.lib.save_lib_open = true;
                }
                let mut place = None;
                let mut delete = None;
                for (name, path) in &items {
                    ui.horizontal(|ui| {
                        let png = std::fs::read(path.with_extension("png")).ok();
                        if let Some(t) = png.and_then(|p| self.thumb_texture(&ctx, &format!("lib-{name}"), &p)) {
                            ui.add(egui::Image::new(&t).max_size(vec2(40.0, 28.0)));
                        }
                        if ui.button(name).on_hover_text("Click, then click the workplane to place it").clicked() {
                            place = Some(path.clone());
                        }
                        if ui.small_button("x").on_hover_text("Remove from the library").clicked() {
                            delete = Some(path.clone());
                        }
                    });
                }
                if items.is_empty() {
                    ui.label(egui::RichText::new("Select objects and save them here to reuse them in any design.").size(11.0).color(Color32::GRAY));
                }
                if let Some(p) = place {
                    self.place_library_item(&p);
                }
                if let Some(p) = delete {
                    let _ = std::fs::remove_file(&p);
                    let _ = std::fs::remove_file(p.with_extension("png"));
                    self.lib.lib_items = None;
                    self.lib.thumbs.clear();
                }
            });
    }

    pub(super) fn save_to_library_window(&mut self, ctx: &egui::Context) {
        if !self.lib.save_lib_open {
            return;
        }
        let mut open = true;
        let mut go = false;
        egui::Window::new("Save to library").open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
            ui.label(format!("{} object(s) selected", self.sel.len()));
            ui.horizontal(|ui| {
                ui.label("Name");
                let r = ui.text_edit_singleline(&mut self.lib.lib_name);
                if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    go = true;
                }
            });
            if ui.button("Save").clicked() {
                go = true;
            }
        });
        self.lib.save_lib_open = open && !go;
        if go {
            let name = safe_file_name(&self.lib.lib_name);
            let mut d = Document::default();
            for s in self.selected_in_order().iter().filter_map(|id| self.doc.find(*id)) {
                d.shapes.push(s.clone());
            }
            d.normalize_ids();
            let dir = library_dir();
            let _ = std::fs::create_dir_all(&dir);
            let path = dir.join(format!("{name}.trd"));
            match io::save(&path, &d) {
                Ok(()) => {
                    self.status = format!("Saved \"{name}\" to your library");
                    self.lib.lib_items = None;
                    self.request_shot(ctx, Shot::LibraryThumb(path.with_extension("png")));
                }
                Err(e) => self.status = format!("Couldn't save to the library: {e}"),
            }
        }
    }

    fn place_library_item(&mut self, path: &std::path::Path) {
        let mut d = match io::load(path) {
            Ok(d) => d,
            Err(e) => {
                self.status = format!("Couldn't open the library part: {e}");
                return;
            }
        };
        let name = path.file_stem().unwrap_or_default().to_string_lossy().to_string();
        let shape = if d.shapes.len() == 1 {
            d.shapes.pop()
        } else {
            let ids: Vec<u64> = d.shapes.iter().map(|s| s.id).collect();
            d.group(&ids).and_then(|g| d.shapes.into_iter().find(|s| s.id == g))
        };
        match shape {
            Some(mut s) => {
                // re-number so ids can't clash with this design
                s.reassign_ids(&mut self.doc.next_id);
                s.name = name.clone();
                // place it by its bottom centre
                s.ensure_mesh();
                let (mn, mx) = s.world_bbox();
                let base = Vec3::new((mn.x + mx.x) * 0.5, (mn.y + mx.y) * 0.5, mn.z);
                s.pos -= base;
                self.start_placing_shape(s, &name);
            }
            None => self.status = "That library part is empty".into(),
        }
    }

    // ------------------------------------------------------------ templates and sharing

    pub(super) fn templates_menu(&mut self, ui: &mut egui::Ui) {
        for t in crate::templates::TEMPLATES {
            if ui.button(t.name).on_hover_text(t.about).clicked() {
                self.open_template(t);
                ui.close_menu();
            }
        }
    }

    pub(super) fn open_template(&mut self, t: &crate::templates::Template) {
        self.checkpoint();
        let mut d = (t.build)();
        d.normalize_ids();
        d.ensure_meshes();
        self.doc = d;
        self.versions.clear();
        self.sel.clear();
        self.path = None;
        self.dirty = true;
        self.status = format!("New design from the \"{}\" template", t.name);
        self.fit_view();
    }

    /// Write `<name>.trd`, `.stl`, `.3mf` and a `.png` preview into a folder.
    pub(super) fn export_share_bundle(&mut self, ctx: &egui::Context) {
        self.doc.ensure_meshes();
        if self.doc.shapes.is_empty() {
            self.status = "Nothing to share yet".into();
            return;
        }
        let stem = self
            .path
            .as_ref()
            .and_then(|p| p.file_stem())
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "design".into());
        let Some(dir) = rfd::FileDialog::new().set_title("Folder for the share bundle").pick_folder() else {
            return;
        };
        let dir = dir.join(format!("{stem} share"));
        if let Err(e) = std::fs::create_dir_all(&dir) {
            self.status = format!("Couldn't create {}: {e}", dir.display());
            return;
        }
        let mut done = Vec::new();
        let mut errs = Vec::new();
        match io::save_with_versions(&dir.join(format!("{stem}.trd")), &self.doc, &self.versions) {
            Ok(()) => done.push("TRD"),
            Err(e) => errs.push(format!("trd: {e}")),
        }
        let (tris, _) = self.repaired_export_tris();
        if !tris.is_empty() {
            match io::export_stl(&dir.join(format!("{stem}.stl")), &tris) {
                Ok(()) => done.push("STL"),
                Err(e) => errs.push(format!("stl: {e}")),
            }
            match crate::print::write_3mf(&dir.join(format!("{stem}.3mf")), &crate::print::parts(&self.doc)) {
                Ok(_) => done.push("3MF"),
                Err(e) => errs.push(format!("3mf: {e}")),
            }
        }
        self.status = if errs.is_empty() {
            format!("Share bundle in {}: {}", dir.display(), done.join(", "))
        } else {
            format!("Share bundle partly failed: {}", errs.join("; "))
        };
        self.request_shot(ctx, Shot::Bundle(dir.join(format!("{stem}.png"))));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_names() {
        assert_eq!(when(0), "1970-01-01");
        assert_eq!(when(1_764_460_800), "2025-11-30");
        assert_eq!(when(now_secs() - 120), "2 min ago");
        assert_eq!(safe_file_name("My: part/1"), "My_ part_1");
        assert_eq!(safe_file_name("  "), "part");
    }

    #[test]
    fn crop_scales_down() {
        let img = egui::ColorImage::new([400, 300], Color32::RED);
        let png = crop_png(&img, Rect::from_min_max(pos2(100.0, 50.0), pos2(300.0, 250.0)), 1.0, 100).unwrap();
        let back = image::load_from_memory(&png).unwrap();
        assert_eq!((back.width(), back.height()), (100, 100));
    }

    #[test]
    fn versions_roundtrip_in_the_file() {
        let mut d = Document::default();
        let id = d.alloc_id();
        let mut s = Shape::new_prim(id, &PALETTE[2]);
        s.ensure_mesh();
        d.shapes.push(s);
        let v = vec![Version { name: "First".into(), time: 5, doc: d.clone(), thumb: "AAAA".into() }];
        let p = std::env::temp_dir().join(format!("tr-versions-{}.trd", std::process::id()));
        io::save_with_versions(&p, &d, &v).unwrap();
        let (d2, v2) = io::load_with_versions(&p).unwrap();
        let _ = std::fs::remove_file(&p);
        assert_eq!(d2.shapes.len(), 1);
        assert_eq!((v2.len(), v2[0].name.as_str(), v2[0].thumb.as_str()), (1, "First", "AAAA"));
    }
}
