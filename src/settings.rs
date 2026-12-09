//! Persistent app settings (Copilot models, Ollama host, OpenRouter key), stored as
//! JSON in the user's config folder: `%APPDATA%\tinkerrust\settings.json` on Windows.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub ollama_host: String,
    /// Builder model; empty = pick the best installed one. `openrouter:` prefix = cloud.
    pub model: String,
    /// Vision model for pictures; empty = pick automatically.
    pub vision_model: String,
    pub openrouter_key: String,
    /// Cloud models the user picked, shown in the model menus.
    pub remote_models: Vec<String>,
    pub copilot_open: bool,
    /// Check AI builds for geometry mistakes and ask the model to fix them.
    pub review: bool,
    /// Printer preset name (bed size check); empty = none.
    pub printer: String,
    /// Send quick edits to a small fast model.
    pub route_quick: bool,
    /// Empty = the biggest installed model up to ~4.5B.
    pub quick_model: String,
    /// Model that settles unclear requests; empty = rules only.
    pub router_model: String,
    /// Monthly OpenRouter budget in USD (0 = no limit) and what was spent.
    pub budget_usd: f64,
    pub spend_month: String,
    pub spend_usd: f64,
    /// Local MCP server for external AI agents.
    pub mcp_enabled: bool,
    pub mcp_port: u16,
    /// Say what changed after a spoken request.
    pub voice_speak: bool,
    /// Material preset id (`printer::MATERIALS`): the checks' overhang and wall limits.
    pub material: String,
    /// Fits measured with the calibration coupon, by `printer::fit_key`.
    pub fits: std::collections::BTreeMap<String, crate::printer::Fit>,
    /// Elegoo Slicer / OrcaSlicer and the profiles to slice with.
    pub slicer: crate::slicer::SlicerSettings,
    /// The link to the printer on the local network (off by default).
    pub printer_link: crate::sdcp::LinkSettings,
    /// The Camera window's print check.
    pub camera_check: CheckSettings,
}

/// The print check's settings (in `settings.json`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CheckSettings {
    pub enabled: bool,
    pub every_min: u32,
    /// "" = an installed local vision model; else an Ollama name or "openrouter:..." id.
    pub model: String,
}

impl Default for CheckSettings {
    fn default() -> Self {
        CheckSettings { enabled: false, every_min: 5, model: String::new() }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            ollama_host: "http://127.0.0.1:11434".into(),
            model: String::new(),
            vision_model: String::new(),
            openrouter_key: String::new(),
            remote_models: Vec::new(),
            copilot_open: true,
            review: true,
            printer: crate::print::DEFAULT_PRINTER.into(),
            route_quick: false,
            quick_model: String::new(),
            router_model: String::new(),
            budget_usd: 0.0,
            spend_month: String::new(),
            spend_usd: 0.0,
            mcp_enabled: false,
            mcp_port: crate::mcp::DEFAULT_PORT,
            voice_speak: true,
            material: crate::printer::DEFAULT_MATERIAL.into(),
            fits: Default::default(),
            slicer: Default::default(),
            printer_link: Default::default(),
            camera_check: Default::default(),
        }
    }
}

pub fn path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("tinkerrust")
        .join("settings.json")
}

impl Settings {
    /// The fit measured for the chosen printer and material, or the typical one.
    pub fn fit(&self) -> crate::printer::Fit {
        self.fits.get(&crate::printer::fit_key(&self.printer, &self.material)).copied().unwrap_or_default()
    }

    pub fn limits(&self) -> crate::printer::Limits {
        crate::printer::limits(crate::print::printer(&self.printer), &self.material)
    }

    pub fn load() -> Self {
        std::fs::read_to_string(path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let p = path();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(s) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(p, s);
        }
    }
}
