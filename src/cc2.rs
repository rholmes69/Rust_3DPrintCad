//! A read-only link to an Elegoo Centauri Carbon 2 on the local network: discovery on UDP port
//! 52700 and the printer's own MQTT 3.1.1 server on TCP 1883 (user `elegoo`, password = the
//! access code shown on the printer). The printer must be in LAN Only mode.
//!
//! Not published by Elegoo; this follows the community notes (elegoo-homeassistant's
//! `docs/CC2_PROTOCOL.md`, koen01/carbon_copy and printer-protocol-orchard). TinkerRust only
//! registers, sends the `{"type":"PING"}` heartbeat and asks for two reads: method 1001
//! (attributes) and 1002 (status). Print commands ([`Control`]: start, pause, resume, stop and
//! turning the camera on) are sent only when the user clicks for them in the Printer window, never
//! from the Copilot or MCP. Files go up over HTTP (`PUT :80/upload`), and the camera is an MJPEG
//! stream on port 8080. Nothing is ever heated, moved or deleted.

use crate::sdcp::{Found, Kind, Rng, Status};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs, UdpSocket};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const DISCOVERY_PORT: u16 = 52700;
pub const MQTT_PORT: u16 = 1883;
/// Attributes (name, firmware).
pub const METHOD_ATTRIBUTES: u32 = 1001;
/// The full status.
pub const METHOD_STATUS: u32 = 1002;
/// How often the full status is asked for (the printer also pushes the changes).
const POLL: Duration = Duration::from_secs(10);
/// The printer drops a client that sends no `PING` for 65 s.
const HEARTBEAT: Duration = Duration::from_secs(10);
const KEEPALIVE_S: u16 = 60;

// ------------------------------------------------------------ discovery

/// A printer from a `{"id":0,"method":7000}` answer.
pub fn parse_discovery(text: &str, ip: &str) -> Option<Found> {
    let v: Value = serde_json::from_str(text.trim()).ok()?;
    let r = v.get("result").unwrap_or(&v);
    let s = |k: &str| r.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let sn = s("sn");
    if sn.is_empty() {
        return None;
    }
    let model = s("machine_model");
    let name = [s("host_name"), model.clone()].into_iter().find(|x| !x.is_empty()).unwrap_or_else(|| "Centauri Carbon 2".into());
    let lan_only = r.get("lan_status").and_then(Value::as_i64).map(|x| x == 1);
    Some(Found { ip: ip.to_string(), name, mainboard_id: sn, firmware: model, kind: Kind::Carbon2, lan_only })
}

/// Asks `target` (or the whole network when `None`) for Carbon 2 printers and collects the
/// answers for `wait`. The request is a read: it only returns the name, model and serial.
pub fn discover(target: Option<&str>, wait: Duration) -> Result<Vec<Found>, String> {
    let sock = UdpSocket::bind("0.0.0.0:0").map_err(|e| format!("could not open a UDP socket: {e}"))?;
    sock.set_broadcast(true).map_err(|e| e.to_string())?;
    sock.set_read_timeout(Some(Duration::from_millis(200))).map_err(|e| e.to_string())?;
    let msg = json!({"id": 0, "method": 7000}).to_string();
    let to = target.map(str::trim).unwrap_or("255.255.255.255");
    let start = Instant::now();
    let mut sent = 0u32;
    let mut out: Vec<Found> = vec![];
    let mut buf = [0u8; 4096];
    while start.elapsed() < wait {
        if sent < 3 && start.elapsed() >= Duration::from_millis(700) * sent {
            let addr = (to, DISCOVERY_PORT).to_socket_addrs().map_err(|e| format!("unknown printer address {to}: {e}"))?.next().ok_or_else(|| format!("unknown printer address {to}"))?;
            sock.send_to(msg.as_bytes(), addr).map_err(|e| format!("could not send the discovery request: {e}"))?;
            sent += 1;
        }
        if let Ok((n, from)) = sock.recv_from(&mut buf) {
            if let Some(f) = parse_discovery(&String::from_utf8_lossy(&buf[..n]), &from.ip().to_string()) {
                if !out.iter().any(|x| x.mainboard_id == f.mainboard_id) {
                    out.push(f);
                }
                if target.is_some() {
                    break;
                }
            }
        }
    }
    Ok(out)
}

// ------------------------------------------------------------ status

/// Merges a partial update into the cached state: objects key by key, anything else replaced.
pub fn merge(into: &mut Value, delta: &Value) {
    match (into, delta) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, v) in b {
                match a.get_mut(k) {
                    Some(old) if old.is_object() && v.is_object() => merge(old, v),
                    _ => {
                        a.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (into, delta) => *into = delta.clone(),
    }
}

fn num(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// Maps the Carbon 2's machine status, printing sub-status and print state onto the SDCP
/// state codes the rest of TinkerRust uses (see [`crate::sdcp::state_name`]); 100 = busy.
pub fn state_code(machine: i64, sub: i64, print_state: &str) -> i64 {
    let after = |otherwise: i64| match print_state {
        "complete" => 9,
        "cancelled" => 8,
        "error" => 14,
        _ => otherwise,
    };
    match machine {
        2 => match sub {
            2501 => 5,
            2502 => 6,
            2503 => 7,
            2504 => 8,
            2077 => 9,
            2401 => 12,
            1045 | 1405 => 16,
            2801 => 1,
            2901 => 15,
            _ if print_state == "paused" => 6,
            _ => after(13),
        },
        1 => after(0),
        5 => 15,
        10 => 1,
        14 => 14,
        _ => 100,
    }
}

/// The status in the cached full state (the `result` of method 1002 plus the pushed changes).
pub fn to_status(state: &Value) -> Option<Status> {
    let ms = state.get("machine_status");
    let ps = state.get("print_status");
    if ms.is_none() && ps.is_none() && state.get("extruder").is_none() {
        return None;
    }
    fn g<'a>(o: Option<&'a Value>, k: &str) -> Option<&'a Value> {
        o.and_then(|o| o.get(k))
    }
    let machine = num(g(ms, "status")).unwrap_or(1.0) as i64;
    let sub = num(g(ms, "sub_status")).unwrap_or(0.0) as i64;
    let print_state = g(ps, "state").and_then(Value::as_str).unwrap_or("").to_lowercase();
    let code = state_code(machine, sub, &print_state);
    let t = |k: &str| {
        let o = state.get(k);
        (num(g(o, "temperature")).unwrap_or(0.0) as f32, num(g(o, "target")).unwrap_or(0.0) as f32)
    };
    let chamber = if state.get("ztemperature_sensor").is_some() { t("ztemperature_sensor") } else { t("chamber_sensor") };
    let mut s = Status { code, nozzle: t("extruder"), bed: t("heater_bed"), chamber: (chamber.0, 0.0), ..Default::default() };
    // the print fields only mean something while printing (they linger afterwards)
    if machine == 2 {
        s.file = g(ps, "filename").and_then(Value::as_str).unwrap_or("").to_string();
        s.layer = num(g(ps, "current_layer")).unwrap_or(0.0).max(0.0) as u32;
        s.layers = num(g(ps, "total_layer")).unwrap_or(0.0).max(0.0) as u32;
        s.progress = num(g(ps, "progress")).or_else(|| num(g(ms, "progress"))).unwrap_or(0.0).clamp(0.0, 100.0) as f32;
        s.elapsed = num(g(ps, "print_duration")).unwrap_or(0.0).max(0.0);
        s.total = match num(g(ps, "remaining_time_sec")) {
            Some(left) if left > 0.0 => s.elapsed + left,
            _ => num(g(ps, "total_duration")).unwrap_or(0.0),
        };
    }
    Some(s)
}

