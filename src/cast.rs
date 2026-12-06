// Outcast — a Miracast sender for Linux.
// A project by Paolo Ciccone, written with Craft Anything.
// Copyright (c) 2026 Paolo Ciccone. Released under the MIT License (see LICENSE).

//! One casting session from start to finish, on its own thread:
//! connect → wait for the receiver → negotiate → create the virtual screen →
//! stream → (stop) → tear down and remove the virtual screen.

use crate::display::{self, Desktop, Mode, VirtualDisplay};
use crate::p2p::{self, Peer};
use crate::rtsp::{self, Event, Prefs};
use crate::stream::{self, Encoder, Streamer};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use eframe::egui;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub enum Target {
    /// Miracast over Infrastructure (same network).
    Network { ip: IpAddr, port: u16 },
    /// Classic Miracast over Wi-Fi Direct.
    WifiDirect(Peer),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    CreatingDisplay,
    Connecting,
    Waiting,
    Negotiating,
    Streaming,
    Stopping,
}

impl Stage {
    pub fn label(&self) -> &'static str {
        match self {
            Stage::Connecting => "Connecting to the display",
            Stage::Waiting => "Waiting for the display to answer",
            Stage::Negotiating => "Agreeing on picture and sound",
            Stage::CreatingDisplay => "Adding the virtual screen",
            Stage::Streaming => "Casting",
            Stage::Stopping => "Stopping and removing the screen",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Live {
    pub resolution: String,
    pub screen: String,
    pub encoder: String,
    pub audio: bool,
    pub kbps: u32,
    pub started: Instant,
    pub paused: bool,
    /// Desktop area of an extended X11 screen (windows can be sent there).
    pub area: Option<(i32, i32, u32, u32)>,
}

#[derive(Debug)]
pub enum CastEvent {
    Stage(Stage),
    Log(String),
    Live(Live),
    Ended(Option<String>),
}

pub struct Request {
    pub target: Target,
    pub name: String,
    pub mode: Mode,
    pub prefs: Prefs,
    pub encoder: Encoder,
    pub desktop: Desktop,
}

pub struct Handle {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Handle {
    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
    pub fn finished(&self) -> bool {
        self.thread.as_ref().map(|t| t.is_finished()).unwrap_or(true)
    }
    /// Stop and wait (used when the window closes).
    pub fn stop_and_wait(&mut self, max: Duration) {
        self.request_stop();
        let start = Instant::now();
        while !self.finished() && start.elapsed() < max {
            std::thread::sleep(Duration::from_millis(50));
        }
        if self.finished() {
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }
}

struct Ctx {
    tx: Sender<CastEvent>,
    repaint: egui::Context,
    stop: Arc<AtomicBool>,
}

impl Ctx {
    fn send(&self, e: CastEvent) {
        let _ = self.tx.send(e);
        self.repaint.request_repaint();
    }
    fn log(&self, s: impl Into<String>) {
        self.send(CastEvent::Log(s.into()));
    }
    fn stage(&self, s: Stage) {
        self.send(CastEvent::Stage(s));
    }
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

#[derive(Default)]
struct Resources {
    mice: Option<crate::mice::Control>,
    link: Option<p2p::Link>,
    rtsp: Option<rtsp::Session>,
    display: Option<VirtualDisplay>,
    streamer: Option<Streamer>,
    sink_tore_down: bool,
}

pub fn start(req: Request, tx: Sender<CastEvent>, repaint: egui::Context) -> Handle {
    let stop = Arc::new(AtomicBool::new(false));
    let ctx = Ctx { tx, repaint, stop: stop.clone() };
    let thread = std::thread::spawn(move || {
        let mut res = Resources::default();
        let result = run(&req, &ctx, &mut res);
        ctx.stage(Stage::Stopping);
        cleanup(&ctx, &mut res);
        let err = match result {
            Ok(()) => None,
            Err(e) if e == "cancelled" => None,
            Err(e) => Some(e),
        };
        if let Some(e) = &err {
            ctx.log(format!("Stopped: {e}"));
        } else {
            ctx.log("Casting stopped");
        }
        ctx.send(CastEvent::Ended(err));
    });
    Handle { stop, thread: Some(thread) }
}

fn bind_rtsp() -> Result<(TcpListener, u16), String> {
    for port in 7236..7250u16 {
        if let Ok(l) = TcpListener::bind(("0.0.0.0", port)) {
            l.set_nonblocking(true).ok();
            return Ok((l, port));
        }
    }
    Err("could not open the Miracast control port (7236); is another casting program running?".into())
}

// ---- what we learned about each receiver ------------------------------------

fn receivers_path() -> std::path::PathBuf {
    crate::util::config_dir().join("receivers.json")
}

fn receivers() -> serde_json::Value {
    std::fs::read_to_string(receivers_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .filter(|v: &serde_json::Value| v.is_object())
        .unwrap_or_else(|| serde_json::json!({}))
}

fn remember(name: &str, key: &str, value: bool) {
    let mut all = receivers();
    if !all[name].is_object() {
        all[name] = serde_json::json!({});
    }
    all[name][key] = serde_json::Value::Bool(value);
    let _ = std::fs::create_dir_all(crate::util::config_dir());
    let _ = std::fs::write(receivers_path(), serde_json::to_string_pretty(&all).unwrap_or_default());
}

/// The receiver offered 4K before and 4K casting did not fail with it.
pub fn known_4k(name: &str) -> bool {
    let all = receivers();
    all[name]["4k"].as_bool() == Some(true) && all[name]["4k_failed"].as_bool() != Some(true)
}

fn run(req: &Request, ctx: &Ctx, res: &mut Resources) -> Result<(), String> {
    // 1. Add the virtual screen first: receivers give up if the picture does
    //    not start within a few seconds of PLAY, and adding a screen can take
    //    several seconds (driver re-probes, the desktop rearranging).
    ctx.stage(Stage::CreatingDisplay);
    // 4K: when asked for, or with "best" once this receiver has shown it can.
    let mut prefs = req.prefs.clone();
    let auto_4k = prefs.max_res == rtsp::MaxRes::Auto && known_4k(&req.name);
    let (want_w, want_h) = match prefs.max_res {
        rtsp::MaxRes::P2160 => (3840, 2160),
        rtsp::MaxRes::Auto if auto_4k => (3840, 2160),
        rtsp::MaxRes::Auto | rtsp::MaxRes::P1080 => (1920, 1080),
        rtsp::MaxRes::P720 => (1280, 720),
        rtsp::MaxRes::P480 => (720, 480),
    };
    let want_fps = if want_h >= 2160 { 30 } else if prefs.allow_60fps { 60 } else { 30 };
    let mut lg = |s: String| ctx.log(s);
    let (vd, capture) = display::create(&req.desktop, &req.mode, want_w, want_h, want_fps, &mut lg)?;
    // When duplicating, 4K only helps if the mirrored screen is bigger than Full HD.
    let source_h = match (&req.mode, &capture) {
        (display::Mode::Mirror { .. }, display::Capture::X11 { h, .. }) => Some(*h),
        _ => None,
    };
    prefs.want_4k = match prefs.max_res {
        rtsp::MaxRes::P2160 => true,
        rtsp::MaxRes::Auto => auto_4k && source_h.map(|h| h > 1080).unwrap_or(true),
        _ => false,
    };
    let screen_label = vd.label.clone();
    let area = if vd.x11_extended { vd.geometry } else { None };
    res.display = Some(vd);
    if ctx.stopped() {
        return Err("cancelled".into());
    }

    ctx.stage(Stage::Connecting);
    let (listener, port) = bind_rtsp()?;
    ctx.log(format!("Listening for the display on port {port}"));
    let mut expect_ip: Option<IpAddr> = None;

    match &req.target {
        Target::Network { ip, port: cport } => {
            ctx.log(format!("Contacting {} at {ip}:{cport} (Miracast over the network)", req.name));
            let name = format!("{} (Linux)", crate::util::hostname());
            // Some adapters drop off Wi-Fi for a few seconds at a time (power
            // saving); keep trying for up to a minute.
            let started = Instant::now();
            let mut attempt = 0;
            let mut c = loop {
                attempt += 1;
                match crate::mice::Control::connect(SocketAddr::new(*ip, *cport), &name, crate::util::source_id()) {
                    Ok(c) => break c,
                    Err(e) => {
                        if ctx.stopped() {
                            return Err("cancelled".into());
                        }
                        if started.elapsed() > Duration::from_secs(60) {
                            return Err(format!("could not reach the display at {ip}:{cport} for a minute ({e}). Check that it is switched on and shows its “ready to connect” screen"));
                        }
                        ctx.log(format!("Display not answering yet ({e}); trying again (attempt {attempt})…"));
                        std::thread::sleep(Duration::from_millis(1500));
                    }
                }
            };
            c.source_ready(port).map_err(|e| format!("the display dropped the connection: {e}"))?;
            ctx.log("Sent SOURCE_READY; the display should now connect back");
            expect_ip = Some(*ip);
            res.mice = Some(c);
        }
        Target::WifiDirect(peer) => {
            ctx.log(format!("Forming a Wi-Fi Direct link with {} ({}) — accept it on the TV if asked", peer.name, peer.mac));
            let stop = ctx.stop.clone();
            let link = p2p::connect(peer, port, &move || stop.load(Ordering::Relaxed))?;
            ctx.log("Wi-Fi Direct link is up");
            res.link = Some(link);
        }
    }

    ctx.stage(Stage::Waiting);
    let stream = accept(&listener, expect_ip, ctx)?;
    let peer = stream.peer_addr().map(|a| a.to_string()).unwrap_or_default();
    ctx.log(format!("Display connected from {peer}"));

    ctx.stage(Stage::Negotiating);
    let tx = ctx.tx.clone();
    let rp = ctx.repaint.clone();
    let mut sess = rtsp::Session::new(
        stream,
        Box::new(move |s| {
            let _ = tx.send(CastEvent::Log(s));
            rp.request_repaint();
        }),
    )
    .map_err(|e| e.to_string())?;
    let stop = ctx.stop.clone();
    let neg = sess.negotiate(&prefs, &move || stop.load(Ordering::Relaxed))?;
    res.rtsp = Some(sess);
    if neg.sink_4k {
        remember(&req.name, "4k", true);
        if prefs.max_res == rtsp::MaxRes::Auto && !prefs.want_4k && source_h.is_none() {
            ctx.log("This display can show 4K; “Best the display supports” will use 4K from the next time you cast");
        }
    }
    if prefs.max_res == rtsp::MaxRes::P2160 && !neg.sink_4k {
        ctx.log("This display did not offer 4K, so the picture is sent in Full HD");
    }
    let is_4k = neg.height >= 2160;
    if let Some(n) = &neg.sink_name {
        ctx.log(format!("The display calls itself “{n}”"));
    }

    // 2. The receiver said PLAY: start the picture right away.
    let streamer = stream::start(capture, &neg, req.encoder)?;
    ctx.log(format!("Encoder: {}", req.encoder.label()));
    ctx.log(streamer.command_line.clone());
    let stats = streamer.stats.clone();
    res.streamer = Some(streamer);
    ctx.stage(Stage::Streaming);

    let started = Instant::now();
    let mut last_keepalive = Instant::now();
    let mut last_stats = Instant::now();
    let mut last_bytes = 0u64;
    let mut idle_since: Option<Instant> = None;
    let mut confirmed_4k = false;
    loop {
        if ctx.stopped() {
            return Ok(());
        }
        let sess = res.rtsp.as_mut().unwrap();
        match sess.poll(Duration::from_millis(200)) {
            Some(ev @ (Event::Teardown | Event::Closed)) => {
                res.sink_tore_down = true;
                let what = if matches!(ev, Event::Teardown) { "the display ended the session" } else { "the display closed the connection" };
                if is_4k && started.elapsed() < Duration::from_secs(20) {
                    // 4K did not hold: remember it so “best” uses Full HD next time.
                    remember(&req.name, "4k_failed", true);
                    return Err(format!("{what} shortly after 4K started. The next cast with “Best the display supports” will use Full HD; or pick Full HD under Picture size"));
                }
                return Err(what.into());
            }
            Some(Event::Paused) => {
                stats.paused.store(true, Ordering::Relaxed);
                ctx.log("The display paused the stream");
            }
            Some(Event::Resumed) => {
                stats.paused.store(false, Ordering::Relaxed);
                ctx.log("The display resumed the stream");
            }
            Some(Event::IdrRequest) => {}
            None => {}
        }
        if is_4k && !confirmed_4k && started.elapsed() > Duration::from_secs(20) {
            confirmed_4k = true;
            remember(&req.name, "4k_failed", false);
            ctx.log("4K is working with this display");
        }
        if last_keepalive.elapsed() > Duration::from_secs(20) {
            let _ = sess.keepalive();
            last_keepalive = Instant::now();
        }
        if let Some(why) = res.display.as_ref().and_then(|d| d.failure()) {
            return Err(why);
        }
        let st = res.streamer.as_mut().unwrap();
        if !st.alive() {
            let why = st.stats.last_error.lock().unwrap().clone().unwrap_or_else(|| "unknown reason".into());
            return Err(format!("the screen capture/encoder stopped: {why}"));
        }
        if last_stats.elapsed() >= Duration::from_secs(1) {
            let b = stats.bytes.load(Ordering::Relaxed);
            let secs = last_stats.elapsed().as_secs_f64();
            let kbps = ((b - last_bytes) as f64 * 8.0 / 1000.0 / secs) as u32;
            last_bytes = b;
            last_stats = Instant::now();
            if kbps == 0 {
                let since = *idle_since.get_or_insert_with(Instant::now);
                if since.elapsed() > Duration::from_secs(15) {
                    let why = stats.last_error.lock().unwrap().clone().unwrap_or_else(|| "no picture data was produced".into());
                    return Err(format!("nothing is being sent: {why}"));
                }
            } else {
                idle_since = None;
            }
            ctx.send(CastEvent::Live(Live {
                resolution: format!("{}×{} at {} fps", neg.width, neg.height, neg.fps),
                screen: screen_label.clone(),
                encoder: req.encoder.label().into(),
                audio: neg.aac_audio,
                kbps,
                started,
                paused: stats.paused.load(Ordering::Relaxed),
                area,
            }));
        }
    }
}

fn accept(listener: &TcpListener, expect: Option<IpAddr>, ctx: &Ctx) -> Result<TcpStream, String> {
    let start = Instant::now();
    loop {
        if ctx.stopped() {
            return Err("cancelled".into());
        }
        match listener.accept() {
            Ok((s, addr)) => {
                if let Some(ip) = expect {
                    if addr.ip() != ip {
                        ctx.log(format!("Note: connection came from {} rather than {ip}", addr.ip()));
                    }
                }
                s.set_nonblocking(false).ok();
                return Ok(s);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e.to_string()),
        }
        if start.elapsed() > Duration::from_secs(45) {
            let fw = crate::firewall::detect();
            return Err(match fw.kind {
                Some(k) if !fw.opened => format!(
                    "the display accepted the request but never connected back. This computer's firewall ({}) is probably blocking it: use “Allow Miracast through the firewall” above, then try again",
                    k.label()
                ),
                _ => "the display accepted the request but never connected back. Make sure it shows its “ready to connect” screen, then try again; if a firewall runs on this computer, allow TCP port 7236".into(),
            });
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn cleanup(ctx: &Ctx, res: &mut Resources) {
    if let Some(mut s) = res.streamer.take() {
        s.stop();
        ctx.log("Stopped the picture stream");
    }
    if let Some(mut r) = res.rtsp.take() {
        if !res.sink_tore_down {
            r.teardown();
            ctx.log("Told the display to end the session");
        }
    }
    if let Some(mut d) = res.display.take() {
        let mut lg = |s: String| ctx.log(s);
        d.remove(&mut lg);
    }
    if let Some(mut m) = res.mice.take() {
        m.stop_projection();
    }
    if let Some(l) = res.link.take() {
        l.disconnect();
        ctx.log("Closed the Wi-Fi Direct link");
    }
}
