// Outcast — a Miracast sender for Linux.
// A project by Paolo Ciccone, written with Craft Anything.
// Copyright (c) 2026 Paolo Ciccone. Released under the MIT License (see LICENSE).

//! Wi-Fi Display (Miracast) RTSP control session, source side.
//! The receiver connects to us; we drive capability exchange M1..M7,
//! keep-alives (M16) and teardown.

use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, TcpStream};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct Msg {
    pub first: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Msg {
    pub fn is_response(&self) -> bool {
        self.first.starts_with("RTSP/")
    }
    pub fn status(&self) -> u16 {
        self.first.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0)
    }
    pub fn method(&self) -> &str {
        self.first.split_whitespace().next().unwrap_or("")
    }
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
    pub fn cseq(&self) -> u32 {
        self.header("CSeq").and_then(|s| s.trim().parse().ok()).unwrap_or(0)
    }
    pub fn param(&self, key: &str) -> Option<String> {
        self.body.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            (k.trim() == key).then(|| v.trim().to_string())
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaxRes {
    Auto,
    P2160,
    P1080,
    P720,
    P480,
}

#[derive(Clone, Debug)]
pub struct Prefs {
    pub max_res: MaxRes,
    pub allow_60fps: bool,
    pub audio: bool,
    pub mice: bool,
    /// Try 4K through the Miracast R2 format list (falls back to 1080p).
    pub want_4k: bool,
}

#[derive(Clone, Debug)]
pub struct Negotiated {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub h264_high: bool,
    pub level: &'static str,
    pub aac_audio: bool,
    pub rtp_port: u16,
    pub sink_ip: IpAddr,
    pub sink_name: Option<String>,
    /// The receiver advertised 4K (Miracast R2) support.
    pub sink_4k: bool,
}

#[derive(Debug)]
pub enum Event {
    Teardown,
    Paused,
    Resumed,
    IdrRequest,
    Closed,
}

/// CEA resolution table from the Wi-Fi Display spec (bit index -> mode).
const CEA: &[(u32, u32, u32, bool)] = &[
    (640, 480, 60, false),
    (720, 480, 60, false),
    (720, 480, 60, true),
    (720, 576, 50, false),
    (720, 576, 50, true),
    (1280, 720, 30, false),
    (1280, 720, 60, false),
    (1920, 1080, 30, false),
    (1920, 1080, 60, false),
    (1920, 1080, 60, true),
    (1280, 720, 25, false),
    (1280, 720, 50, false),
    (1920, 1080, 25, false),
    (1920, 1080, 50, false),
    (1920, 1080, 50, true),
    (1280, 720, 24, false),
    (1920, 1080, 24, false),
];

fn needed_level(w: u32, fps: u32) -> (u8, &'static str) {
    match (w, fps > 30) {
        (1920, true) => (0x10, "4.2"),
        (1920, false) => (0x04, "4.0"),
        (1280, true) => (0x02, "3.2"),
        _ => (0x01, "3.1"),
    }
}

pub struct Session {
    stream: TcpStream,
    buf: Vec<u8>,
    cseq: u32,
    pub local_ip: IpAddr,
    pub peer_ip: IpAddr,
    session_id: String,
    log: Box<dyn FnMut(String) + Send>,
}

impl Session {
    pub fn new(stream: TcpStream, log: Box<dyn FnMut(String) + Send>) -> std::io::Result<Self> {
        stream.set_nodelay(true).ok();
        let local_ip = stream.local_addr()?.ip();
        let peer_ip = stream.peer_addr()?.ip();
        let session_id = format!("{:08X}", crate::util::random_u32());
        Ok(Self { stream, buf: Vec::new(), cseq: 0, local_ip, peer_ip, session_id, log })
    }

    fn log(&mut self, s: impl Into<String>) {
        (self.log)(s.into());
    }

    /// Read one message, waiting at most `timeout`. Ok(None) on timeout.
    pub fn read_msg(&mut self, timeout: Duration) -> std::io::Result<Option<Msg>> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(m) = self.try_parse() {
                return Ok(Some(m));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            self.stream.set_read_timeout(Some(left.max(Duration::from_millis(5)))).ok();
            let mut tmp = [0u8; 4096];
            match self.stream.read(&mut tmp) {
                Ok(0) => return Err(std::io::Error::new(ErrorKind::UnexpectedEof, "receiver closed the connection")),
                Ok(n) => self.buf.extend_from_slice(&tmp[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {
                    return Ok(self.try_parse());
                }
                Err(e) => return Err(e),
            }
        }
    }

    fn try_parse(&mut self) -> Option<Msg> {
        // Skip stray interleaved bytes until something that looks like a start line.
        let end = self.buf.windows(4).position(|w| w == b"\r\n\r\n")?;
        let head = String::from_utf8_lossy(&self.buf[..end]).into_owned();
        let mut lines = head.split("\r\n");
        let first = lines.next()?.trim().to_string();
        let mut headers = Vec::new();
        for l in lines {
            if let Some((k, v)) = l.split_once(':') {
                headers.push((k.trim().to_string(), v.trim().to_string()));
            }
        }
        let clen = headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("Content-Length"))
            .and_then(|(_, v)| v.parse::<usize>().ok())
            .unwrap_or(0);
        if self.buf.len() < end + 4 + clen {
            return None;
        }
        let body = String::from_utf8_lossy(&self.buf[end + 4..end + 4 + clen]).into_owned();
        self.buf.drain(..end + 4 + clen);
        Some(Msg { first, headers, body })
    }

    fn write(&mut self, s: &str) -> std::io::Result<()> {
        self.stream.write_all(s.as_bytes())
    }

    pub fn request(&mut self, method: &str, url: &str, body: &str) -> std::io::Result<u32> {
        self.cseq += 1;
        let mut s = format!("{method} {url} RTSP/1.0\r\nCSeq: {}\r\n", self.cseq);
        if method == "OPTIONS" {
            s.push_str("Require: org.wfa.wfd1.0\r\n");
        }
        if !body.is_empty() {
            s.push_str(&format!("Content-Type: text/parameters\r\nContent-Length: {}\r\n", body.len()));
        }
        s.push_str("\r\n");
        s.push_str(body);
        self.write(&s)?;
        Ok(self.cseq)
    }

    fn respond(&mut self, cseq: u32, extra: &str) -> std::io::Result<()> {
        let s = format!("RTSP/1.0 200 OK\r\nCSeq: {cseq}\r\n{extra}\r\n");
        self.write(&s)
    }

    /// Answer requests that can arrive at any time. Returns an event if relevant.
    fn handle_request(&mut self, m: &Msg) -> std::io::Result<Option<Event>> {
        let cseq = m.cseq();
        let sess = format!("Session: {};timeout=30\r\n", self.session_id);
        match m.method() {
            "OPTIONS" => {
                self.respond(cseq, "Public: org.wfa.wfd1.0, SETUP, TEARDOWN, PLAY, PAUSE, GET_PARAMETER, SET_PARAMETER\r\n")?;
                Ok(None)
            }
            "TEARDOWN" => {
                self.respond(cseq, &sess)?;
                Ok(Some(Event::Teardown))
            }
            "PAUSE" => {
                self.respond(cseq, &sess)?;
                Ok(Some(Event::Paused))
            }
            "PLAY" => {
                self.respond(cseq, &sess)?;
                Ok(Some(Event::Resumed))
            }
            "SET_PARAMETER" if m.body.contains("wfd_idr_request") => {
                self.respond(cseq, "")?;
                Ok(Some(Event::IdrRequest))
            }
            _ => {
                self.respond(cseq, "")?;
                Ok(None)
            }
        }
    }

    /// Wait for the response to `cseq`, answering any requests meanwhile.
    fn wait_response(&mut self, cseq: u32, timeout: Duration) -> Result<Msg, String> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err("the display stopped answering".into());
            }
            match self.read_msg(left).map_err(|e| e.to_string())? {
                Some(m) if m.is_response() && m.cseq() == cseq => return Ok(m),
                Some(m) if !m.is_response() => {
                    if let Some(Event::Teardown) = self.handle_request(&m).map_err(|e| e.to_string())? {
                        return Err("the display ended the session".into());
                    }
                }
                _ => {}
            }
        }
    }

    pub fn negotiate(&mut self, prefs: &Prefs, cancel: &dyn Fn() -> bool) -> Result<Negotiated, String> {
        let io = |e: std::io::Error| e.to_string();
        // M1: our OPTIONS.
        self.log("M1 → OPTIONS");
        let c = self.request("OPTIONS", "*", "").map_err(io)?;
        let r = self.wait_response(c, Duration::from_secs(8))?;
        if r.status() != 200 {
            return Err(format!("display refused OPTIONS ({})", r.status()));
        }
        // M2: the receiver's OPTIONS (answered by handle_request). Give it a moment.
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            match self.read_msg(Duration::from_millis(300)).map_err(io)? {
                Some(m) if !m.is_response() => {
                    let is_opt = m.method() == "OPTIONS";
                    self.handle_request(&m).map_err(io)?;
                    if is_opt {
                        self.log("M2 ← OPTIONS answered");
                        break;
                    }
                }
                _ => {}
            }
        }
        if cancel() {
            return Err("cancelled".into());
        }

        // M3: ask for capabilities.
        self.log("M3 → asking the display what it supports");
        let mut want = String::from(
            "wfd_video_formats\r\nwfd_audio_codecs\r\nwfd_client_rtp_ports\r\nwfd_content_protection\r\nwfd_display_edid\r\nwfd_uibc_capability\r\nwfd_standby_resume_capability\r\nintel_friendly_name\r\n",
        );
        if prefs.mice {
            want.push_str("microsoft_format_change_capability\r\nmicrosoft_latency_management_capability\r\nmicrosoft_max_bitrate\r\n");
        }
        let c = self.request("GET_PARAMETER", "rtsp://localhost/wfd1.0", &want).map_err(io)?;
        let caps = self.wait_response(c, Duration::from_secs(8))?;
        if caps.status() != 200 {
            return Err(format!("display refused capability query ({})", caps.status()));
        }
        let mut vf = caps.param("wfd_video_formats").unwrap_or_default();
        let mut af = caps.param("wfd_audio_codecs").unwrap_or_default();
        // A second, separate question for the newer (Miracast R2) format list:
        // the only way a receiver can describe 4K. Kept apart so the standard
        // answer above is never affected; a receiver that does not know it
        // simply leaves it out.
        let mut vf2 = String::new();
        if prefs.want_4k || prefs.max_res == MaxRes::Auto {
            let c = self
                .request("GET_PARAMETER", "rtsp://localhost/wfd1.0", "wfd2_video_formats\r\nwfd2_audio_codecs\r\n")
                .map_err(io)?;
            if let Ok(r) = self.wait_response(c, Duration::from_secs(5)) {
                if r.status() == 200 {
                    vf2 = r.param("wfd2_video_formats").unwrap_or_default();
                    if af.is_empty() || af == "none" {
                        af = r.param("wfd2_audio_codecs").unwrap_or_default();
                    }
                }
            }
        }
        let ports = caps.param("wfd_client_rtp_ports").unwrap_or_default();
        let sink_name = caps.param("intel_friendly_name");
        if !vf2.is_empty() {
            self.log(format!("display video (R2): {vf2}"));
        }
        if !vf.is_empty() {
            self.log(format!("display video: {vf}"));
        }
        self.log(format!("display audio: {}", if af.is_empty() { "none" } else { &af }));
        let r2 = parse_r2(&vf2);
        let sink_4k = r2.iter().any(|e| e.cea & (1 << CEA_2160P30_BIT) != 0);
        if vf.is_empty() || vf == "none" {
            // Receivers that answer with the R2 list leave out the R1 one: derive it.
            if let Some(e) = r2.iter().find(|e| e.profile & 0x03 != 0).or(r2.first()) {
                let prof = if e.profile & 0x01 != 0 { 0x01 } else { 0x02 };
                let lvl = if e.level >= 0x10 { 0x10 } else { (e.level as u8).max(0x01) };
                vf = format!("00 00 {prof:02x} {lvl:02x} {:08x} 00000000 00000000 00 0000 0000 00 none none", e.cea & 0x1ffff);
            }
        }
        let aac = prefs.audio && af.split(',').any(|e| e.trim().starts_with("AAC"));
        let rtp_port: u16 = ports.split_whitespace().nth(1).and_then(|p| p.parse().ok()).unwrap_or(19000);
        let url = format!("wfd_presentation_URL: rtsp://{}/wfd1.0/streamid=0 none\r\n", self.local_ip);
        let ports_line = format!("wfd_client_rtp_ports: RTP/AVP/UDP;unicast {rtp_port} 0 mode=play\r\n");

        // 4K through R2, if both sides want it.
        let mut chosen: Option<(u32, u32, u32, bool, &'static str)> = None;
        if prefs.want_4k && sink_4k {
            let e = r2
                .iter()
                .find(|e| e.cea & (1 << CEA_2160P30_BIT) != 0 && e.profile & 0x01 != 0)
                .or_else(|| r2.iter().find(|e| e.cea & (1 << CEA_2160P30_BIT) != 0 && e.profile & 0x02 != 0))
                .or_else(|| r2.iter().find(|e| e.cea & (1 << CEA_2160P30_BIT) != 0))
                .cloned()
                .unwrap();
            let high = e.profile & 0x01 == 0;
            let prof = if high { 0x02 } else { 0x01 };
            let mut body = format!(
                "wfd2_video_formats: 00 {:02x} {prof:02x} 0040 {:012x} 000000000000 000000000000 00 0000 0000 00 00\r\n",
                e.codec,
                1u64 << CEA_2160P30_BIT
            );
            if aac {
                body.push_str("wfd2_audio_codecs: AAC 00000001 00\r\n");
            }
            body.push_str(&url);
            body.push_str(&ports_line);
            self.log("M4 → asking for 4K (3840×2160 at 30 fps, Miracast R2)");
            let c = self.request("SET_PARAMETER", "rtsp://localhost/wfd1.0", &body).map_err(io)?;
            let r = self.wait_response(c, Duration::from_secs(8))?;
            if r.status() == 200 {
                chosen = Some((3840, 2160, 30, high, "5.1"));
            } else {
                self.log(format!("The display declined 4K ({}); using the standard formats", r.status()));
            }
        } else if prefs.want_4k {
            self.log("This display did not offer 4K; using the standard formats");
        }

        let (w, h, fps, high, level) = match chosen {
            Some(c) => c,
            None => {
                let (w, h, fps, cea_bit, high, level_hex, level) = choose_video(&vf, prefs)?;
                // M4: tell the receiver what we will send.
                let mut body = format!(
                    "wfd_video_formats: 00 00 {} {:02x} {:08x} 00000000 00000000 00 0000 0000 00 none none\r\n",
                    if high { "02" } else { "01" },
                    level_hex,
                    1u32 << cea_bit
                );
                if aac {
                    body.push_str("wfd_audio_codecs: AAC 00000001 00\r\n");
                }
                body.push_str(&url);
                body.push_str(&ports_line);
                self.log("M4 → sending chosen format");
                let c = self.request("SET_PARAMETER", "rtsp://localhost/wfd1.0", &body).map_err(io)?;
                let r = self.wait_response(c, Duration::from_secs(8))?;
                if r.status() != 200 {
                    return Err(format!("display rejected the chosen format ({})", r.status()));
                }
                (w, h, fps, high, level)
            }
        };
        self.log(format!("chosen: {w}×{h} at {fps} fps, {}", if aac { "with sound (AAC)" } else { "no sound" }));

        // M5: trigger SETUP.
        self.log("M5 → trigger SETUP");
        let c = self
            .request("SET_PARAMETER", "rtsp://localhost/wfd1.0", "wfd_trigger_method: SETUP\r\n")
            .map_err(io)?;
        let mut m5_ok = false;
        let mut setup_done = false;
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut rtp_port = rtp_port;
        // M6 SETUP and M7 PLAY come from the receiver.
        loop {
            if cancel() {
                return Err("cancelled".into());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err("the display never asked to start playing".into());
            }
            let Some(m) = self.read_msg(left.min(Duration::from_millis(500))).map_err(io)? else { continue };
            if m.is_response() {
                if m.cseq() == c {
                    m5_ok = m.status() == 200;
                }
                continue;
            }
            match m.method() {
                "SETUP" => {
                    let tr = m.header("Transport").unwrap_or("").to_string();
                    if let Some(p) = tr.split(';').find_map(|p| p.trim().strip_prefix("client_port=")) {
                        if let Some(n) = p.split('-').next().and_then(|n| n.parse().ok()) {
                            rtp_port = n;
                        }
                    }
                    let extra = format!(
                        "Session: {};timeout=30\r\nTransport: RTP/AVP/UDP;unicast;client_port={rtp_port};server_port=50000-50001\r\n",
                        self.session_id
                    );
                    self.respond(m.cseq(), &extra).map_err(io)?;
                    self.log("M6 ← SETUP accepted");
                    setup_done = true;
                }
                "PLAY" => {
                    let extra = format!("Session: {};timeout=30\r\nRange: npt=now-\r\n", self.session_id);
                    self.respond(m.cseq(), &extra).map_err(io)?;
                    self.log("M7 ← PLAY, starting the picture");
                    let _ = (m5_ok, setup_done);
                    return Ok(Negotiated {
                        width: w,
                        height: h,
                        fps,
                        h264_high: high,
                        level,
                        aac_audio: aac,
                        rtp_port,
                        sink_ip: self.peer_ip,
                        sink_name,
                        sink_4k,
                    });
                }
                _ => {
                    if let Some(Event::Teardown) = self.handle_request(&m).map_err(io)? {
                        return Err("the display ended the session".into());
                    }
                }
            }
        }
    }

    /// Capability probe: M1, M2 and an M3 asking for `params`; returns the raw answer.
    pub fn probe(&mut self, params: &[&str]) -> Result<String, String> {
        let io = |e: std::io::Error| e.to_string();
        let c = self.request("OPTIONS", "*", "").map_err(io)?;
        self.wait_response(c, Duration::from_secs(8))?;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Some(m) = self.read_msg(Duration::from_millis(300)).map_err(io)? {
                if !m.is_response() {
                    let opt = m.method() == "OPTIONS";
                    self.handle_request(&m).map_err(io)?;
                    if opt {
                        break;
                    }
                }
            }
        }
        let body: String = params.iter().map(|p| format!("{p}\r\n")).collect();
        let c = self.request("GET_PARAMETER", "rtsp://localhost/wfd1.0", &body).map_err(io)?;
        let r = self.wait_response(c, Duration::from_secs(8))?;
        Ok(format!("{} \n{}", r.first, r.body))
    }

    /// M16 keep-alive.
    pub fn keepalive(&mut self) -> std::io::Result<()> {
        self.request("GET_PARAMETER", "rtsp://localhost/wfd1.0", "").map(|_| ())
    }

    /// Ask the receiver to tear down, and wait briefly for its TEARDOWN.
    pub fn teardown(&mut self) {
        if self
            .request("SET_PARAMETER", "rtsp://localhost/wfd1.0", "wfd_trigger_method: TEARDOWN\r\n")
            .is_err()
        {
            return;
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            match self.read_msg(Duration::from_millis(300)) {
                Ok(Some(m)) if !m.is_response() => {
                    if let Ok(Some(Event::Teardown)) = self.handle_request(&m) {
                        break;
                    }
                }
                Err(_) => break,
                _ => {}
            }
        }
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }

    /// Process anything the receiver sent, waiting up to `timeout`.
    pub fn poll(&mut self, timeout: Duration) -> Option<Event> {
        match self.read_msg(timeout) {
            Ok(Some(m)) if !m.is_response() => self.handle_request(&m).ok().flatten(),
            Ok(_) => None,
            Err(_) => Some(Event::Closed),
        }
    }
}