/// (name, firmware) from a method 1001 answer, whatever the firmware calls them.
pub fn parse_attributes(r: &Value) -> (String, String) {
    let find = |keys: &[&str]| -> String {
        let mut objs = vec![r];
        if let Some(o) = r.as_object() {
            objs.extend(o.values().filter(|v| v.is_object()));
        }
        for o in objs {
            for k in keys {
                if let Some(s) = o.get(*k).and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    return s.to_string();
                }
            }
        }
        String::new()
    };
    (
        find(&["host_name", "hostname", "printer_name", "machine_name", "name", "machine_model"]),
        find(&["firmware_version", "software_version", "fw_version", "version"]),
    )
}

// ------------------------------------------------------------ MQTT 3.1.1 (client, QoS 0)

fn put_len(out: &mut Vec<u8>, mut n: usize) {
    loop {
        let mut b = (n % 128) as u8;
        n /= 128;
        if n > 0 {
            b |= 0x80;
        }
        out.push(b);
        if n == 0 {
            break;
        }
    }
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    out.extend((s.len() as u16).to_be_bytes());
    out.extend(s.as_bytes());
}

fn packet(first: u8, body: Vec<u8>) -> Vec<u8> {
    let mut p = vec![first];
    put_len(&mut p, body.len());
    p.extend(body);
    p
}

pub fn connect_packet(client_id: &str, user: &str, password: &str, keepalive: u16) -> Vec<u8> {
    let mut b = vec![];
    put_str(&mut b, "MQTT");
    b.push(4); // 3.1.1
    b.push(0x80 | 0x40 | 0x02); // user name, password, clean session
    b.extend(keepalive.to_be_bytes());
    put_str(&mut b, client_id);
    put_str(&mut b, user);
    put_str(&mut b, password);
    packet(0x10, b)
}

pub fn subscribe_packet(id: u16, topics: &[String]) -> Vec<u8> {
    let mut b = id.to_be_bytes().to_vec();
    for t in topics {
        put_str(&mut b, t);
        b.push(0);
    }
    packet(0x82, b)
}

pub fn publish_packet(topic: &str, payload: &[u8]) -> Vec<u8> {
    let mut b = vec![];
    put_str(&mut b, topic);
    b.extend(payload);
    packet(0x30, b)
}

/// One packet at the start of `buf`: (first byte, body, bytes used); None if incomplete.
pub fn decode_packet(buf: &[u8]) -> Result<Option<(u8, Vec<u8>, usize)>, String> {
    let (mut len, mut mult, mut at) = (0usize, 1usize, 1usize);
    loop {
        let Some(&b) = buf.get(at) else { return Ok(None) };
        len += (b & 0x7f) as usize * mult;
        at += 1;
        if b & 0x80 == 0 {
            break;
        }
        mult *= 128;
        if at > 4 {
            return Err("the printer sent a broken MQTT packet".into());
        }
    }
    if len > 32 << 20 {
        return Err(format!("the printer sent a {len}-byte message"));
    }
    if buf.len() < at + len {
        return Ok(None);
    }
    Ok(Some((buf[0], buf[at..at + len].to_vec(), at + len)))
}

/// (topic, payload, packet id when QoS > 0) of a PUBLISH body.
pub fn parse_publish(first: u8, body: &[u8]) -> Option<(String, Vec<u8>, Option<u16>)> {
    let n = u16::from_be_bytes([*body.first()?, *body.get(1)?]) as usize;
    let topic = String::from_utf8_lossy(body.get(2..2 + n)?).to_string();
    let mut at = 2 + n;
    let id = if (first >> 1) & 3 > 0 {
        let id = u16::from_be_bytes([*body.get(at)?, *body.get(at + 1)?]);
        at += 2;
        Some(id)
    } else {
        None
    };
    Some((topic, body.get(at..)?.to_vec(), id))
}

pub struct Mqtt {
    s: TcpStream,
    buf: Vec<u8>,
    last_sent: Instant,
}

