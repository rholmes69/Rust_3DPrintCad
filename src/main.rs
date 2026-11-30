#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod camera;
mod copilot;
mod csg;
mod generators;
mod io;
mod llm;
mod mcp;
mod mesh;
mod openrouter;
mod outline;
mod primitives;
mod print;
mod render;
mod routing;
mod scene;
mod settings;
mod templates;
mod voice;

use eframe::egui;

fn main() -> eframe::Result<()> {
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1440.0, 900.0])
        .with_min_inner_size([900.0, 600.0])
        .with_title("TinkerRust 3D");
    // Title bar / taskbar icon (the .exe icon itself is embedded by build.rs).
    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icons/tinkerrust-256.png")) {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        depth_buffer: 24,
        multisampling: 4,
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native(
        "TinkerRust 3D",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc)))),
    )
}
