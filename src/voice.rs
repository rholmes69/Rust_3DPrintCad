//! Voice Copilot: speech input and spoken confirmations with the speech engine built
//! into Windows (System.Speech: offline, no model download), driven through a hidden
//! helper PowerShell process. Also cleans up common mis-hearings of 3D terms.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};

#[derive(Debug, Clone, PartialEq)]
pub enum VoiceEvent {
    Ready,
    Listening,
    Heard { text: String, confidence: f32 },
    Nothing,
    Error(String),
}

/// Helper script: one command per stdin line (ONCE = listen for one utterance, SAY <text>).
const SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
function Out($s) { [Console]::Out.WriteLine($s); [Console]::Out.Flush() }
try {
    Add-Type -AssemblyName System.Speech
    $rec = New-Object System.Speech.Recognition.SpeechRecognitionEngine
    $rec.LoadGrammar((New-Object System.Speech.Recognition.DictationGrammar))
    $rec.SetInputToDefaultAudioDevice()
    $rec.InitialSilenceTimeout = [TimeSpan]::FromSeconds(6)
    $rec.EndSilenceTimeout = [TimeSpan]::FromSeconds(0.8)
    $rec.BabbleTimeout = [TimeSpan]::FromSeconds(4)
    $tts = New-Object System.Speech.Synthesis.SpeechSynthesizer
    $tts.SetOutputToDefaultAudioDevice()
} catch { Out ('ERROR ' + $_.Exception.Message); exit 1 }
Out 'READY'
while ($null -ne ($line = [Console]::In.ReadLine())) {
    if ($line -eq 'ONCE') {
        Out 'LISTENING'
        try {
            $r = $rec.Recognize([TimeSpan]::FromSeconds(15))
            if ($r -and $r.Text) { Out ('HEARD ' + [math]::Round($r.Confidence, 2) + ' ' + $r.Text) } else { Out 'NOTHING' }
        } catch { Out ('ERROR ' + $_.Exception.Message) }
    } elseif ($line.StartsWith('SAY ')) {
        try { $tts.Speak($line.Substring(4)) } catch { }
    } elseif ($line -eq 'QUIT') { break }
}
"#;

pub struct Voice {
    child: Child,
    stdin: ChildStdin,
    pub events: Receiver<VoiceEvent>,
}

impl Drop for Voice {
    fn drop(&mut self) {
        let _ = writeln!(self.stdin, "QUIT");
        let _ = self.child.kill();
    }
}

pub fn parse_line(line: &str) -> Option<VoiceEvent> {
    let line = line.trim();
    Some(if line == "READY" {
        VoiceEvent::Ready
    } else if line == "LISTENING" {
        VoiceEvent::Listening
    } else if line == "NOTHING" {
        VoiceEvent::Nothing
    } else if let Some(rest) = line.strip_prefix("HEARD ") {
        let (conf, text) = rest.split_once(' ').unwrap_or(("0", rest));
        VoiceEvent::Heard { text: text.trim().to_string(), confidence: conf.replace(',', ".").parse().unwrap_or(0.0) }
    } else if let Some(e) = line.strip_prefix("ERROR ") {
        VoiceEvent::Error(e.to_string())
    } else {
        return None;
    })
}

impl Voice {
    /// Start the speech helper; `wake` runs whenever an event arrives.
    pub fn start(wake: impl Fn() + Send + 'static) -> Result<Voice, String> {
        use base64::Engine;
        let utf16: Vec<u8> = SCRIPT.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        let encoded = base64::engine::general_purpose::STANDARD.encode(utf16);
        let mut cmd = Command::new("powershell");
        cmd.args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = cmd.spawn().map_err(|e| format!("couldn't start Windows speech: {e}"))?;
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        let (tx, rx) = channel();
        std::thread::Builder::new()
            .name("voice".into())
            .spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    if let Some(ev) = parse_line(&line) {
                        if tx.send(ev).is_err() {
                            break;
                        }
                        wake();
                    }
                }
                let _ = tx.send(VoiceEvent::Error("speech helper stopped".into()));
                wake();
            })
            .map_err(|e| e.to_string())?;
        Ok(Voice { child, stdin, events: rx })
    }

    pub fn listen(&mut self) {
        let _ = writeln!(self.stdin, "ONCE");
        let _ = self.stdin.flush();
    }

    pub fn say(&mut self, text: &str) {
        let t = text.replace(['\r', '\n'], " ");
        if !t.trim().is_empty() {
            let _ = writeln!(self.stdin, "SAY {}", t.trim());
            let _ = self.stdin.flush();
        }
    }
}

// ------------------------------------------------------------------ text clean-up

const FIXES: &[(&str, &str)] = &[
    ("queue", "cube"),
    ("queues", "cubes"),
    ("cue", "cube"),
    ("cuba", "cube"),
    ("whole", "hole"),
    ("wholes", "holes"),
    ("spear", "sphere"),
    ("spheres", "spheres"),
    ("taurus", "torus"),
    ("torres", "torus"),
    ("tourist", "torus"),
    ("cylinders", "cylinders"),
    ("silinder", "cylinder"),
    ("pyramids", "pyramids"),
    ("hinged", "hinge"),
    ("gears", "gears"),
    ("millimeters", "mm"),
    ("millimetres", "mm"),
    ("millimeter", "mm"),
    ("millimetre", "mm"),
    ("mil", "mm"),
    ("mils", "mm"),
    ("centimeters", "cm"),
    ("centimetres", "cm"),
    ("degree", "°"),
    ("degrees", "°"),
];