/// Bit of 3840×2160 at 30 Hz in the Miracast R2 (extended) CEA bitmap. Bits
/// 0–16 are the R1 table; 17 is 2160p30 in the extended table.
pub const CEA_2160P30_BIT: u32 = 17;

/// One codec entry of a `wfd2_video_formats` answer.
#[derive(Clone, Debug)]
pub struct R2Entry {
    pub codec: u8,
    pub profile: u8,
    pub level: u16,
    pub cea: u64,
}

/// Parse "native codec profile level cea vesa hh latency min-slice slice-enc frc, codec …".
pub fn parse_r2(v: &str) -> Vec<R2Entry> {
    let mut out = Vec::new();
    if v.trim().is_empty() || v.trim() == "none" {
        return out;
    }
    for (i, part) in v.split(',').enumerate() {
        let mut t: Vec<&str> = part.split_whitespace().collect();
        if i == 0 && !t.is_empty() {
            t.remove(0); // native resolution
        }
        if t.len() < 4 {
            continue;
        }
        let hx = |s: &str| u64::from_str_radix(s, 16).ok();
        if let (Some(codec), Some(profile), Some(level), Some(cea)) = (hx(t[0]), hx(t[1]), hx(t[2]), hx(t[3])) {
            out.push(R2Entry { codec: codec as u8, profile: profile as u8, level: level as u16, cea });
        }
    }
    out
}