impl Mqtt {
    /// Connects and logs in; `timeout` covers the connect and each read.
    pub fn connect(host: &str, port: u16, client_id: &str, access_code: &str, timeout: Duration) -> Result<Mqtt, String> {
        let addr = (host.trim(), port).to_socket_addrs().map_err(|e| format!("unknown printer address {host}: {e}"))?.next().ok_or_else(|| format!("unknown printer address {host}"))?;
        let s = TcpStream::connect_timeout(&addr, timeout).map_err(|e| format!("could not reach {host}:{port}: {e}"))?;
        s.set_read_timeout(Some(timeout)).map_err(|e| e.to_string())?;
        s.set_write_timeout(Some(timeout)).map_err(|e| e.to_string())?;
        let _ = s.set_nodelay(true);
        let mut m = Mqtt { s, buf: vec![], last_sent: Instant::now() };
        m.write(&connect_packet(client_id, "elegoo", access_code, KEEPALIVE_S))?;
        let start = Instant::now();
        loop {
            match m.next_packet()? {
                Some((first, body)) if first >> 4 == 2 => {
                    return match body.get(1).copied().unwrap_or(255) {
                        0 => Ok(m),
                        4 | 5 => Err("the printer did not accept the access code. Check it on the printer (Settings > Network > LAN Only Mode) and that LAN Only mode is on".into()),
                        3 => Err("the printer's MQTT service is not available right now".into()),
                        c => Err(format!("the printer refused the connection (code {c})")),
                    };
                }
                Some(_) => {}
                None if start.elapsed() > timeout => return Err(format!("{host} did not answer the login")),
                None => {}
            }
        }
    }

    fn write(&mut self, p: &[u8]) -> Result<(), String> {
        self.last_sent = Instant::now();
        self.s.write_all(p).map_err(|e| format!("lost the connection to the printer: {e}"))
    }

    pub fn subscribe(&mut self, id: u16, topics: &[String]) -> Result<(), String> {
        self.write(&subscribe_packet(id, topics))
    }

    pub fn publish(&mut self, topic: &str, payload: &str) -> Result<(), String> {
        self.write(&publish_packet(topic, payload.as_bytes()))
    }

    /// An MQTT PINGREQ when nothing else was sent for half the keep-alive.
    pub fn keep_alive(&mut self) -> Result<(), String> {
        if self.last_sent.elapsed() >= Duration::from_secs(KEEPALIVE_S as u64 / 2) {
            self.write(&[0xC0, 0])?;
        }
        Ok(())
    }

    /// The next packet; `Ok(None)` when nothing came before the read timeout.
    fn next_packet(&mut self) -> Result<Option<(u8, Vec<u8>)>, String> {
        let mut chunk = [0u8; 8192];
        loop {
            if let Some((first, body, used)) = decode_packet(&self.buf)? {
                self.buf.drain(..used);
                return Ok(Some((first, body)));
            }
            match self.s.read(&mut chunk) {
                Ok(0) => return Err("the printer closed the connection".into()),
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => return Ok(None),
                Err(e) => return Err(format!("lost the connection to the printer: {e}")),
            }
        }
    }

    /// The next message (topic, payload); `Ok(None)` on a read timeout or a non-message packet.
    pub fn recv(&mut self) -> Result<Option<(String, Vec<u8>)>, String> {
        let Some((first, body)) = self.next_packet()? else { return Ok(None) };
        if first >> 4 != 3 {
            return Ok(None);
        }
        let Some((topic, payload, id)) = parse_publish(first, &body) else { return Ok(None) };
        if let Some(id) = id {
            let [a, b] = id.to_be_bytes();
            self.write(&[0x40, 2, a, b])?;
        }
        Ok(Some((topic, payload)))
    }

    pub fn set_read_timeout(&self, t: Duration) {
        let _ = self.s.set_read_timeout(Some(t));
    }
}

impl Drop for Mqtt {
    fn drop(&mut self) {
        let _ = self.s.write_all(&[0xE0, 0]);
    }
}

// ------------------------------------------------------------ a session

/// What one message from the printer changed.
#[derive(Debug, PartialEq)]
pub enum Update {
    Status(Status),
    Attributes { name: String, firmware: String },
    /// The printer's answer to a [`Control`]: what it was and its error code (0 = done).
    Reply { what: &'static str, code: i64 },
    Nothing,
}

/// A command that changes what the printer does. Sent only on the user's click.
#[derive(Clone, Debug, PartialEq)]
pub enum Control {
    /// Print a file already on the printer's own storage.
    Start { file: String, level_bed: bool, timelapse: bool },
    Pause,
    Resume,
    Stop,
    /// Turn the chamber camera's stream on (`int` = send 1 instead of true, for firmware that wants it).
    Camera { int: bool },
}

impl Control {
    pub fn method(&self) -> u32 {
        match self {
            Control::Start { .. } => 1020,
            Control::Pause => 1021,
            Control::Stop => 1022,
            Control::Resume => 1023,
            Control::Camera { .. } => 1042,
        }
    }

    pub fn what(&self) -> &'static str {
        match self {
            Control::Start { .. } => "start",
            Control::Pause => "pause",
            Control::Stop => "stop",
            Control::Resume => "resume",
            Control::Camera { .. } => "camera",
        }
    }

    pub fn params(&self) -> Value {
        match self {
            Control::Start { file, level_bed, timelapse } => json!({
                "storage_media": "local",
                "filename": file,
                "config": {"delay_video": timelapse, "printer_check": level_bed, "print_layout": "A", "bedlevel_force": false, "slot_map": []}
            }),
            Control::Camera { int: false } => json!({"enable": true}),
            Control::Camera { int: true } => json!({"enable": 1}),
            _ => json!({}),
        }
    }
}

/// A [`Control`] in the request envelope.
pub fn control_request(c: &Control, id: u64) -> String {
    json!({"id": id, "method": c.method(), "params": c.params()}).to_string()
}

/// What the printer's answer to a command means, for the window.
pub fn reply_text(what: &str, code: i64) -> String {
    let done = match what {
        "start" => "The print started",
        "pause" => "The print is pausing",
        "resume" => "The print is resuming",
        "stop" => "The print is stopping",
        _ => "The camera is on",
    };
    match code {
        0 => format!("{done}."),
        1009 => format!("The printer is busy, so it did not {what}."),
        1021 if what == "start" => "The printer could not find the uploaded file.".into(),
        1003 => format!("The printer did not accept the {what} command (error 1003)."),
        c => format!("The printer answered the {what} command with error {c}."),
    }
}

/// A request in the Carbon 2 envelope. Only the two reads are ever sent.
pub fn request(method: u32, id: u64) -> String {
    debug_assert!(method == METHOD_ATTRIBUTES || method == METHOD_STATUS, "TinkerRust only reads from the printer");
    json!({"id": id, "method": method, "params": {}}).to_string()
}

