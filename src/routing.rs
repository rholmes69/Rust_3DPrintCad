//! Model routing (quick edits to a small fast model), OpenRouter cost estimates and the
//! monthly budget, and the fixed prompt set + scoring used by the model benchmark.

use crate::copilot::{self, Command, Effect};
use crate::scene::{Document, ShapeKind};

// ------------------------------------------------------------------ routing

const BUILD_PHRASES: &[&str] = &[
    "make a ", "make an ", "make me", "build", "create", "design", "generate", "construct", "i need", "i want",
    "model of", "recreate", "replica",
];
const EDIT_WORDS: &[&str] = &[
    "move", "shift", "rotate", "turn", "spin", "color", "colour", "paint", "delete", "remove", "rename", "bigger",
    "smaller", "larger", "taller", "shorter", "wider", "narrower", "thinner", "thicker", "scale", "resize", "mirror",
    "flip", "align", "center", "centre", "drop", "raise", "lower", "hide", "show", "duplicate", "copy", "make it",
    "make the", "make them", "set the", "change", "swap", "undo", "group", "ungroup", "into a hole", "solid",
];

/// Quick edit (`Some(true)`), new build (`Some(false)`), or unclear (`None`: ask the router model).
pub fn classify_rules(text: &str) -> Option<bool> {
    let t = format!(" {} ", text.trim().to_lowercase());
    let words = t.split_whitespace().count();
    if words == 0 {
        return None;
    }
    if words > 30 {
        return Some(false);
    }
    let build = BUILD_PHRASES.iter().any(|p| t.contains(p));
    let edit = EDIT_WORDS.iter().any(|w| t.contains(&format!(" {w}")));
    if build && !(edit && words <= 8) {
        return Some(false);
    }
    if edit && words <= 16 {
        return Some(true);
    }
    if t.trim_start().starts_with("add ") && words <= 10 {
        return Some(true);
    }
    // a description of a thing ("a desk organiser with three pen slots") is a new build
    if !edit && (t.contains(" with ") || words >= 6) {
        return Some(false);
    }
    None
}

pub const ROUTER_PROMPT: &str = "Classify this request to a 3D CAD assistant. Reply with exactly one word: \
QUICK if it is a small change to existing objects or one simple shape (move, resize, recolour, rotate, delete, \
rename, add one hole or box), or BUILD if it asks for a new object made of several parts or anything complex.\n\nRequest: ";

pub fn parse_router(answer: &str) -> Option<bool> {
    let a = answer.to_uppercase();
    match (a.find("QUICK"), a.find("BUILD")) {
        (Some(q), Some(b)) => Some(q < b),
        (Some(_), None) => Some(true),
        (None, Some(_)) => Some(false),
        _ => None,
    }
}

// ------------------------------------------------------------------ cost

/// Rough USD estimate for one request: ~4 characters per token, ~700 output tokens.
pub fn estimate_cost(prompt_chars: usize, price_in_per_m: f64, price_out_per_m: f64) -> f64 {
    let tokens_in = prompt_chars as f64 / 4.0;
    (tokens_in * price_in_per_m + 700.0 * price_out_per_m) / 1e6
}

/// "2026-11" for a Unix time (UTC).
pub fn month_key(secs: u64) -> String {
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y}-{m:02}")
}

pub fn this_month() -> String {
    month_key(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0))
}

pub fn dollars(x: f64) -> String {
    if x == 0.0 {
        "$0".into()
    } else if x < 0.01 {
        format!("${x:.4}")
    } else {
        format!("${x:.2}")
    }
}

// ------------------------------------------------------------------ benchmark

pub struct BenchPrompt {
    pub text: &'static str,
    /// The design must contain a hole that is actually grouped with (cutting) a solid.
    pub needs_hole: bool,
}

pub const BENCH: &[BenchPrompt] = &[
    BenchPrompt { text: "A 40 mm square plate 4 mm thick with a 10 mm hole in the middle", needs_hole: true },
    BenchPrompt { text: "A pencil cup: a tube 70 mm tall and 60 mm wide with a closed 3 mm bottom", needs_hole: false },
    BenchPrompt { text: "A simple house: a 40 x 30 x 25 mm box with a roof on top and a door hole in the front", needs_hole: true },
    BenchPrompt { text: "A wall hook: a 50 x 30 x 4 mm back plate with two screw holes and a 30 mm peg sticking out of the front", needs_hole: true },
    BenchPrompt { text: "Six pegs 8 mm wide and 15 mm tall in a circle of radius 30 mm on a round base 80 mm wide and 5 mm thick", needs_hole: false },
];