/// Pick a resolution/profile the receiver supports, within the user's limits.
fn choose_video(vf: &str, prefs: &Prefs) -> Result<(u32, u32, u32, u32, bool, u8, &'static str), String> {
    let toks: Vec<&str> = vf.split(|c: char| c.is_whitespace() || c == ',').filter(|t| !t.is_empty()).collect();
    if toks.len() < 6 || toks.get(2) == Some(&"none") {
        return Err("the display reported no supported video formats".into());
    }
    // tokens: native, preferred, then entries of 11 fields each.
    let mut best: Option<(u32, u32, u32, u32, bool, u8, &'static str)> = None;
    let mut i = 2;
    while i + 2 < toks.len() {
        let profile = u8::from_str_radix(toks[i], 16).unwrap_or(1);
        let level = u8::from_str_radix(toks[i + 1], 16).unwrap_or(1);
        let cea = u32::from_str_radix(toks.get(i + 2).unwrap_or(&"0"), 16).unwrap_or(0);
        let high = profile & 0x01 == 0;
        let max_h = match prefs.max_res {
            MaxRes::Auto | MaxRes::P1080 | MaxRes::P2160 => 1080,
            MaxRes::P720 => 720,
            MaxRes::P480 => 576,
        };
        for (bit, &(w, h, fps, interlaced)) in CEA.iter().enumerate() {
            if cea & (1 << bit) == 0 || interlaced || h > max_h {
                continue;
            }
            if fps > 30 && !prefs.allow_60fps {
                continue;
            }
            let (need_hex, need) = needed_level(w, fps);
            // Highest level bit the receiver advertises.
            let sink_lvl = if level == 0 { 0x01 } else { 1u8 << (7 - level.leading_zeros() as u8) };
            if need_hex > sink_lvl && w > 640 {
                continue;
            }
            let score = w * h * fps.min(60);
            let better = best.map(|b| score > b.0 * b.1 * b.2 || (score == b.0 * b.1 * b.2 && !high && b.4)).unwrap_or(true);
            if better {
                best = Some((w, h, fps, bit as u32, high, need_hex, need));
            }
        }
        i += 11;
    }
    best.ok_or_else(|| "no common video format with the display".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_r2() {
        let v = "40 01 10 0040 0000000fdeff 00015fffffff 000000000fff 10 0000 001f 11, 01 20 0040 0000000fdeff 00015fffffff 000000000fff 10 0000 001f 11, 01 02 0040 0000000fdeff 00015fffffff 000000000fff 10 0000 001f 11 00";
        let e = parse_r2(v);
        assert_eq!(e.len(), 3);
        assert_eq!((e[0].codec, e[0].profile, e[0].level), (1, 0x10, 0x40));
        assert!(e[2].cea & (1 << CEA_2160P30_BIT) != 0);
    }

    #[test]
    fn picks_1080p30() {
        let p = Prefs { max_res: MaxRes::Auto, allow_60fps: false, audio: true, mice: false, want_4k: false };
        let r = choose_video("00 00 01 10 0001ffff 1fffffff 00000fff 00 0000 0000 00 none none", &p).unwrap();
        assert_eq!((r.0, r.1, r.2), (1920, 1080, 30));
        let p = Prefs { allow_60fps: true, ..p };
        let r = choose_video("00 00 01 10 0001ffff 1fffffff 00000fff 00 0000 0000 00 none none", &p).unwrap();
        assert_eq!((r.0, r.1, r.2), (1920, 1080, 60));
        let r = choose_video("00 00 01 02 000000e3 00000000 00000000 00 0000 0000 00 none none", &p).unwrap();
        assert_eq!((r.0, r.1, r.2), (1280, 720, 60));
    }
}
