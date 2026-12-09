//! A read-only link to an Elegoo Centauri Carbon on the local network, over SDCP v3: UDP
//! discovery on port 3000 and a JSON WebSocket on port 3030 (`ws://<ip>:3030/websocket`).
//!
//! The protocol is not published by Elegoo; this follows the community notes (pycentauri's
//! `docs/PROTOCOL.md`, from Elegoo's own `elegoo-link` SDK and live captures). The printer's
//! firmware is known to crash, killing a running print, when it gets commands it does not
//! expect, so TinkerRust only ever sends the two confirmed read commands: Cmd 0 (status) and
//! Cmd 1 (attributes). Nothing is started, paused, stopped or changed, and nothing goes to
//! Elegoo's cloud. The Centauri Carbon 2 speaks MQTT instead; that client is in `cc2.rs`, and
//! [`Link`] picks the right one for the printer.

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const DISCOVERY_PORT: u16 = 3000;
pub const WS_PORT: u16 = 3030;
/// Status, then a status frame on `sdcp/status/<id>`.
const CMD_STATUS: u32 = 0;
/// Attributes (name, firmware), then a frame on `sdcp/attributes/<id>`.
const CMD_ATTRIBUTES: u32 = 1;
/// How often the status is asked for (the printer's own pushes can't be relied on).
const POLL: Duration = Duration::from_secs(2);

/// Which protocol the printer speaks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Not known yet: asked on connecting.
    #[default]
    Auto,
    /// Centauri Carbon: SDCP over a WebSocket.
    Carbon,
    /// Centauri Carbon 2: MQTT, in LAN Only mode, with an access code.
    Carbon2,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Auto => "Centauri",
            Kind::Carbon => "Centauri Carbon",
            Kind::Carbon2 => "Centauri Carbon 2",
        }
    }
}

/// The connection settings (in `settings.json`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LinkSettings {
    /// Off until the user turns it on.
    pub enabled: bool,
    /// The printer's IP address or host name.
    pub host: String,
    /// Carbon: the mainboard id; Carbon 2: the serial number (both from discovery). Requests are
    /// addressed to it.
    pub mainboard_id: String,
    pub name: String,
    /// A desktop notification when a print finishes or fails.
    pub notify: bool,
    pub kind: Kind,
    /// Carbon 2 only: the access code shown on the printer (its MQTT password). Stays in the
    /// settings file on this computer.
    pub access_code: String,
}

impl Default for LinkSettings {
    fn default() -> Self {
        LinkSettings { enabled: false, host: String::new(), mainboard_id: String::new(), name: String::new(), notify: true, kind: Kind::Auto, access_code: String::new() }
    }
}

// ------------------------------------------------------------ discovery

/// A printer that answered the discovery broadcast.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub ip: String,
    pub name: String,
    pub mainboard_id: String,
    pub firmware: String,
    pub kind: Kind,
    /// Carbon 2: whether LAN Only mode is on (needed for the local connection).
    pub lan_only: Option<bool>,
}

pub fn parse_discovery(text: &str, ip: &str) -> Option<Found> {
    let v: Value = serde_json::from_str(strip_prefix(text)).ok()?;
    let d = v.get("Data").unwrap_or(&v);
    let s = |k: &str| d.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let id = s("MainboardID");
    if id.is_empty() {
        return None;
    }
    let ip = Some(s("MainboardIP")).filter(|x| !x.is_empty()).unwrap_or_else(|| ip.to_string());
    let name = [s("Name"), s("MachineName")].into_iter().find(|x| !x.is_empty()).unwrap_or_else(|| "Centauri".into());
    Some(Found { ip, name, mainboard_id: id, firmware: s("FirmwareVersion"), kind: Kind::Carbon, lan_only: None })
}

/// Broadcasts `M99999` on UDP port 3000 (three times, as packets can drop) and collects the
/// answers for `wait`. Only the original Centauri Carbon answers; the Carbon 2 doesn't.
pub fn discover(wait: Duration) -> Result<Vec<Found>, String> {
    let sock = UdpSocket::bind("0.0.0.0:0").map_err(|e| format!("could not open a UDP socket: {e}"))?;
    sock.set_broadcast(true).map_err(|e| e.to_string())?;
    sock.set_read_timeout(Some(Duration::from_millis(200))).map_err(|e| e.to_string())?;
    let start = Instant::now();
    let mut sent = 0u32;
    let mut out: Vec<Found> = vec![];
    let mut buf = [0u8; 4096];
    while start.elapsed() < wait {
        if sent < 3 && start.elapsed() >= Duration::from_millis(700) * sent {
            sock.send_to(b"M99999", ("255.255.255.255", DISCOVERY_PORT)).map_err(|e| format!("could not send the discovery broadcast: {e}"))?;
            sent += 1;
        }
        if let Ok((n, from)) = sock.recv_from(&mut buf) {
            if let Some(f) = parse_discovery(&String::from_utf8_lossy(&buf[..n]), &from.ip().to_string()) {
                if !out.iter().any(|x| x.mainboard_id == f.mainboard_id) {
                    out.push(f);
                }
            }
        }
    }
    Ok(out)
}