#[derive(Clone, Debug, Default)]
pub struct BenchRow {
    pub model: String,
    pub prompt: usize,
    pub ok_cmds: usize,
    pub failed_cmds: usize,
    /// Geometry check warnings (holes that cut nothing, floating parts...).
    pub warnings: usize,
    pub shapes: usize,
    pub hole_cut: bool,
    pub secs: f32,
    pub cost: f64,
    pub score: u32,
    pub note: String,
}

fn has_cutting_hole(doc: &Document) -> bool {
    doc.shapes.iter().any(|s| matches!(&s.kind, ShapeKind::Group { children, .. } if children.iter().any(|c| c.hole) && children.iter().any(|c| !c.hole)))
}

/// Apply a model's answer to an empty design and score it out of 100.
pub fn score(model: &str, prompt: usize, answer: Result<Vec<Command>, String>, secs: f32, cost: f64) -> BenchRow {
    let mut row = BenchRow { model: model.into(), prompt, secs, cost, ..Default::default() };
    let cmds = match answer {
        Ok(c) => c,
        Err(e) => {
            row.note = e;
            return row;
        }
    };
    let mut doc = Document::default();
    let (mut sel, mut last) = (vec![], vec![]);
    for c in &cmds {
        if c.action == "chat" {
            continue;
        }
        match copilot::apply(&mut doc, &mut sel, &mut last, c) {
            Ok((_, Effect::Warnings(w))) => {
                row.ok_cmds += 1;
                row.warnings += w.len();
            }
            Ok(_) => row.ok_cmds += 1,
            Err(_) => row.failed_cmds += 1,
        }
    }
    doc.ensure_meshes();
    row.shapes = doc.shapes.len();
    row.hole_cut = has_cutting_hole(&doc);
    let p = &BENCH[prompt.min(BENCH.len() - 1)];
    let mut s = 0;
    if row.ok_cmds > 0 && row.shapes > 0 {
        s += 40;
    }
    if row.failed_cmds == 0 && row.ok_cmds > 0 {
        s += 20;
    }
    if row.warnings == 0 && row.shapes > 0 {
        s += 25;
    }
    if row.shapes > 0 && (!p.needs_hole || row.hole_cut) {
        s += 15;
    }
    row.score = s;
    if row.shapes == 0 {
        row.note = "built nothing".into();
    } else if p.needs_hole && !row.hole_cut {
        row.note = "hole not cut (not grouped)".into();
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routing_rules() {
        assert_eq!(classify_rules("make it red"), Some(true));
        assert_eq!(classify_rules("move the peg 5 mm left"), Some(true));
        assert_eq!(classify_rules("make the hole bigger"), Some(true));
        assert_eq!(classify_rules("add a 5 mm hole in the middle"), Some(true));
        assert_eq!(classify_rules("make a phone stand with a cable slot"), Some(false));
        assert_eq!(classify_rules("design a gearbox housing"), Some(false));
        assert_eq!(classify_rules("a castle"), None);
        assert_eq!(classify_rules("a desk organiser with three pen slots and a phone dock"), Some(false));
        assert_eq!(classify_rules("the peg should be blue"), None);
        assert_eq!(parse_router(" quick."), Some(true));
        assert_eq!(parse_router("<think>no</think>BUILD"), Some(false));
        assert_eq!(parse_router("hmm"), None);
    }

    #[test]
    fn cost_and_months() {
        // 4000 chars = 1000 tokens at $3/M in + 700 tokens at $15/M out
        assert!((estimate_cost(4000, 3.0, 15.0) - 0.0135).abs() < 1e-9);
        assert_eq!(month_key(1_764_460_800), "2025-11");
        assert_eq!(month_key(1_767_225_600), "2026-01");
        assert_eq!(dollars(0.0042), "$0.0042");
        assert_eq!(dollars(1.5), "$1.50");
    }

    #[test]
    fn scoring_rewards_cut_holes() {
        let (_, good) = copilot::parse_ai_content(copilot::EXAMPLE_ANSWER).unwrap();
        let r = score("m", 0, Ok(good.clone()), 1.0, 0.0);
        assert_eq!(r.score, 100, "{r:?}");
        // the same hole left ungrouped cuts nothing
        let loose: Vec<Command> = good.into_iter().filter(|c| c.action != "group").collect();
        let r = score("m", 0, Ok(loose), 1.0, 0.0);
        assert!(r.score < 100 && !r.hole_cut && r.note.contains("hole"), "{r:?}");
        assert_eq!(score("m", 0, Err("timeout".into()), 1.0, 0.0).score, 0);
    }
}