/// A logged-in, registered connection to one printer.
pub struct Session {
    m: Mqtt,
    sn: String,
    client_id: String,
    state: Value,
    next_id: u64,
    /// Commands sent and not answered yet, by request id.
    pending: HashMap<u64, Control>,
    last_ping: Instant,
    last_poll: Option<Instant>,
    pub last_heard: Instant,
}

impl Session {
    /// Logs in, subscribes and registers as a client (the printer allows only a few at once).
    pub fn open(host: &str, sn: &str, access_code: &str) -> Result<Session, String> {
        let mut rng = Rng::new();
        let client_id = format!("0cli{:06x}", rng.next() & 0xff_ffff);
        let request_id = format!("req{:012x}", rng.next() & 0xffff_ffff_ffff);
        let mut m = Mqtt::connect(host, MQTT_PORT, &client_id, access_code, Duration::from_secs(4))?;
        let register = format!("elegoo/{sn}/{request_id}/register_response");
        let topics = vec![register.clone(), format!("elegoo/{sn}/api_status"), format!("elegoo/{sn}/{client_id}/api_response")];
        m.subscribe(1, &topics)?;
        m.publish(&format!("elegoo/{sn}/api_register"), &json!({"client_id": client_id, "request_id": request_id}).to_string())?;
        m.set_read_timeout(Duration::from_millis(300));
        let mut s = Session { m, sn: sn.to_string(), client_id, state: Value::Object(Map::new()), next_id: 0, pending: HashMap::new(), last_ping: Instant::now(), last_poll: None, last_heard: Instant::now() };
        // wait briefly for the answer; some firmware never sends one, so go on after 3 s
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(3) {
            let Some((topic, payload)) = s.m.recv()? else { continue };
            if topic != register {
                s.handle(&topic, &payload);
                continue;
            }
            let v: Value = serde_json::from_slice(&payload).unwrap_or(Value::Null);
            match v.get("error").and_then(Value::as_str).unwrap_or("ok") {
                "ok" => break,
                e if e.contains("too many") => return Err("the printer already has as many connections as it allows (about 4, the camera included); close another app that watches it".into()),
                e => return Err(format!("the printer refused to register TinkerRust ({e})")),
            }
        }
        s.ask(METHOD_ATTRIBUTES)?;
        Ok(s)
    }

    fn ask(&mut self, method: u32) -> Result<(), String> {
        self.next_id += 1;
        let topic = format!("elegoo/{}/{}/api_request", self.sn, self.client_id);
        self.m.publish(&topic, &request(method, self.next_id))
    }

    /// Sends a command the user asked for. Its answer comes back as [`Update::Reply`].
    pub fn control(&mut self, c: Control) -> Result<(), String> {
        self.next_id += 1;
        let topic = format!("elegoo/{}/{}/api_request", self.sn, self.client_id);
        self.m.publish(&topic, &control_request(&c, self.next_id))?;
        self.pending.insert(self.next_id, c);
        Ok(())
    }

    /// Sends the heartbeat and the status poll when they are due.
    pub fn tick(&mut self) -> Result<(), String> {
        if self.last_ping.elapsed() >= HEARTBEAT {
            let topic = format!("elegoo/{}/{}/api_request", self.sn, self.client_id);
            self.m.publish(&topic, r#"{"type":"PING"}"#)?;
            self.last_ping = Instant::now();
        }
        if self.last_poll.is_none_or(|t| t.elapsed() >= POLL) {
            self.ask(METHOD_STATUS)?;
            self.last_poll = Some(Instant::now());
        }
        self.m.keep_alive()
    }

    /// Waits up to the read timeout for one message and applies it.
    pub fn poll(&mut self) -> Result<Update, String> {
        match self.m.recv()? {
            Some((topic, payload)) => {
                self.last_heard = Instant::now();
                Ok(self.handle(&topic, &payload))
            }
            None => Ok(Update::Nothing),
        }
    }

    fn handle(&mut self, topic: &str, payload: &[u8]) -> Update {
        let Ok(v) = serde_json::from_slice::<Value>(payload) else { return Update::Nothing };
        let method = v.get("method").and_then(Value::as_u64).unwrap_or(0);
        let body = v.get("result").or_else(|| v.get("params")).unwrap_or(&v);
        if topic.ends_with("/api_response") {
            if let Some(c) = v.get("id").and_then(Value::as_u64).and_then(|id| self.pending.remove(&id)) {
                let code = body.get("error_code").and_then(Value::as_i64).unwrap_or(0);
                // some firmware wants 1 rather than true to turn the camera on
                if code != 0 && c == (Control::Camera { int: false }) && self.control(Control::Camera { int: true }).is_ok() {
                    return Update::Nothing;
                }
                return Update::Reply { what: c.what(), code };
            }
        }
        if topic.ends_with("/api_response") && method == METHOD_ATTRIBUTES as u64 {
            let (name, firmware) = parse_attributes(body);
            return Update::Attributes { name, firmware };
        }
        if topic.ends_with("/api_status") || (topic.ends_with("/api_response") && method == METHOD_STATUS as u64) {
            if body.is_object() {
                merge(&mut self.state, body);
                if let Some(s) = to_status(&self.state) {
                    return Update::Status(s);
                }
            }
        }
        Update::Nothing
    }
}

/// Connects, asks for the status once and returns it with the printer's name.
pub fn query_once(host: &str, sn: &str, access_code: &str, timeout: Duration) -> Result<(Status, String), String> {
    let mut s = Session::open(host, sn, access_code)?;
    let start = Instant::now();
    let mut name = String::new();
    while start.elapsed() < timeout {
        s.tick()?;
        match s.poll()? {
            Update::Status(st) => return Ok((st, name)),
            Update::Attributes { name: n, .. } => name = n,
            Update::Reply { .. } | Update::Nothing => {}
        }
    }
    Err(format!("no status from the printer at {host}"))
}

// ------------------------------------------------------------ upload (HTTP PUT, 1 MB pieces)

/// MD5 of `data` as lowercase hex (the upload's `X-File-MD5`).
pub fn md5_hex(data: &[u8]) -> String {
    const S: [u32; 64] = [7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21];
    let k: Vec<u32> = (0..64).map(|i| ((i as f64 + 1.0).sin().abs() * 4294967296.0) as u32).collect();
    let mut h: [u32; 4] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476];
    let mut msg = data.to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend(bits.to_le_bytes());
    for block in msg.chunks(64) {
        let m: Vec<u32> = block.chunks(4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]])).collect();
        let [mut a, mut b, mut c, mut d] = h;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(k[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        h = [h[0].wrapping_add(a), h[1].wrapping_add(b), h[2].wrapping_add(c), h[3].wrapping_add(d)];
    }
    h.iter().flat_map(|x| x.to_le_bytes()).map(|b| format!("{b:02x}")).collect()
}