/// Looks for both kinds of printer at once (Carbon on UDP 3000, Carbon 2 on UDP 52700).
pub fn discover_all(wait: Duration) -> Result<Vec<Found>, String> {
    let cc2 = std::thread::spawn(move || crate::cc2::discover(None, wait));
    let mut out = discover(wait);
    let more = cc2.join().unwrap_or_else(|_| Err("discovery stopped".into()));
    match (&mut out, more) {
        (Ok(list), Ok(m)) => list.extend(m),
        (Err(_), Ok(m)) => out = Ok(m),
        _ => {}
    }
    out
}

// ------------------------------------------------------------ messages

/// What the printer is doing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    /// `PrintInfo.Status` (see [`state_name`]).
    pub code: i64,
    pub file: String,
    /// Percent.
    pub progress: f32,
    pub layer: u32,
    pub layers: u32,
    /// Seconds into the print, and the whole print.
    pub elapsed: f64,
    pub total: f64,
    /// (actual, target) °C.
    pub nozzle: (f32, f32),
    pub bed: (f32, f32),
    pub chamber: (f32, f32),
}

/// `PrintInfo.Status` codes from Elegoo's SDK.
pub fn state_name(code: i64) -> &'static str {
    match code {
        0 => "Idle",
        1 => "Homing",
        5 => "Pausing",
        6 => "Paused",
        7 => "Stopping",
        8 => "Stopped",
        9 => "Finished",
        10 => "Checking the file",
        11 => "Checking the printer",
        12 => "Resuming",
        13 => "Printing",
        14 => "Error",
        15 => "Levelling the bed",
        16 => "Heating",
        17 => "Resonance test",
        18 => "Starting the print",
        19 => "Levelling done",
        20 => "Heated",
        21 => "Homed",
        22 => "Resonance test done",
        _ => "Busy",
    }
}

impl Status {
    pub fn state(&self) -> &'static str {
        state_name(self.code)
    }

    /// A print is under way (including paused and getting ready).
    pub fn active(&self) -> bool {
        !matches!(self.code, 0 | 8 | 9 | 14 | 19..=22) && (self.layers > 0 || !self.file.is_empty() || matches!(self.code, 13 | 5 | 6 | 12 | 18))
    }

    /// Seconds left, from the printer's own total.
    pub fn left(&self) -> Option<f64> {
        (self.total > 0.0 && self.active()).then(|| (self.total - self.elapsed).max(0.0))
    }
}

/// Some firmware puts the message length in front of the JSON ("123{...}").
fn strip_prefix(text: &str) -> &str {
    text.trim_start_matches(|c: char| c.is_ascii_digit() || c.is_whitespace())
}