fn small_number(w: &str) -> Option<u32> {
    const ONES: [&str; 20] = [
        "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven", "twelve", "thirteen",
        "fourteen", "fifteen", "sixteen", "seventeen", "eighteen", "nineteen",
    ];
    const TENS: [&str; 8] = ["twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety"];
    if let Some(i) = ONES.iter().position(|x| *x == w) {
        return Some(i as u32);
    }
    TENS.iter().position(|x| *x == w).map(|i| (i as u32 + 2) * 10)
}

/// Spoken numbers to digits: "twenty five" -> 25, "two point five" -> 2.5, "a hundred and twenty" -> 120.
fn numbers_to_digits(words: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let w = words[i].as_str();
        let start_hundred = (w == "a" || w == "one") && words.get(i + 1).is_some_and(|n| n == "hundred");
        if small_number(w).is_none() && !start_hundred && w != "hundred" {
            out.push(words[i].clone());
            i += 1;
            continue;
        }
        let mut value: u32 = 0;
        let mut cur: u32 = 0;
        let mut j = i;
        let mut any = false;
        while j < words.len() {
            let x = words[j].as_str();
            if let Some(n) = small_number(x) {
                // "twenty five" adds; "five five" would be two numbers
                if any && cur % 10 != 0 && n < 10 || any && n >= 10 && cur % 100 != 0 {
                    break;
                }
                cur += n;
                any = true;
            } else if x == "hundred" {
                cur = cur.max(1) * 100;
                any = true;
            } else if (x == "a" && j == i) || (x == "and" && any && words.get(j + 1).is_some_and(|n| small_number(n).is_some())) {
            } else {
                break;
            }
            j += 1;
        }
        value += cur;
        let mut text = value.to_string();
        // decimals: "point five", "point two five"
        if words.get(j).is_some_and(|p| p == "point") {
            let mut digits = String::new();
            let mut k = j + 1;
            while let Some(d) = words.get(k).and_then(|w| small_number(w)).filter(|d| *d < 10) {
                digits.push(char::from_digit(d, 10).unwrap());
                k += 1;
            }
            if !digits.is_empty() {
                text = format!("{text}.{digits}");
                j = k;
            }
        }
        out.push(text);
        i = j.max(i + 1);
    }
    out
}

/// Clean up a dictated request: 3D-term mis-hearings, spoken numbers and units.
pub fn fix_terms(text: &str) -> String {
    let words: Vec<String> = text
        .split_whitespace()
        .map(|w| {
            let lower = w.to_lowercase();
            let core = lower.trim_matches(|c: char| !c.is_alphanumeric());
            match FIXES.iter().find(|(a, _)| *a == core) {
                Some((_, b)) => b.to_string(),
                None => core.to_string(),
            }
        })
        .filter(|w| !w.is_empty())
        .collect();
    let words = numbers_to_digits(&words);
    // "20 by 30 by 5" -> "20 x 30 x 5"
    let mut out: Vec<String> = Vec::new();
    for (i, w) in words.iter().enumerate() {
        let is_num = |s: &String| s.parse::<f32>().is_ok();
        if w == "by" && i > 0 && is_num(&words[i - 1]) && words.get(i + 1).is_some_and(is_num) {
            out.push("x".into());
        } else if w == "°" && !out.is_empty() {
            let last = out.pop().unwrap();
            out.push(format!("{last}°"));
        } else {
            out.push(w.clone());
        }
    }
    out.join(" ")
}

/// Turn a Copilot log line into something pleasant to hear.
pub fn speakable(text: &str) -> String {
    let mut s = text.replace(['"', '“', '”'], "");
    // 20x30x5 mm -> 20 by 30 by 5 millimetres
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    for (i, c) in chars.iter().enumerate() {
        if *c == 'x' && i > 0 && i + 1 < chars.len() && chars[i - 1].is_ascii_digit() && chars[i + 1].is_ascii_digit() {
            out.push_str(" by ");
        } else {
            out.push(*c);
        }
    }
    s = out.replace(" mm", " millimetres").replace("°", " degrees");
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixes_common_mishearings() {
        assert_eq!(fix_terms("Add a queue twenty millimeters wide"), "add a cube 20 mm wide");
        assert_eq!(fix_terms("make a whole in the middle"), "make a hole in the middle");
        assert_eq!(fix_terms("a plate sixty by forty by four"), "a plate 60 x 40 x 4");
        assert_eq!(fix_terms("rotate it forty five degrees"), "rotate it 45°");
        assert_eq!(fix_terms("a two point five mil hole"), "a 2.5 mm hole");
        assert_eq!(fix_terms("a hundred and twenty"), "120");
        assert_eq!(fix_terms("add a taurus"), "add a torus");
        assert_eq!(fix_terms("one cylinder"), "1 cylinder");
    }

    #[test]
    fn helper_protocol_and_speech() {
        assert_eq!(parse_line("HEARD 0.87 add a cube"), Some(VoiceEvent::Heard { text: "add a cube".into(), confidence: 0.87 }));
        assert_eq!(parse_line("HEARD 0,5 hi"), Some(VoiceEvent::Heard { text: "hi".into(), confidence: 0.5 }));
        assert_eq!(parse_line("ERROR no microphone"), Some(VoiceEvent::Error("no microphone".into())));
        assert_eq!(parse_line("garbage"), None);
        assert_eq!(speakable("added hole \"Hole\" 5x5x6 mm"), "added hole Hole 5 by 5 by 6 millimetres");
    }
}