pub const UPLOAD_PORT: u16 = 80;
const CHUNK: usize = 1024 * 1024;

/// A file name the printer will take: the stem's letters, digits, `-` and `_` (others become `_`).
pub fn printer_file_name(stem: &str) -> String {
    let s: String = stem.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    format!("{}.gcode", s.trim_matches('_').chars().take(80).collect::<String>())
}

/// Sends a G-code file to the printer's own storage in 1 MB pieces over one connection, with the
/// whole file's MD5 on every piece. `progress` gets (bytes sent, total). A piece the printer
/// refuses is not sent again (that can corrupt the file); the upload stops with the reason.
pub fn upload(host: &str, port: u16, access_code: &str, file: &Path, name: &str, progress: &dyn Fn(u64, u64), cancel: &AtomicBool) -> Result<(), String> {
    let data = std::fs::read(file).map_err(|e| format!("could not read {}: {e}", file.display()))?;
    if data.is_empty() {
        return Err("the G-code file is empty".into());
    }
    let md5 = md5_hex(&data);
    let total = data.len();
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_connect(Some(Duration::from_secs(10))).timeout_per_read(Some(Duration::from_secs(60))).http_status_as_error(false).build().into();
    let url = format!("http://{}:{port}/upload", host.trim());
    let token = if access_code.trim().is_empty() { "123456" } else { access_code.trim() };
    let mut at = 0usize;
    progress(0, total as u64);
    while at < total {
        if cancel.load(Ordering::Relaxed) {
            return Err("the upload was cancelled".into());
        }
        let end = (at + CHUNK).min(total);
        let mut resp = agent
            .put(&url)
            .header("Content-Type", "application/octet-stream")
            .header("Accept", "application/json")
            .header("Content-Range", format!("bytes {at}-{}/{total}", end - 1))
            .header("X-File-Name", name)
            .header("X-File-MD5", &md5)
            .header("X-Token", token)
            .send(&data[at..end])
            .map_err(|e| format!("lost the connection to the printer during the upload: {e}"))?;
        let status = resp.status().as_u16();
        let body = resp.body_mut().read_to_string().unwrap_or_default();
        let code = serde_json::from_str::<Value>(&body).ok().and_then(|v| v.get("error_code").and_then(Value::as_i64));
        match (status, code) {
            (200..=299, Some(0)) => {}
            (429, _) => return Err("the printer said it is busy (HTTP 429); wait a moment and try again".into()),
            (401, _) | (_, Some(1000)) => return Err("the printer did not accept the access code for the upload".into()),
            (_, Some(9004)) => return Err("the file arrived damaged (MD5 check failed); try again".into()),
            (_, Some(9000)) => return Err("the printer lost its place in the file (offset mismatch); try again".into()),
            (_, Some(c)) => return Err(format!("the printer refused the upload (error {c})")),
            (s, None) => return Err(format!("unexpected answer from the printer (HTTP {s})")),
        }
        at = end;
        progress(at as u64, total as u64);
    }
    Ok(())
}

// ------------------------------------------------------------ camera (MJPEG on port 8080)

pub const CAMERA_PORT: u16 = 8080;

/// The next whole JPEG in `buf` (from its start marker to its end marker), and where it ends.
pub fn next_jpeg(buf: &[u8]) -> Option<(usize, usize)> {
    let start = buf.windows(2).position(|w| w == [0xFF, 0xD8])?;
    let end = buf[start + 2..].windows(2).position(|w| w == [0xFF, 0xD9])? + start + 4;
    Some((start, end))
}