fn num(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// (actual, target): firmware V1.1 sends scalars and `TempTarget*`; older firmware sends
/// `[target, actual]` pairs.
fn temp(s: &Value, actual: &str, target: &str) -> (f32, f32) {
    match s.get(actual) {
        Some(Value::Array(a)) if a.len() >= 2 => (num(a.get(1)).unwrap_or(0.0) as f32, num(a.first()).unwrap_or(0.0) as f32),
        v => (num(v).unwrap_or(0.0) as f32, num(s.get(target)).unwrap_or(0.0) as f32),
    }
}

/// The status in a status frame (`Data.Status`, or `Status` at the top on some firmware).
pub fn parse_status(v: &Value) -> Option<Status> {
    let s = v.pointer("/Data/Status").or_else(|| v.get("Status")).filter(|s| s.is_object())?;
    let p = s.get("PrintInfo").cloned().unwrap_or(Value::Null);
    let layer = num(p.get("CurrentLayer")).unwrap_or(0.0).max(0.0) as u32;
    let layers = num(p.get("TotalLayer")).unwrap_or(0.0).max(0.0) as u32;
    let elapsed = num(p.get("CurrentTicks")).unwrap_or(0.0);
    let total = num(p.get("TotalTicks")).unwrap_or(0.0);
    let progress = num(p.get("Progress")).map(|x| x as f32).unwrap_or_else(|| if layers > 0 { layer as f32 / layers as f32 * 100.0 } else { 0.0 });
    Some(Status {
        code: num(p.get("Status")).unwrap_or(0.0) as i64,
        file: p.get("Filename").and_then(Value::as_str).unwrap_or("").to_string(),
        progress: progress.clamp(0.0, 100.0),
        layer,
        layers,
        elapsed,
        total,
        nozzle: temp(s, "TempOfNozzle", "TempTargetNozzle"),
        bed: temp(s, "TempOfHotbed", "TempTargetHotbed"),
        chamber: temp(s, "TempOfBox", "TempTargetBox"),
    })
}

/// The printer's name, firmware and mainboard id, from an attributes frame.
pub fn parse_attributes(v: &Value) -> Option<(String, String, String)> {
    let a = v.pointer("/Data/Attributes").or_else(|| v.get("Attributes")).filter(|a| a.is_object())?;
    let s = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let id = Some(s("MainboardID")).filter(|x| !x.is_empty()).or_else(|| v.pointer("/Data/MainboardID").and_then(Value::as_str).map(String::from)).unwrap_or_default();
    let name = [s("Name"), s("MachineName")].into_iter().find(|x| !x.is_empty()).unwrap_or_default();
    Some((name, s("FirmwareVersion"), id))
}

/// A frame from the printer.
#[derive(Clone, Debug, PartialEq)]
pub enum Frame {
    Status(Status),
    Attributes { name: String, firmware: String, mainboard_id: String },
    Other,
}

pub fn parse_frame_text(text: &str) -> Frame {
    let Ok(v) = serde_json::from_str::<Value>(strip_prefix(text)) else { return Frame::Other };
    let topic = v.get("Topic").and_then(Value::as_str).unwrap_or("");
    if topic.starts_with("sdcp/status") || (topic.is_empty() && v.pointer("/Data/Status").is_some()) {
        if let Some(s) = parse_status(&v) {
            return Frame::Status(s);
        }
    }
    if topic.starts_with("sdcp/attributes") || v.pointer("/Data/Attributes").is_some() {
        if let Some((name, firmware, mainboard_id)) = parse_attributes(&v) {
            return Frame::Attributes { name, firmware, mainboard_id };
        }
    }
    Frame::Other
}

fn now_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

/// A request in the SDCP envelope. Only [`CMD_STATUS`] and [`CMD_ATTRIBUTES`] are ever sent.
fn request(cmd: u32, mainboard: &str, id: u64) -> String {
    debug_assert!(cmd == CMD_STATUS || cmd == CMD_ATTRIBUTES, "TinkerRust only reads from the printer");
    json!({
        "Id": mainboard,
        "Topic": format!("sdcp/request/{mainboard}"),
        "Data": {"Cmd": cmd, "Data": {}, "RequestID": format!("{id:032x}"), "MainboardID": mainboard, "TimeStamp": now_ms() as u64, "From": 1}
    })
    .to_string()
}

// ------------------------------------------------------------ WebSocket (client, text frames)

/// A small xorshift generator for WebSocket keys and masks (they need not be secret).
pub(crate) struct Rng(u64);

impl Rng {
    pub(crate) fn new() -> Rng {
        let t = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1);
        let local = 0u8;
        Rng(t ^ (&local as *const u8 as u64).rotate_left(29) | 1)
    }

    pub(crate) fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// Encodes one client frame (always masked, as RFC 6455 requires of clients).
pub fn encode_frame(opcode: u8, payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
    let mut f = vec![0x80 | opcode];
    match payload.len() {
        n if n < 126 => f.push(0x80 | n as u8),
        n if n <= 0xffff => {
            f.push(0x80 | 126);
            f.extend((n as u16).to_be_bytes());
        }
        n => {
            f.push(0x80 | 127);
            f.extend((n as u64).to_be_bytes());
        }
    }
    f.extend(mask);
    f.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    f
}

/// One frame at the start of `buf`: (fin, opcode, payload, bytes used); None if incomplete.
pub fn decode_frame(buf: &[u8]) -> Result<Option<(bool, u8, Vec<u8>, usize)>, String> {
    if buf.len() < 2 {
        return Ok(None);
    }
    let (fin, op, masked) = (buf[0] & 0x80 != 0, buf[0] & 0x0f, buf[1] & 0x80 != 0);
    let (len, mut at) = match buf[1] & 0x7f {
        126 if buf.len() >= 4 => (u16::from_be_bytes([buf[2], buf[3]]) as usize, 4),
        127 if buf.len() >= 10 => (u64::from_be_bytes(buf[2..10].try_into().unwrap_or_default()) as usize, 10),
        126 | 127 => return Ok(None),
        n => (n as usize, 2),
    };
    if len > 32 << 20 {
        return Err(format!("the printer sent a {len}-byte message"));
    }
    let mask = if masked {
        if buf.len() < at + 4 {
            return Ok(None);
        }
        at += 4;
        Some([buf[at - 4], buf[at - 3], buf[at - 2], buf[at - 1]])
    } else {
        None
    };
    if buf.len() < at + len {
        return Ok(None);
    }
    let mut payload = buf[at..at + len].to_vec();
    if let Some(m) = mask {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= m[i % 4];
        }
    }
    Ok(Some((fin, op, payload, at + len)))
}

/// A WebSocket client for text messages, enough for SDCP.
pub struct Ws {
    s: TcpStream,
    buf: Vec<u8>,
    partial: Vec<u8>,
    rng: Rng,
}

