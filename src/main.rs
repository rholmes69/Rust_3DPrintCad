#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod camera;
mod cc2;
mod history;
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
mod printer;
mod render;
mod routing;
mod scene;
mod sdcp;
mod settings;
mod slicer;
mod split;
mod templates;
mod voice;

use eframe::egui;

/// Commands that run without a window and print their result.
fn run_cli(argv: &[String]) -> Option<Result<String, String>> {
    if argv.iter().any(|a| a == "--export-plates" || a == "--slice-plates") {
        return Some(app::export_plates_cli(argv));
    }
    if argv.iter().any(|a| a == "--printer-status") {
        return Some(Ok(sdcp::status_report(true)));
    }
    None
}

fn main() -> eframe::Result<()> {
    let argv: Vec<String> = std::env::args().collect();
    match run_cli(&argv) {
        Some(Ok(msg)) => {
            println!("{}", msg.trim_end());
            std::process::exit(0);
        }
        Some(Err(e)) => {
            eprintln!("tinkerrust: {e}");
            std::process::exit(1);
        }
        None => {}
    }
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