/// Reads the camera's MJPEG stream and hands each JPEG to `frame` until it returns false or
/// `stop` is set.
pub fn camera_stream(host: &str, port: u16, stop: &AtomicBool, frame: &mut dyn FnMut(Vec<u8>) -> bool) -> Result<(), String> {
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_connect(Some(Duration::from_secs(5))).timeout_per_read(Some(Duration::from_secs(10))).http_status_as_error(false).build().into();
    let resp = agent.get(&format!("http://{}:{port}/?action=stream", host.trim())).call().map_err(|e| format!("could not reach the camera: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("the camera answered HTTP {}", resp.status().as_u16()));
    }
    let mut r = resp.into_body().into_reader();
    let mut buf: Vec<u8> = Vec::with_capacity(256 * 1024);
    let mut chunk = vec![0u8; 64 * 1024];
    while !stop.load(Ordering::Relaxed) {
        let n = r.read(&mut chunk).map_err(|e| format!("the camera stream stopped: {e}"))?;
        if n == 0 {
            return Err("the camera closed the stream".into());
        }
        buf.extend_from_slice(&chunk[..n]);
        while let Some((a, b)) = next_jpeg(&buf) {
            let jpeg = buf[a..b].to_vec();
            buf.drain(..b);
            if !frame(jpeg) {
                return Ok(());
            }
        }
        if buf.len() > 8 << 20 {
            buf.clear();
        }
    }
    Ok(())
}

/// What the vision model is asked about a camera picture.
pub const CHECK_PROMPT: &str = "This photo is from the camera inside a 3D printer while it prints. Look for a failing print: spaghetti (loose tangled strands of filament), the part come loose or knocked over, a large blob around the nozzle, or printing into the air. Answer only with JSON: {\"looks_ok\": true or false, \"problem\": \"what is wrong, or empty\"}. If the picture is too dark or unclear to judge, answer looks_ok true and say so in problem.";

/// (looks fine, the model's note) from its answer; unclear answers count as fine.
pub fn parse_check(text: &str) -> (bool, String) {
    let t = text.trim();
    if let (Some(a), Some(b)) = (t.find('{'), t.rfind('}')) {
        if let Ok(v) = serde_json::from_str::<Value>(&t[a..=b]) {
            let ok = match v.get("looks_ok") {
                Some(Value::Bool(b)) => *b,
                Some(Value::String(s)) => !s.eq_ignore_ascii_case("false"),
                _ => true,
            };
            let note = v.get("problem").and_then(Value::as_str).unwrap_or("").trim().to_string();
            return (ok, note);
        }
    }
    let l = t.to_lowercase();
    let bad = ["spaghetti", "detached", "knocked over", "came loose", "come loose", "failed", "failing"].iter().any(|w| l.contains(w)) && !l.contains("no sign");
    (!bad, t.chars().take(200).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    const FULL: &str = r#"{"id":2,"method":1002,"result":{"error_code":0,"machine_status":{"status":2,"sub_status":2075,"progress":45,"exception_status":[]},"print_status":{"state":"printing","filename":"arm plate 1.gcode","uuid":"u","current_layer":57,"total_layer":130,"progress":45,"print_duration":3120,"total_duration":3300,"remaining_time_sec":3720},"extruder":{"temperature":219.6,"target":220,"filament_detected":1},"heater_bed":{"temperature":59.8,"target":60},"ztemperature_sensor":{"temperature":31.4},"fans":{"fan":{"speed":255,"rpm":0}}}}"#;

    #[test]
    fn reads_discovery_and_status() {
        let f = parse_discovery(r#"{"id":0,"result":{"host_name":"Shop CC2","machine_model":"Centauri 2","sn":"F0TEST","token_status":1,"lan_status":0,"protocol_version":"1"}}"#, "192.168.1.20").unwrap();
        assert_eq!((f.name.as_str(), f.mainboard_id.as_str(), f.kind, f.lan_only), ("Shop CC2", "F0TEST", Kind::Carbon2, Some(false)));
        assert!(parse_discovery(r#"{"id":0,"result":{}}"#, "1.2.3.4").is_none());

        let v: Value = serde_json::from_str(FULL).unwrap();
        let mut state = json!({});
        merge(&mut state, &v["result"]);
        let s = to_status(&state).unwrap();
        assert_eq!((s.code, s.layer, s.layers, s.file.as_str()), (13, 57, 130, "arm plate 1.gcode"));
        assert_eq!((s.nozzle, s.bed, s.chamber), ((219.6, 220.0), (59.8, 60.0), (31.4, 0.0)));
        assert!(s.active() && (s.left().unwrap() - 3720.0).abs() < 1e-6);
        // a pushed change: only what changed, merged in
        merge(&mut state, &json!({"print_status": {"current_layer": 58}, "extruder": {"temperature": 220.1}}));
        let s = to_status(&state).unwrap();
        assert_eq!((s.layer, s.layers, s.nozzle), (58, 130, (220.1, 220.0)));
        // done: idle again, the print state says complete, and the stale file is dropped
        merge(&mut state, &json!({"machine_status": {"status": 1, "sub_status": 0}, "print_status": {"state": "complete"}}));
        let s = to_status(&state).unwrap();
        assert_eq!((s.code, s.file.as_str(), s.active()), (9, "", false));
        assert!(to_status(&json!({"fans": {}})).is_none());
    }

    #[test]
    fn maps_states() {
        assert_eq!(state_code(2, 2502, "paused"), 6);
        assert_eq!(state_code(2, 0, "paused"), 6);
        assert_eq!(state_code(2, 1405, "printing"), 16);
        assert_eq!(state_code(2, 2504, ""), 8);
        assert_eq!(state_code(1, 0, "standby"), 0);
        assert_eq!(state_code(1, 0, "error"), 14);
        assert_eq!(state_code(14, 0, ""), 14);
        assert_eq!(state_code(3, 0, ""), 100);
        assert_eq!(crate::sdcp::state_name(100), "Busy");
    }

    #[test]
    fn attributes_whatever_their_names() {
        assert_eq!(parse_attributes(&json!({"hostname": "Shop", "software_version": {"ota": "x"}, "firmware_version": "1.0.4"})), ("Shop".into(), "1.0.4".into()));
        assert_eq!(parse_attributes(&json!({"machine": {"machine_name": "CC2", "version": "2.1"}})), ("CC2".into(), "2.1".into()));
    }

    #[test]
    fn packets_round_trip() {
        let c = connect_packet("0cli123456", "elegoo", "secret", 60);
        let (first, body, used) = decode_packet(&c).unwrap().unwrap();
        assert_eq!((first, used), (0x10, c.len()));
        assert_eq!(&body[..7], b"\x00\x04MQTT\x04");
        assert_eq!(body[7], 0xC2);
        let big = "x".repeat(20_000);
        let p = publish_packet("elegoo/sn/api_status", big.as_bytes());
        let (first, body, used) = decode_packet(&p).unwrap().unwrap();
        assert_eq!(used, p.len());
        let (topic, payload, id) = parse_publish(first, &body).unwrap();
        assert_eq!((topic.as_str(), payload.len(), id), ("elegoo/sn/api_status", 20_000, None));
        assert!(decode_packet(&p[..p.len() - 1]).unwrap().is_none());
        let r: Value = serde_json::from_str(&request(METHOD_STATUS, 3)).unwrap();
        assert_eq!(r, json!({"id": 3, "method": 1002, "params": {}}));
    }

    /// A pretend Carbon 2: checks the login, answers registration and status requests, pushes
    /// one change, and returns every message TinkerRust published.
    fn fake_cc2(code: &'static str) -> (String, std::thread::JoinHandle<Vec<(String, String)>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut buf = vec![];
            let mut chunk = [0u8; 4096];
            let mut got = vec![];
            let mut cid = String::new();
            let mut status_answers = 0;
            loop {
                let n = match s.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                buf.extend_from_slice(&chunk[..n]);
                while let Some((first, body, used)) = decode_packet(&buf).unwrap() {
                    buf.drain(..used);
                    match first >> 4 {
                        1 => {
                            // client id, user, password after the 10-byte variable header
                            let mut at = 10;
                            let mut field = || {
                                let n = u16::from_be_bytes([body[at], body[at + 1]]) as usize;
                                let f = String::from_utf8_lossy(&body[at + 2..at + 2 + n]).to_string();
                                at += 2 + n;
                                f
                            };
                            cid = field();
                            let ok = field() == "elegoo" && field() == code;
                            s.write_all(&[0x20, 2, 0, if ok { 0 } else { 5 }]).unwrap();
                            if !ok {
                                return got;
                            }
                        }
                        8 => s.write_all(&[0x90, 5, body[0], body[1], 0, 0, 0]).unwrap(),
                        3 => {
                            let (topic, payload, _) = parse_publish(first, &body).unwrap();
                            let text = String::from_utf8(payload).unwrap();
                            if topic.ends_with("/api_register") {
                                let v: Value = serde_json::from_str(&text).unwrap();
                                let rid = v["request_id"].as_str().unwrap();
                                let r = json!({"client_id": cid, "error": "ok"}).to_string();
                                s.write_all(&publish_packet(&format!("elegoo/SN1/{rid}/register_response"), r.as_bytes())).unwrap();
                            } else if text.contains("\"method\":1002") {
                                s.write_all(&publish_packet(&format!("elegoo/SN1/{cid}/api_response"), FULL.as_bytes())).unwrap();
                                status_answers += 1;
                                let push = r#"{"id":9,"method":6000,"result":{"print_status":{"current_layer":60}}}"#;
                                s.write_all(&publish_packet("elegoo/SN1/api_status", push.as_bytes())).unwrap();
                            } else if text.contains("\"method\":1001") {
                                let a = r#"{"id":1,"method":1001,"result":{"error_code":0,"hostname":"Shop CC2","firmware_version":"1.0.4"}}"#;
                                s.write_all(&publish_packet(&format!("elegoo/SN1/{cid}/api_response"), a.as_bytes())).unwrap();
                            }
                            got.push((topic, text));
                            if status_answers >= 1 && got.len() >= 3 {
                                std::thread::sleep(Duration::from_millis(300));
                                return got;
                            }
                        }
                        _ => {}
                    }
                }
            }
            got
        });
        (format!("127.0.0.1:{port}"), h)
    }

    #[test]
    fn talks_to_a_pretend_carbon2() {
        let (addr, h) = fake_cc2("123456");
        let (host, port) = addr.split_once(':').unwrap();
        let port: u16 = port.parse().unwrap();
        // Session::open uses the standard port, so drive the same steps on this one
        let mut m = Mqtt::connect(host, port, "0cliabcdef", "123456", Duration::from_secs(3)).unwrap();
        let topics = vec!["elegoo/SN1/req1/register_response".to_string(), "elegoo/SN1/api_status".to_string(), "elegoo/SN1/0cliabcdef/api_response".to_string()];
        m.subscribe(1, &topics).unwrap();
        m.publish("elegoo/SN1/api_register", r#"{"client_id":"0cliabcdef","request_id":"req1"}"#).unwrap();
        m.set_read_timeout(Duration::from_millis(300));
        let mut s = Session { m, sn: "SN1".into(), client_id: "0cliabcdef".into(), state: json!({}), next_id: 0, pending: HashMap::new(), last_ping: Instant::now(), last_poll: None, last_heard: Instant::now() };
        s.ask(METHOD_ATTRIBUTES).unwrap();
        s.tick().unwrap();
        let (mut name, mut layer) = (String::new(), 0);
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(4) && layer != 60 {
            match s.poll() {
                Ok(Update::Attributes { name: n, .. }) => name = n,
                Ok(Update::Status(st)) => layer = st.layer,
                Ok(Update::Reply { .. }) | Ok(Update::Nothing) => {}
                Err(_) => break,
            }
        }
        assert_eq!((name.as_str(), layer), ("Shop CC2", 60), "the full status, then the pushed change");
        drop(s);
        let sent = h.join().unwrap();
        for (topic, text) in &sent {
            let ok = topic.ends_with("/api_register") || text == r#"{"type":"PING"}"# || text.contains("\"method\":1001") || text.contains("\"method\":1002");
            assert!(ok, "TinkerRust sent something that is not a read: {topic} {text}");
        }
    }

    #[test]
    fn a_wrong_access_code_is_explained() {
        let (addr, h) = fake_cc2("123456");
        let (host, port) = addr.split_once(':').unwrap();
        let e = Mqtt::connect(host, port.parse().unwrap(), "0cliabcdef", "999999", Duration::from_secs(3)).err().unwrap();
        assert!(e.contains("access code"), "{e}");
        assert!(h.join().unwrap().is_empty());
    }

    #[test]
    fn md5_matches_known_values() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"The quick brown fox jumps over the lazy dog"), "9e107d9d372bb6826bd81d3542a419d6");
        let long: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        assert_eq!(md5_hex(&long).len(), 32);
        assert_eq!(printer_file_name("arm v2 plate 1"), "arm_v2_plate_1.gcode");
    }

    #[test]
    fn commands_are_what_the_notes_say() {
        let v: Value = serde_json::from_str(&control_request(&Control::Start { file: "a.gcode".into(), level_bed: true, timelapse: false }, 5)).unwrap();
        assert_eq!(v["method"], 1020);
        assert_eq!(v["params"]["storage_media"], "local");
        assert_eq!(v["params"]["filename"], "a.gcode");
        assert_eq!(v["params"]["config"]["printer_check"], true);
        assert_eq!(v["params"]["config"]["delay_video"], false);
        assert_eq!(v["params"]["config"]["slot_map"], json!([]));
        for (c, m) in [(Control::Pause, 1021), (Control::Stop, 1022), (Control::Resume, 1023)] {
            let v: Value = serde_json::from_str(&control_request(&c, 1)).unwrap();
            assert_eq!((v["method"].as_u64().unwrap(), v["params"].clone()), (m, json!({})));
        }
        assert_eq!(Control::Camera { int: true }.params(), json!({"enable": 1}));
        assert_eq!(reply_text("start", 0), "The print started.");
        assert!(reply_text("pause", 1009).contains("busy"));
    }

    #[test]
    fn finds_jpegs_in_a_stream() {
        let mut s = b"--frame\r\nContent-Type: image/jpeg\r\n\r\n".to_vec();
        s.extend([0xFF, 0xD8, 1, 2, 3, 0xFF, 0xD9]);
        s.extend(b"\r\n--frame\r\n");
        let (a, b) = next_jpeg(&s).unwrap();
        assert_eq!(&s[a..b], &[0xFF, 0xD8, 1, 2, 3, 0xFF, 0xD9]);
        assert!(next_jpeg(&[0xFF, 0xD8, 1, 2]).is_none());
    }

    #[test]
    fn reads_the_vision_verdict() {
        assert_eq!(parse_check(r#"Sure. {"looks_ok": false, "problem": "spaghetti on the left"}"#), (false, "spaghetti on the left".into()));
        assert_eq!(parse_check(r#"{"looks_ok": true, "problem": ""}"#), (true, String::new()));
        assert!(!parse_check("The print has failed: the part is detached from the bed.").0);
        assert!(parse_check("Everything looks normal.").0);
    }

    /// A pretend printer's upload endpoint: answers each piece, returns (headers, bytes) per piece.
    fn fake_upload(answer: &'static str) -> (u16, std::thread::JoinHandle<Vec<(String, usize)>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            let mut got = vec![];
            let (mut s, _) = l.accept().unwrap();
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            loop {
                let mut head = vec![];
                let mut b = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    match s.read(&mut b) {
                        Ok(1) => head.push(b[0]),
                        _ => return got,
                    }
                }
                let head = String::from_utf8_lossy(&head).to_string();
                let len: usize = head.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap())).unwrap_or(0);
                let mut body = vec![0u8; len];
                s.read_exact(&mut body).unwrap();
                got.push((head.to_lowercase(), len));
                let r = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{answer}", answer.len());
                s.write_all(r.as_bytes()).unwrap();
            }
        });
        (port, h)
    }

    #[test]
    fn uploads_in_pieces_with_the_md5() {
        let dir = std::env::temp_dir().join(format!("ff_upload_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.gcode");
        let data: Vec<u8> = (0..(CHUNK * 2 + 10)).map(|i| (i % 97) as u8).collect();
        std::fs::write(&file, &data).unwrap();
        let (port, h) = fake_upload(r#"{"error_code":0}"#);
        let seen = std::sync::Mutex::new(vec![]);
        upload("127.0.0.1", port, "code1", &file, "a.gcode", &|a, t| seen.lock().unwrap().push((a, t)), &AtomicBool::new(false)).unwrap();
        let got = h.join().unwrap();
        assert_eq!(got.len(), 3);
        let md5 = md5_hex(&data);
        let total = data.len();
        assert!(got[0].0.starts_with("put /upload "));
        assert!(got[0].0.contains(&format!("content-range: bytes 0-{}/{total}", CHUNK - 1)), "{}", got[0].0);
        assert!(got[2].0.contains(&format!("content-range: bytes {}-{}/{total}", CHUNK * 2, total - 1)));
        assert!(got.iter().all(|(h, _)| h.contains(&format!("x-file-md5: {md5}")) && h.contains("x-token: code1") && h.contains("x-file-name: a.gcode")));
        assert_eq!(got.iter().map(|g| g.1).sum::<usize>(), total);
        assert_eq!(seen.lock().unwrap().last(), Some(&(total as u64, total as u64)));
        // a refused piece stops the upload with the reason
        let (port, h) = fake_upload(r#"{"error_code":9004}"#);
        let e = upload("127.0.0.1", port, "code1", &file, "a.gcode", &|_, _| {}, &AtomicBool::new(false)).unwrap_err();
        assert!(e.contains("MD5"), "{e}");
        assert_eq!(h.join().unwrap().len(), 1, "not sent again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Against a pretend Carbon 2 on this PC (the scratch `fake_cc2b.py`): TR_TEST_CC2=127.0.0.1
    /// with access code 123456. Uploads, starts, pauses, resumes and stops, and reads the camera.
    /// Never point it at a real printer: it starts a print.
    #[test]
    #[ignore]
    fn live_pretend_carbon2() {
        let Ok(host) = std::env::var("TR_TEST_CC2") else { return };
        assert!(host == "127.0.0.1" || host == "localhost", "only against the pretend printer");
        let dir = std::env::temp_dir().join("ff_cc2_live");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("t.gcode");
        let data: Vec<u8> = (0..2_500_000u32).map(|i| b"G1 X1 Y1
"[(i % 9) as usize]).collect();
        std::fs::write(&file, &data).unwrap();
        let pieces = std::sync::Mutex::new(0);
        upload(&host, UPLOAD_PORT, "123456", &file, "ff_live.gcode", &|_, _| *pieces.lock().unwrap() += 1, &AtomicBool::new(false)).unwrap();
        assert_eq!(*pieces.lock().unwrap(), 4, "progress at 0 and after each of 3 pieces");
        let mut s = Session::open(&host, "FAKE00CC2", "123456").unwrap();
        let mut replies = vec![];
        let mut state = 0;
        for c in [Control::Start { file: "ff_live.gcode".into(), level_bed: false, timelapse: false }, Control::Pause, Control::Resume, Control::Stop, Control::Camera { int: false }] {
            s.control(c).unwrap();
            let start = Instant::now();
            loop {
                assert!(start.elapsed() < Duration::from_secs(5), "no answer");
                match s.poll().unwrap() {
                    Update::Reply { what, code } => {
                        replies.push((what, code));
                        break;
                    }
                    Update::Status(st) => state = st.code,
                    _ => {}
                }
            }
        }
        assert_eq!(replies, vec![("start", 0), ("pause", 0), ("resume", 0), ("stop", 0), ("camera", 0)]);
        let _ = state;
        let mut frames = 0;
        camera_stream(&host, CAMERA_PORT, &AtomicBool::new(false), &mut |j| {
            assert!(image::load_from_memory(&j).is_ok());
            frames += 1;
            frames < 3
        })
        .unwrap();
        assert_eq!(frames, 3);
    }
}