impl Ws {
    /// Connects and upgrades; `timeout` covers the connect and each read.
    pub fn connect(host: &str, port: u16, path: &str, timeout: Duration) -> Result<Ws, String> {
        let addr = (host, port).to_socket_addrs().map_err(|e| format!("unknown printer address {host}: {e}"))?.next().ok_or_else(|| format!("unknown printer address {host}"))?;
        let s = TcpStream::connect_timeout(&addr, timeout).map_err(|e| format!("could not reach {host}:{port}: {e}"))?;
        s.set_read_timeout(Some(timeout)).map_err(|e| e.to_string())?;
        s.set_write_timeout(Some(timeout)).map_err(|e| e.to_string())?;
        let _ = s.set_nodelay(true);
        let mut ws = Ws { s, buf: vec![], partial: vec![], rng: Rng::new() };
        let key: Vec<u8> = (0..2).flat_map(|_| ws.rng.next().to_le_bytes()).collect();
        let key = base64::engine::general_purpose::STANDARD.encode(key);
        let req = format!("GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n");
        ws.s.write_all(req.as_bytes()).map_err(|e| format!("could not talk to {host}: {e}"))?;
        let mut chunk = [0u8; 2048];
        let end = loop {
            if let Some(i) = ws.buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break i + 4;
            }
            if ws.buf.len() > 16 * 1024 {
                return Err(format!("{host} did not answer as a printer"));
            }
            let n = ws.s.read(&mut chunk).map_err(|e| format!("no answer from {host}: {e}"))?;
            if n == 0 {
                return Err(format!("{host} closed the connection"));
            }
            ws.buf.extend_from_slice(&chunk[..n]);
        };
        let head = String::from_utf8_lossy(&ws.buf[..end]).to_string();
        let first = head.lines().next().unwrap_or("").to_string();
        if !first.split_whitespace().nth(1).is_some_and(|c| c == "101") {
            let body = String::from_utf8_lossy(&ws.buf[end..]).trim().to_string();
            return Err(if body.contains("too many client") { "the printer already has 5 connections open (its limit); close another app that watches it".into() } else { format!("{host} refused the connection ({first})") });
        }
        ws.buf.drain(..end);
        Ok(ws)
    }

    fn send(&mut self, opcode: u8, payload: &[u8]) -> Result<(), String> {
        let m = self.rng.next().to_le_bytes();
        let f = encode_frame(opcode, payload, [m[0], m[1], m[2], m[3]]);
        self.s.write_all(&f).map_err(|e| format!("lost the connection to the printer: {e}"))
    }

    pub fn send_text(&mut self, t: &str) -> Result<(), String> {
        self.send(1, t.as_bytes())
    }

    /// The next text message; `Ok(None)` when nothing came before the read timeout.
    pub fn recv(&mut self) -> Result<Option<String>, String> {
        let mut chunk = [0u8; 8192];
        loop {
            while let Some((fin, op, payload, used)) = decode_frame(&self.buf)? {
                self.buf.drain(..used);
                match op {
                    0 | 1 => {
                        self.partial.extend(payload);
                        if fin {
                            let t = String::from_utf8_lossy(&self.partial).to_string();
                            self.partial.clear();
                            return Ok(Some(t));
                        }
                    }
                    8 => return Err("the printer closed the connection".into()),
                    9 => self.send(10, &payload)?,
                    _ => {}
                }
            }
            match self.s.read(&mut chunk) {
                Ok(0) => return Err("the printer closed the connection".into()),
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => return Ok(None),
                Err(e) => return Err(format!("lost the connection to the printer: {e}")),
            }
        }
    }

    pub fn set_read_timeout(&self, t: Duration) {
        let _ = self.s.set_read_timeout(Some(t));
    }
}

// ------------------------------------------------------------ the link

/// What the link reports to the window.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Connected { name: String, firmware: String, mainboard_id: String, kind: Kind },
    Status(Status),
    Problem(String),
    /// The answer to a command the user sent: what it was, the printer's code (0 = done, -1 =
    /// not sent) and a sentence for the window.
    Reply { what: &'static str, code: i64, text: String },
}

/// The newest status from any link, for the Copilot and MCP.
static LATEST: Mutex<Option<(Status, String, Instant)>> = Mutex::new(None);

fn set_latest(s: &Status, name: &str) {
    if let Ok(mut l) = LATEST.lock() {
        *l = Some((s.clone(), name.to_string(), Instant::now()));
    }
}

/// The newest status if it is less than `max_age` old, with the printer's name.
pub fn latest(max_age: Duration) -> Option<(Status, String)> {
    LATEST.lock().ok()?.as_ref().filter(|l| l.2.elapsed() <= max_age).map(|l| (l.0.clone(), l.1.clone()))
}

/// A background thread that keeps a connection open and follows the status, reconnecting when
/// the printer goes away. Dropping it closes the connection.
pub struct Link {
    stop: Arc<AtomicBool>,
    pub rx: mpsc::Receiver<Event>,
    /// The host, kind and access code it was started with (a change restarts it).
    pub started: (String, Kind, String),
    cmd: mpsc::Sender<crate::cc2::Control>,
}

impl Link {
    pub fn key(l: &LinkSettings) -> (String, Kind, String) {
        (l.host.trim().to_string(), l.kind, l.access_code.trim().to_string())
    }

    pub fn start(l: &LinkSettings, wake: impl Fn() + Send + 'static) -> Link {
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let (cmd, cmd_rx) = mpsc::channel();
        let (l2, st) = (l.clone(), stop.clone());
        std::thread::Builder::new()
            .name("printer-link".into())
            .spawn(move || run(l2, &st, &tx, &cmd_rx, &wake))
            .expect("could not start the printer thread");
        Link { stop, rx, started: Link::key(l), cmd }
    }

    /// Sends a command the user clicked for (Carbon 2 only). A command that can't go out at once
    /// is dropped and reported, never kept to be sent later.
    pub fn send(&self, c: crate::cc2::Control) {
        let _ = self.cmd.send(c);
    }
}

/// Reports and drops commands that arrived while there was no connection to send them on.
fn refuse_waiting(cmd: &mpsc::Receiver<crate::cc2::Control>, tx: &mpsc::Sender<Event>, why: &str) {
    for c in cmd.try_iter() {
        let _ = tx.send(Event::Reply { what: c.what(), code: -1, text: format!("Not sent: {why}.") });
    }
}

/// Which printer is at `host`, with its id: a Carbon 2 answers its discovery request when asked
/// directly; anything else is taken to be a Carbon.
fn identify(l: &LinkSettings) -> (Kind, String, String, Option<bool>) {
    let host = l.host.trim();
    if l.kind != Kind::Carbon {
        if let Ok(found) = crate::cc2::discover(Some(host), Duration::from_millis(1500)) {
            if let Some(f) = found.into_iter().next() {
                return (Kind::Carbon2, f.mainboard_id, f.name, f.lan_only);
            }
        }
        if l.kind == Kind::Carbon2 {
            return (Kind::Carbon2, l.mainboard_id.clone(), l.name.clone(), None);
        }
    }
    (Kind::Carbon, if l.kind == Kind::Carbon { l.mainboard_id.clone() } else { String::new() }, l.name.clone(), None)
}

fn run(l: LinkSettings, stop: &AtomicBool, tx: &mpsc::Sender<Event>, cmd: &mpsc::Receiver<crate::cc2::Control>, wake: &dyn Fn()) {
    let (kind, id, name, lan_only) = identify(&l);
    if kind == Kind::Carbon2 {
        if tx.send(Event::Connected { name: name.clone(), firmware: String::new(), mainboard_id: id.clone(), kind }).is_err() {
            return;
        }
        wake();
        return run_cc2(&l, &id, &name, lan_only, stop, tx, cmd, wake);
    }
    // the original Carbon stays read-only: its firmware is known to crash on unexpected commands
    let tx2 = tx.clone();
    let refuse = move || refuse_waiting(cmd, &tx2, "print commands work only with the Centauri Carbon 2");
    run_carbon(l.host.trim(), id, stop, tx, &|| {
        refuse();
        wake();
    })
}

fn wait(stop: &AtomicBool, d: Duration) -> bool {
    let until = Instant::now() + d;
    while Instant::now() < until {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn run_cc2(l: &LinkSettings, sn: &str, name: &str, lan_only: Option<bool>, stop: &AtomicBool, tx: &mpsc::Sender<Event>, cmd: &mpsc::Receiver<crate::cc2::Control>, wake: &dyn Fn()) {
    let host = l.host.trim();
    let mut backoff = Duration::from_secs(2);
    while !stop.load(Ordering::Relaxed) {
        refuse_waiting(cmd, tx, "the printer is not connected");
        let problem = if sn.is_empty() {
            format!("no Centauri Carbon 2 answered at {host}; check the address, or use Find printers")
        } else if l.access_code.trim().is_empty() {
            "type the access code shown on the printer (Settings > Network > LAN Only Mode)".to_string()
        } else {
            match session_cc2(host, sn, l.access_code.trim(), name, stop, tx, cmd, wake) {
                Ok(()) => return,
                Err(e) if lan_only == Some(false) => format!("{e}. LAN Only mode is off on the printer: turn it on in Settings > Network"),
                Err(e) => e,
            }
        };
        if tx.send(Event::Problem(problem)).is_err() {
            return;
        }
        refuse_waiting(cmd, tx, "the printer is not connected");
        wake();
        if !wait(stop, backoff) {
            return;
        }
        backoff = (backoff * 2).min(Duration::from_secs(30));
    }
}

#[allow(clippy::too_many_arguments)]
fn session_cc2(host: &str, sn: &str, code: &str, name: &str, stop: &AtomicBool, tx: &mpsc::Sender<Event>, cmd: &mpsc::Receiver<crate::cc2::Control>, wake: &dyn Fn()) -> Result<(), String> {
    use crate::cc2::{Session, Update};
    let mut s = Session::open(host, sn, code)?;
    let mut name = name.to_string();
    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        for c in cmd.try_iter() {
            s.control(c)?;
        }
        s.tick()?;
        let sent = match s.poll()? {
            Update::Reply { what, code } => tx.send(Event::Reply { what, code, text: crate::cc2::reply_text(what, code) }),
            Update::Status(st) => {
                set_latest(&st, &name);
                tx.send(Event::Status(st))
            }
            Update::Attributes { name: n, firmware } => {
                if !n.is_empty() {
                    name = n;
                }
                tx.send(Event::Connected { name: name.clone(), firmware, mainboard_id: sn.to_string(), kind: Kind::Carbon2 })
            }
            Update::Nothing => Ok(()),
        };
        if sent.is_err() {
            return Ok(());
        }
        wake();
        if s.last_heard.elapsed() > Duration::from_secs(30) {
            return Err(format!("no answer from the printer at {host} for 30 s"));
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn run_carbon(host: &str, mut id: String, stop: &AtomicBool, tx: &mpsc::Sender<Event>, wake: &dyn Fn()) {
    let mut backoff = Duration::from_secs(2);
    let mut name = String::new();
    while !stop.load(Ordering::Relaxed) {
        match session(host, &mut id, &mut name, stop, tx, wake) {
            Ok(()) => return,
            Err(e) => {
                if tx.send(Event::Problem(e)).is_err() {
                    return;
                }
                wake();
            }
        }
        if !wait(stop, backoff) {
            return;
        }
        backoff = (backoff * 2).min(Duration::from_secs(30));
    }
}

/// One connection: ask for the attributes once and the status every [`POLL`].
fn session(host: &str, id: &mut String, name: &mut String, stop: &AtomicBool, tx: &mpsc::Sender<Event>, wake: &dyn Fn()) -> Result<(), String> {
    let mut ws = Ws::connect(host, WS_PORT, "/websocket", Duration::from_secs(4))?;
    ws.set_read_timeout(Duration::from_millis(400));
    let started = Instant::now();
    let mut n = 0u64;
    let mut asked_attributes = false;
    let mut last_poll: Option<Instant> = None;
    let mut last_heard = Instant::now();
    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        // without the mainboard id, wait for the attributes the printer sends on connect
        if !id.is_empty() || started.elapsed() > Duration::from_secs(3) {
            if !asked_attributes {
                n += 1;
                ws.send_text(&request(CMD_ATTRIBUTES, id, n))?;
                asked_attributes = true;
            }
            if !id.is_empty() && last_poll.is_none_or(|t| t.elapsed() >= POLL) {
                n += 1;
                ws.send_text(&request(CMD_STATUS, id, n))?;
                last_poll = Some(Instant::now());
            }
        }
        if let Some(text) = ws.recv()? {
            last_heard = Instant::now();
            match parse_frame_text(&text) {
                Frame::Status(s) => {
                    set_latest(&s, name);
                    if tx.send(Event::Status(s)).is_err() {
                        return Ok(());
                    }
                    wake();
                }
                Frame::Attributes { name: nm, firmware, mainboard_id } => {
                    if !mainboard_id.is_empty() {
                        *id = mainboard_id.clone();
                    }
                    *name = nm.clone();
                    if tx.send(Event::Connected { name: nm, firmware, mainboard_id, kind: Kind::Carbon }).is_err() {
                        return Ok(());
                    }
                    wake();
                }
                Frame::Other => {}
            }
        }
        if id.is_empty() && started.elapsed() > Duration::from_secs(10) {
            return Err(format!("{host} did not say which printer it is; use Find printers"));
        }
        if last_heard.elapsed() > Duration::from_secs(15) {
            return Err(format!("no answer from the printer at {host} for 15 s"));
        }
    }
}

/// Connects, asks for the status once and returns it (for the MCP server without a window).
pub fn query_once(host: &str, mainboard_id: &str, timeout: Duration) -> Result<(Status, String), String> {
    let mut ws = Ws::connect(host, WS_PORT, "/websocket", Duration::from_secs(4))?;
    ws.set_read_timeout(Duration::from_millis(300));
    let start = Instant::now();
    let mut id = mainboard_id.to_string();
    let mut name = String::new();
    let (mut asked_attributes, mut asked_status) = (false, false);
    while start.elapsed() < timeout {
        if !asked_attributes && (!id.is_empty() || start.elapsed() > Duration::from_secs(2)) {
            ws.send_text(&request(CMD_ATTRIBUTES, &id, 1))?;
            asked_attributes = true;
        }
        if !asked_status && !id.is_empty() {
            ws.send_text(&request(CMD_STATUS, &id, 2))?;
            asked_status = true;
        }
        if let Some(t) = ws.recv()? {
            match parse_frame_text(&t) {
                Frame::Status(s) => {
                    set_latest(&s, &name);
                    return Ok((s, name));
                }
                Frame::Attributes { name: nm, mainboard_id, .. } => {
                    name = nm;
                    if id.is_empty() && !mainboard_id.is_empty() {
                        id = mainboard_id;
                    }
                }
                Frame::Other => {}
            }
        }
    }
    Err(format!("no status from the printer at {host}"))
}

fn deg(t: (f32, f32)) -> String {
    if t.1 > 0.0 { format!("{:.0} / {:.0} °C", t.0, t.1) } else { format!("{:.0} °C", t.0) }
}

/// One paragraph about the printer, for the Copilot, MCP and notifications.
pub fn status_text(s: &Status, name: &str) -> String {
    let who = if name.is_empty() { "The printer".to_string() } else { format!("The {name}") };
    let mut out = format!("{who} is {}", s.state().to_lowercase());
    if s.active() {
        if !s.file.is_empty() {
            out += &format!(": {}", s.file);
        }
        out += &format!(", {:.0} % done", s.progress);
        if s.layers > 0 {
            out += &format!(", layer {} of {}", s.layer, s.layers);
        }
        if let Some(l) = s.left() {
            out += &format!(", {} left", crate::slicer::format_duration(l));
        }
    }
    out += &format!(". Nozzle {}, bed {}, chamber {}.", deg(s.nozzle), deg(s.bed), deg(s.chamber));
    out
}

/// The printer's status for the Copilot or an MCP client: the window's live link if it is
/// running, else (when `ask` is set and the connection is turned on) one query.
pub fn status_report(ask: bool) -> String {
    if let Some((s, name)) = latest(Duration::from_secs(15)) {
        return status_text(&s, &name);
    }
    let l = crate::settings::Settings::load().printer_link;
    if !l.enabled || l.host.trim().is_empty() {
        return "The printer connection is off. Turn it on in the Printer window (toolbar Printer) and enter the printer's address or use Find printers.".into();
    }
    if !ask {
        return format!("No status from the printer at {} yet.", l.host);
    }
    let (kind, id, name, _) = identify(&l);
    let r = if kind == Kind::Carbon2 {
        if l.access_code.trim().is_empty() {
            return "The printer is a Centauri Carbon 2: type its access code in the Printer window first.".into();
        }
        crate::cc2::query_once(&l.host, &id, l.access_code.trim(), Duration::from_secs(8))
    } else {
        query_once(&l.host, &id, Duration::from_secs(6))
    };
    match r {
        Ok((s, n)) => status_text(&s, [n, name, l.name.clone()].iter().find(|x| !x.is_empty()).map(String::as_str).unwrap_or("")),
        Err(e) => format!("Could not read the printer: {e}."),
    }
}

/// A notification worth sending when the state changes: (title, text).
pub fn transition(prev: Option<&Status>, now: &Status) -> Option<(&'static str, String)> {
    let prev = prev?;
    if prev.code == now.code || !prev.active() {
        return None;
    }
    let file = if now.file.is_empty() { prev.file.clone() } else { now.file.clone() };
    match now.code {
        9 => Some(("Print finished", format!("{file} is done ({}).", crate::slicer::format_duration(now.total.max(prev.elapsed))))),
        14 => Some(("Print failed", format!("{file} stopped with an error at layer {} of {}.", prev.layer, prev.layers))),
        8 => Some(("Print stopped", format!("{file} was stopped at layer {} of {}.", prev.layer, prev.layers))),
        6 if prev.code != 5 => Some(("Print paused", format!("{file} is paused at layer {}.", prev.layer))),
        _ => None,
    }
}

/// A Windows desktop notification (through PowerShell; nothing is installed).
pub fn notify(title: &str, text: &str) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const SCRIPT: &str = r#"$ErrorActionPreference='Stop'
[void][Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime]
$x = [Windows.UI.Notifications.ToastNotificationManager]::GetTemplateContent([Windows.UI.Notifications.ToastTemplateType]::ToastText02)
$t = $x.GetElementsByTagName('text')
[void]$t.Item(0).AppendChild($x.CreateTextNode($env:TR_TOAST_TITLE))
[void]$t.Item(1).AppendChild($x.CreateTextNode($env:TR_TOAST_TEXT))
$app = '{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe'
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier($app).Show([Windows.UI.Notifications.ToastNotification]::new($x))"#;
        // the text goes in environment variables, never into the script itself
        let _ = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", SCRIPT])
            .env("TR_TOAST_TITLE", format!("TinkerRust: {title}"))
            .env("TR_TOAST_TEXT", text)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x0800_0000)
            .spawn();
    }
    #[cfg(not(windows))]
    let _ = (title, text);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    const STATUS: &str = r#"{"Id":"x","Data":{"Status":{"CurrentStatus":[1],"TempOfHotbed":60.04,"TempOfNozzle":210.4,"TempOfBox":29.2,"TempTargetHotbed":60,"TempTargetNozzle":210,"TempTargetBox":0,"PrintInfo":{"Status":13,"CurrentLayer":34,"TotalLayer":438,"CurrentTicks":364.98,"TotalTicks":4504,"Filename":"arm.gcode","TaskId":"t","PrintSpeedPct":100,"Progress":9}},"MainboardID":"abc"},"Topic":"sdcp/status/abc"}"#;

    #[test]
    fn reads_status_attributes_and_discovery() {
        let Frame::Status(s) = parse_frame_text(STATUS) else { panic!("not a status") };
        assert_eq!((s.code, s.layer, s.layers, s.file.as_str()), (13, 34, 438, "arm.gcode"));
        assert_eq!(s.nozzle, (210.4, 210.0));
        assert!((s.progress - 9.0).abs() < 1e-6 && s.active());
        assert!((s.left().unwrap() - (4504.0 - 364.98)).abs() < 1e-6);
        let t = status_text(&s, "Centauri Carbon");
        assert!(t.starts_with("The Centauri Carbon is printing: arm.gcode, 9 % done, layer 34 of 438, 1h 08m left"), "{t}");
        // older firmware: [target, actual] pairs and a length prefix
        let old = r#"123{"Data":{"Status":{"TempOfNozzle":[200,150.4],"PrintInfo":{"Status":0}}},"Topic":"sdcp/status/abc"}"#;
        let Frame::Status(s) = parse_frame_text(old) else { panic!() };
        assert_eq!(s.nozzle, (150.4, 200.0));
        assert!(!s.active() && s.left().is_none());
        assert_eq!(status_text(&s, ""), "The printer is idle. Nozzle 150 / 200 °C, bed 0 °C, chamber 0 °C.");
        let a = r#"{"Data":{"Attributes":{"Name":"Centauri Carbon","MachineName":"Centauri Carbon","FirmwareVersion":"V1.1.46","MainboardID":"abc"},"MainboardID":"abc"},"Topic":"sdcp/attributes/abc"}"#;
        assert_eq!(parse_frame_text(a), Frame::Attributes { name: "Centauri Carbon".into(), firmware: "V1.1.46".into(), mainboard_id: "abc".into() });
        assert_eq!(parse_frame_text("pong"), Frame::Other);
        let d = parse_discovery(r#"{"Id":"1","Data":{"Name":"Shop CC","MachineName":"Centauri Carbon","MainboardID":"48551d","FirmwareVersion":"V1.1.46"}}"#, "192.168.1.9").unwrap();
        assert_eq!((d.ip.as_str(), d.name.as_str(), d.mainboard_id.as_str()), ("192.168.1.9", "Shop CC", "48551d"));
        assert!(parse_discovery("{}", "1.2.3.4").is_none());
    }

    #[test]
    fn requests_are_only_reads() {
        let r: Value = serde_json::from_str(&request(CMD_STATUS, "abc", 7)).unwrap();
        assert_eq!(r["Topic"], "sdcp/request/abc");
        assert_eq!(r["Data"]["Cmd"], 0);
        assert_eq!(r["Data"]["RequestID"].as_str().unwrap().len(), 32);
        assert_eq!(r["Data"]["From"], 1);
    }

    #[test]
    fn frames_round_trip() {
        for n in [0usize, 5, 125, 126, 300, 70_000] {
            let p: Vec<u8> = (0..n).map(|i| (i % 251) as u8).collect();
            let f = encode_frame(1, &p, [1, 2, 3, 4]);
            let (fin, op, back, used) = decode_frame(&f).unwrap().unwrap();
            assert!(fin && op == 1 && used == f.len());
            assert_eq!(back, p);
            assert!(decode_frame(&f[..f.len() - 1]).unwrap().is_none(), "incomplete");
        }
    }

    #[test]
    fn notices_a_finished_or_failed_print() {
        let printing = Status { code: 13, file: "a.gcode".into(), layer: 99, layers: 100, elapsed: 3500.0, total: 3600.0, ..Default::default() };
        let done = Status { code: 9, file: "a.gcode".into(), total: 3600.0, ..Default::default() };
        assert_eq!(transition(Some(&printing), &done).unwrap().0, "Print finished");
        assert_eq!(transition(Some(&printing), &Status { code: 14, ..Default::default() }).unwrap().1, "a.gcode stopped with an error at layer 99 of 100.");
        assert!(transition(None, &done).is_none(), "first status after connecting");
        assert!(transition(Some(&done), &Status::default()).is_none(), "finished to idle");
        assert!(transition(Some(&printing), &printing).is_none());
    }

    /// A pretend printer: upgrades, sends attributes, answers each status request.
    fn fake_printer() -> (String, std::thread::JoinHandle<Vec<String>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut head = vec![];
            let mut b = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                s.read_exact(&mut b).unwrap();
                head.push(b[0]);
            }
            assert!(String::from_utf8_lossy(&head).contains("Sec-WebSocket-Key:"));
            s.write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n").unwrap();
            let server_frame = |t: &str| {
                let mut f = vec![0x81u8];
                let n = t.len();
                if n < 126 {
                    f.push(n as u8);
                } else {
                    f.push(126);
                    f.extend((n as u16).to_be_bytes());
                }
                f.extend(t.as_bytes());
                f
            };
            s.write_all(&server_frame(r#"{"Data":{"Attributes":{"Name":"Centauri Carbon","FirmwareVersion":"V1.1.46","MainboardID":"abc"}},"Topic":"sdcp/attributes/abc"}"#)).unwrap();
            let mut got = vec![];
            let mut buf = vec![];
            let mut chunk = [0u8; 4096];
            while got.len() < 2 {
                let n = s.read(&mut chunk).unwrap();
                buf.extend_from_slice(&chunk[..n]);
                while let Some((_, _, p, used)) = decode_frame(&buf).unwrap() {
                    buf.drain(..used);
                    let t = String::from_utf8(p).unwrap();
                    if t.contains("\"Cmd\":0") {
                        s.write_all(&server_frame(STATUS)).unwrap();
                    }
                    got.push(t);
                }
            }
            got
        });
        (format!("127.0.0.1:{port}"), h)
    }

    #[test]
    fn talks_to_a_pretend_printer() {
        let (addr, h) = fake_printer();
        let (host, port) = addr.split_once(':').unwrap();
        let mut ws = Ws::connect(host, port.parse().unwrap(), "/websocket", Duration::from_secs(3)).unwrap();
        let first = ws.recv().unwrap().unwrap();
        assert!(matches!(parse_frame_text(&first), Frame::Attributes { .. }));
        ws.send_text(&request(CMD_ATTRIBUTES, "abc", 1)).unwrap();
        ws.send_text(&request(CMD_STATUS, "abc", 2)).unwrap();
        let mut status = None;
        for _ in 0..10 {
            if let Some(t) = ws.recv().unwrap() {
                if let Frame::Status(s) = parse_frame_text(&t) {
                    status = Some(s);
                    break;
                }
            }
        }
        assert_eq!(status.unwrap().layer, 34);
        let sent = h.join().unwrap();
        assert!(sent.iter().all(|t| t.contains("\"Cmd\":0") || t.contains("\"Cmd\":1")), "{sent:?}");
    }
}
