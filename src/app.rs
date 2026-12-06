// Outcast — a Miracast sender for Linux.
// A project by Paolo Ciccone, written with Craft Anything.
// Copyright (c) 2026 Paolo Ciccone. Released under the MIT License (see LICENSE).

//! The window.

use crate::cast::{self, CastEvent, Live, Stage};
use crate::display::{self, Desktop, Monitor, Side};
use crate::p2p::P2pStatus;
use crate::rtsp::{MaxRes, Prefs};
use crate::scan::{self, Msg, Receiver, SysInfo, Via};
use eframe::egui::{self, Align, Align2, Color32, CornerRadius, FontId, Layout, Margin, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver as Rx, Sender};
use std::time::{Duration, Instant};

const BG: Color32 = Color32::from_rgb(14, 18, 26);
const PANEL: Color32 = Color32::from_rgb(20, 25, 35);
const CARD: Color32 = Color32::from_rgb(28, 34, 47);
const CARD_HOVER: Color32 = Color32::from_rgb(34, 42, 58);
const LINE: Color32 = Color32::from_rgb(44, 52, 70);
const ACCENT: Color32 = Color32::from_rgb(64, 156, 255);
const ACCENT_DIM: Color32 = Color32::from_rgb(30, 64, 110);
const OK: Color32 = Color32::from_rgb(60, 207, 142);
const WARN: Color32 = Color32::from_rgb(255, 184, 77);
const BAD: Color32 = Color32::from_rgb(255, 93, 108);
const TEXT: Color32 = Color32::from_rgb(230, 235, 245);
const MUTED: Color32 = Color32::from_rgb(138, 148, 168);

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModeKind {
    Duplicate,
    Extend,
}

struct Shot {
    path: PathBuf,
    frames: u32,
    requested: bool,
    done: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

pub struct App {
    shot: Option<Shot>,
    desktop: Desktop,
    monitors: Vec<Monitor>,
    sys: Option<SysInfo>,
    tx: Sender<Msg>,
    rx: Rx<Msg>,
    scanning_net: bool,
    scanning_p2p: bool,
    scanning_ports: bool,
    last_scan: Option<Instant>,
    p2p_error: Option<String>,
    net: Vec<Receiver>,
    ported: Vec<Receiver>,
    firewall_busy: bool,
    virt_busy: bool,
    p2p: Vec<Receiver>,
    manual: Vec<Receiver>,
    manual_addr: String,
    manual_error: Option<String>,
    selected: Option<String>,
    mode: ModeKind,
    mirror_src: String,
    side: Side,
    next_to: String,
    max_res: MaxRes,
    allow60: bool,
    audio: bool,
    cast: Option<cast::Handle>,
    cast_rx: Option<Rx<CastEvent>>,
    cast_name: String,
    stage: Option<Stage>,
    live: Option<Live>,
    last_error: Option<String>,
    log: Vec<(String, String)>,
    show_log: bool,
    started_at: Instant,
    windows: Vec<crate::x11win::Win>,
    windows_at: Option<Instant>,
    window_pick: Option<u32>,
}


impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, screenshot: Option<PathBuf>) -> Self {
        style(&cc.egui_ctx);
        let desktop = display::detect();
        let monitors = display::monitors(&desktop);
        let primary = monitors.iter().find(|m| m.primary).or(monitors.first()).map(|m| m.name.clone()).unwrap_or_default();
        let rightmost = monitors.iter().max_by_key(|m| m.x + m.w as i32).map(|m| m.name.clone()).unwrap_or_default();
        let (tx, rx) = channel();
        scan::system_check(desktop.clone(), tx.clone(), cc.egui_ctx.clone());
        let mut app = Self {
            shot: screenshot.map(|path| Shot { path, frames: 0, requested: false, done: Default::default() }),
            desktop,
            monitors,
            sys: None,
            tx,
            rx,
            scanning_net: false,
            scanning_p2p: false,
            scanning_ports: false,
            last_scan: None,
            p2p_error: None,
            net: Vec::new(),
            ported: Vec::new(),
            firewall_busy: false,
            virt_busy: false,
            p2p: Vec::new(),
            manual: Vec::new(),
            manual_addr: String::new(),
            manual_error: None,
            selected: None,
            mode: ModeKind::Extend,
            mirror_src: primary,
            side: Side::Right,
            next_to: rightmost,
            max_res: MaxRes::Auto,
            allow60: false,
            audio: true,
            cast: None,
            cast_rx: None,
            cast_name: String::new(),
            stage: None,
            live: None,
            last_error: None,
            log: Vec::new(),
            show_log: false,
            started_at: Instant::now(),
            windows: Vec::new(),
            windows_at: None,
            window_pick: None,
        };
        app.push_log(format!("Desktop: {}", app.desktop.label()));
        for m in app.monitors.clone() {
            app.push_log(format!("Screen {}: {}×{} at {},{}{}", m.name, m.w, m.h, m.x, m.y, if m.primary { " (main)" } else { "" }));
        }
        // Test aid: LWD_ADD=<address> pre-adds and selects a display; LWD_MODE=duplicate.
        if let Ok(a) = std::env::var("LWD_ADD") {
            if let Ok(r) = scan::manual(&a) {
                app.selected = Some(r.id.clone());
                app.manual.push(r);
            }
        }
        // Picture aid for the README: LWD_DEMO=1 shows two made-up displays
        // instead of searching the real network.
        if std::env::var_os("LWD_DEMO").is_some() {
            for (name, ip, detail) in [
                ("Living Room TV", "192.168.1.40", "Miracast over your network"),
                ("Meeting Room Adapter", "192.168.1.57", "Miracast over your network"),
            ] {
                if let Ok(mut r) = scan::manual(ip) {
                    r.name = name.into();
                    r.via = Via::Network;
                    r.detail = detail.into();
                    if app.selected.is_none() {
                        app.selected = Some(r.id.clone());
                    }
                    app.manual.push(r);
                }
            }
        }
        if std::env::var("LWD_MODE").map(|m| m == "duplicate").unwrap_or(false) {
            app.mode = ModeKind::Duplicate;
        }
        app.rescan(&cc.egui_ctx);
        app
    }

    fn push_log(&mut self, s: String) {
        if self.shot.is_none() {
            crate::util::log_to_file(&s);
        }
        let e = self.started_at.elapsed().as_secs();
        self.log.push((format!("+{:02}:{:02}", e / 60, e % 60), s));
        if self.log.len() > 400 {
            self.log.drain(..100);
        }
    }

    fn rescan(&mut self, ctx: &egui::Context) {
        self.rescan_with(ctx, true);
    }

    fn rescan_with(&mut self, ctx: &egui::Context, sweep: bool) {
        if std::env::var_os("LWD_DEMO").is_some() {
            return;
        }
        if !self.scanning_net {
            self.scanning_net = true;
            self.scanning_ports = sweep;
            scan::scan_network(self.tx.clone(), ctx.clone(), sweep);
        }
        if let Some(dev) = self.sys.as_ref().and_then(|s| s.p2p_device.clone()) {
            if !self.scanning_p2p && self.cast.is_none() {
                self.scanning_p2p = true;
                scan::scan_p2p(dev, self.tx.clone(), ctx.clone());
            }
        }
        self.last_scan = Some(Instant::now());
    }

    fn all_receivers(&self) -> Vec<&Receiver> {
        let mut v: Vec<&Receiver> = Vec::new();
        for r in self.net.iter().chain(self.ported.iter()).chain(self.p2p.iter()).chain(self.manual.iter()) {
            if !v.iter().any(|x| x.id == r.id) {
                v.push(r);
            }
        }
        v
    }

    fn selected_receiver(&self) -> Option<Receiver> {
        let id = self.selected.as_ref()?;
        self.all_receivers().into_iter().find(|r| &r.id == id).cloned()
    }

    fn poll(&mut self, ctx: &egui::Context) {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Sys(s) => {
                    let first = self.sys.is_none();
                    let had_dev = self.sys.as_ref().and_then(|x| x.p2p_device.clone()).is_some();
                    if first {
                        match &s.p2p {
                            P2pStatus::Ready { iface } => self.push_log(format!("Wi-Fi Direct available on {iface}")),
                            P2pStatus::Unsupported { wifi } => {
                                let w = wifi.iter().map(|(i, d)| format!("{i} ({d})")).collect::<Vec<_>>().join(", ");
                                self.push_log(format!(
                                    "Wi-Fi Direct is not offered by this computer's Wi-Fi{}; only displays on your network can be used",
                                    if w.is_empty() { String::new() } else { format!(" [{w}]") }
                                ))
                            }
                            P2pStatus::NoNetworkManager(e) => self.push_log(format!("NetworkManager not reachable: {e}")),
                        }
                    }
                    if let Some(e) = s.encoder {
                        self.push_log(format!("Video encoder: {}", e.label()));
                    }
                    self.sys = Some(s);
                    if !had_dev && self.sys.as_ref().and_then(|x| x.p2p_device.clone()).is_some() {
                        self.rescan(ctx);
                    }
                }
                Msg::NetworkScan(list) => {
                    if !self.scanning_ports {
                        self.scanning_net = false;
                    }
                    if list.len() != self.net.len() {
                        self.push_log(format!("Network announcements: {} display(s)", list.len()));
                    }
                    self.net = list;
                }
                Msg::PortScan(list) => {
                    self.scanning_net = false;
                    self.scanning_ports = false;
                    for r in list {
                        if !self.ported.iter().any(|x| x.id == r.id) {
                            self.push_log(format!("Found {} at {}", r.name, r.address));
                            if self.selected.is_none() && self.cast.is_none() {
                                self.selected = Some(r.id.clone());
                            }
                            self.ported.push(r);
                        }
                    }
                }
                Msg::VirtSetup(r) => {
                    self.virt_busy = false;
                    match &r {
                        Ok(()) => self.push_log("Virtual display support is installed and ready".into()),
                        Err(e) => {
                            self.push_log(format!("Virtual display setup: {e}"));
                            self.last_error = Some(format!("Virtual display setup failed: {e}"));
                        }
                    }
                    if let Some(s) = &mut self.sys {
                        s.extend = r;
                    }
                }
                Msg::Firewall(r) => {
                    self.firewall_busy = false;
                    match r {
                        Ok(m) => {
                            self.push_log(m);
                            if let Some(s) = &mut self.sys {
                                s.firewall.opened = true;
                            }
                        }
                        Err(e) => {
                            self.push_log(format!("Firewall not changed: {e}"));
                            self.last_error = Some(format!("Firewall not changed: {e}"));
                        }
                    }
                }
                Msg::P2pScan(r) => {
                    self.scanning_p2p = false;
                    match r {
                        Ok(l) => {
                            self.p2p_error = None;
                            self.p2p = l;
                        }
                        Err(e) => {
                            self.push_log(format!("Wi-Fi Direct search failed: {e}"));
                            self.p2p_error = Some(e);
                        }
                    }
                }
            }
        }
        let mut ended = false;
        if let Some(rx) = &self.cast_rx {
            let mut evs = Vec::new();
            while let Ok(e) = rx.try_recv() {
                evs.push(e);
            }
            for e in evs {
                match e {
                    CastEvent::Stage(s) => self.stage = Some(s),
                    CastEvent::Log(l) => self.push_log(l),
                    CastEvent::Live(l) => self.live = Some(l),
                    CastEvent::Ended(err) => {
                        if let Some(e) = &err {
                            crate::util::log_to_file(&format!("CAST ENDED WITH ERROR: {e}"));
                        }
                        self.last_error = err.map(|e| format!("Casting stopped: {e}"));
                        ended = true;
                    }
                }
            }
        }
        if ended {
            self.cast = None;
            self.cast_rx = None;
            self.stage = None;
            self.live = None;
            self.monitors = display::monitors(&self.desktop);
        }
        // Gentle automatic refresh while idle.
        if self.cast.is_none() && self.shot.is_none() {
            if let Some(t) = self.last_scan {
                if t.elapsed() > Duration::from_secs(20) {
                    self.rescan_with(ctx, false);
                }
            }
        }
    }

    fn start_cast(&mut self, ctx: &egui::Context, r: Receiver) {
        if self.shot.is_some() {
            return; // test pictures never act
        }
        let Some(enc) = self.sys.as_ref().and_then(|s| s.encoder) else {
            self.last_error = Some("No working H.264 video encoder was found (is ffmpeg installed?)".into());
            return;
        };
        let mode = match self.mode {
            ModeKind::Duplicate => display::Mode::Mirror { source: self.mirror_src.clone() },
            ModeKind::Extend => display::Mode::Extend { side: self.side, next_to: self.next_to.clone() },
        };
        let (tx, rx) = channel();
        let req = cast::Request {
            target: r.target.clone(),
            name: r.name.clone(),
            mode,
            prefs: Prefs { max_res: self.max_res, allow_60fps: self.allow60, audio: self.audio, mice: r.via != Via::WifiDirect, want_4k: self.max_res == MaxRes::P2160 },
            encoder: enc,
            desktop: self.desktop.clone(),
        };
        self.push_log(format!("Starting to cast to {}", r.name));
        self.cast_name = r.name.clone();
        self.last_error = None;
        self.stage = Some(Stage::Connecting);
        self.cast = Some(cast::start(req, tx, ctx.clone()));
        self.cast_rx = Some(rx);
    }

    /// The selected receiver is known (from an earlier cast) to show 4K.
    fn selected_4k(&self) -> bool {
        self.selected_receiver().map(|r| cast::known_4k(&r.name)).unwrap_or(false)
    }

    fn virtual_size(&self) -> (u32, u32) {
        match self.max_res {
            MaxRes::P2160 => (3840, 2160),
            MaxRes::Auto if self.selected_4k() => (3840, 2160),
            MaxRes::Auto | MaxRes::P1080 => (1920, 1080),
            MaxRes::P720 => (1280, 720),
            MaxRes::P480 => (720, 480),
        }
    }
}

fn style(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = PANEL;
    v.window_fill = PANEL;
    v.extreme_bg_color = Color32::from_rgb(11, 14, 20);
    v.faint_bg_color = CARD;
    v.override_text_color = Some(TEXT);
    v.selection.bg_fill = ACCENT_DIM;
    v.selection.stroke = Stroke::new(1.0, ACCENT);
    v.hyperlink_color = ACCENT;
    let r = CornerRadius::same(8);
    for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
        w.corner_radius = r;
    }
    v.widgets.noninteractive.corner_radius = r;
    v.widgets.inactive.weak_bg_fill = CARD_HOVER;
    v.widgets.inactive.bg_fill = Color32::from_rgb(40, 48, 66);
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(60, 70, 92));
    v.widgets.hovered.weak_bg_fill = CARD_HOVER;
    v.widgets.hovered.bg_fill = CARD_HOVER;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
    ctx.set_visuals(v);
    ctx.global_style_mut(|s| {
        s.spacing.item_spacing = Vec2::new(8.0, 8.0);
        s.spacing.button_padding = Vec2::new(12.0, 6.0);
        s.spacing.interact_size.y = 28.0;
        s.text_styles.insert(egui::TextStyle::Body, FontId::proportional(14.5));
        s.text_styles.insert(egui::TextStyle::Button, FontId::proportional(14.5));
        s.text_styles.insert(egui::TextStyle::Small, FontId::proportional(12.0));
        s.text_styles.insert(egui::TextStyle::Heading, FontId::proportional(20.0));
    });
}

// ---- small drawing helpers ------------------------------------------------

fn draw_screen_icon(p: &egui::Painter, c: Pos2, s: f32, col: Color32, waves: bool) {
    let r = Rect::from_center_size(c - Vec2::new(0.0, s * 0.08), Vec2::new(s, s * 0.62));
    p.rect_stroke(r, CornerRadius::same(3), Stroke::new(2.0, col), StrokeKind::Middle);
    let base = r.center_bottom() + Vec2::new(0.0, s * 0.12);
    p.line_segment([r.center_bottom(), base], Stroke::new(2.0, col));
    p.line_segment([base - Vec2::new(s * 0.2, 0.0), base + Vec2::new(s * 0.2, 0.0)], Stroke::new(2.0, col));
    if waves {
        let o = r.center() + Vec2::new(0.0, s * 0.12);
        for i in 1..=3 {
            let rad = s * 0.1 * i as f32;
            let pts: Vec<Pos2> = (0..=12)
                .map(|k| {
                    let a = std::f32::consts::PI * (1.25 + 0.5 * k as f32 / 12.0);
                    o + Vec2::new(a.cos(), a.sin()) * rad
                })
                .collect();
            p.add(egui::Shape::line(pts, Stroke::new(1.6, col)));
        }
    }
}

fn badge(ui: &mut egui::Ui, text: &str, col: Color32) {
    egui::Frame::new()
        .fill(col.gamma_multiply(0.18))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(11.5).color(col));
        });
}

fn card() -> egui::Frame {
    egui::Frame::new().fill(CARD).corner_radius(CornerRadius::same(12)).inner_margin(Margin::same(16)).stroke(Stroke::new(1.0, LINE))
}

fn big_button(ui: &mut egui::Ui, text: &str, fill: Color32, enabled: bool) -> egui::Response {
    let b = egui::Button::new(RichText::new(text).size(16.0).strong().color(Color32::WHITE))
        .fill(if enabled { fill } else { fill.gamma_multiply(0.35) })
        .corner_radius(CornerRadius::same(10))
        .min_size(Vec2::new(ui.available_width(), 44.0));
    ui.add_enabled(enabled, b)
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll(&ctx);
        ctx.request_repaint_after(Duration::from_millis(if self.cast.is_some() { 250 } else { 500 }));

        egui::Panel::top("top")
            .frame(egui::Frame::new().fill(BG).inner_margin(Margin::symmetric(20, 14)))
            .show(ui, |ui| self.top_bar(ui));
        egui::Panel::bottom("bottom")
            .frame(egui::Frame::new().fill(BG).inner_margin(Margin::symmetric(20, 10)))
            .show(ui, |ui| self.bottom_bar(ui));
        egui::Panel::left("devices")
            .exact_size(360.0)
            .resizable(false)
            .frame(egui::Frame::new().fill(PANEL).inner_margin(Margin::same(16)).stroke(Stroke::new(1.0, LINE)))
            .show(ui, |ui| self.device_list(ui));
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BG).inner_margin(Margin::same(20)))
            .show(ui, |ui| {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| self.main_area(ui));
            });

        self.screenshot_step(&ctx);
    }

    fn on_exit(&mut self) {
        if let Some(mut c) = self.cast.take() {
            c.stop_and_wait(Duration::from_secs(6));
        }
    }
}

impl App {
    fn screenshot_step(&mut self, ctx: &egui::Context) {
        let Some(shot) = &mut self.shot else { return };
        ctx.request_repaint();
        shot.frames += 1;
        let wait: u32 = std::env::var("LWD_SHOT_FRAMES").ok().and_then(|v| v.parse().ok()).unwrap_or(120);
        if shot.frames >= wait && !shot.requested {
            shot.requested = true;
            let path = shot.path.clone();
            let done = shot.done.clone();
            let c2 = ctx.clone();
            ctx.request_screenshot(move |img| {
                let [w, h] = img.size;
                let mut buf = Vec::with_capacity(w * h * 4);
                for p in &img.pixels {
                    buf.extend_from_slice(&p.to_array());
                }
                if let Some(dir) = path.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                match image::save_buffer(&path, &buf, w as u32, h as u32, image::ColorType::Rgba8) {
                    Ok(()) => eprintln!("saved screenshot to {}", path.display()),
                    Err(e) => eprintln!("could not save screenshot: {e}"),
                }
                done.store(true, std::sync::atomic::Ordering::Relaxed);
                c2.request_repaint();
            });
        }
        if shot.done.load(std::sync::atomic::Ordering::Relaxed) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if shot.frames > wait + 480 {
            eprintln!("screenshot was not delivered in time");
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(Vec2::new(40.0, 40.0), Sense::hover());
            ui.painter().rect_filled(r, CornerRadius::same(10), ACCENT_DIM);
            draw_screen_icon(ui.painter(), r.center(), 24.0, ACCENT, true);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(RichText::new("Outcast").size(20.0).strong());
                ui.label(RichText::new("Cast your Linux desktop to Miracast TVs, adapters and PCs").size(12.5).color(MUTED));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let busy = self.scanning_net || self.scanning_p2p;
                let b = egui::Button::new(RichText::new(if busy { "Searching…" } else { "⟳  Search again" }).size(14.0));
                if ui.add_enabled(!busy, b).clicked() {
                    let ctx = ui.ctx().clone();
                    self.rescan(&ctx);
                }
                let t = if self.show_log { "Hide activity" } else { "Activity" };
                if ui.add(egui::Button::new(RichText::new(t).size(14.0)).selected(self.show_log)).clicked() {
                    self.show_log = !self.show_log;
                }
                if busy {
                    ui.add(egui::Spinner::new().size(18.0).color(ACCENT));
                }
            });
        });
    }

    fn bottom_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            let chip = |ui: &mut egui::Ui, label: &str, value: String, col: Color32| {
                egui::Frame::new()
                    .fill(CARD)
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(10, 5))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                            ui.painter().circle_filled(r.center(), 4.0, col);
                            ui.label(RichText::new(label).size(12.0).color(MUTED));
                            ui.label(RichText::new(value).size(12.0));
                        });
                    });
            };
            let dcol = match self.desktop {
                Desktop::Unknown => BAD,
                _ => OK,
            };
            chip(ui, "Desktop", self.desktop.label(), dcol);
            chip(ui, "Screens", self.monitors.len().to_string(), if self.monitors.is_empty() { WARN } else { OK });
            match &self.sys {
                None => chip(ui, "Checking this computer", "…".into(), MUTED),
                Some(s) => {
                    match (s.encoder, s.ffmpeg) {
                        (Some(e), _) => chip(ui, "Encoder", e.label().into(), OK),
                        (None, true) => chip(ui, "Encoder", "testing…".into(), MUTED),
                        (None, false) => chip(ui, "Encoder", "ffmpeg missing".into(), BAD),
                    }
                    match &s.p2p {
                        P2pStatus::Ready { iface } => chip(ui, "Wi-Fi Direct", format!("ready ({iface})"), OK),
                        P2pStatus::Unsupported { .. } => chip(ui, "Wi-Fi Direct", "not supported by this Wi-Fi card".into(), WARN),
                        P2pStatus::NoNetworkManager(_) => chip(ui, "Wi-Fi Direct", "NetworkManager not found".into(), WARN),
                    }
                    chip(ui, "Network search", format!("{} connection(s)", s.interfaces.len()), if s.interfaces.is_empty() { BAD } else { OK });
                }
            }
        });
        if self.show_log {
            ui.add_space(6.0);
            egui::Frame::new().fill(Color32::from_rgb(10, 13, 19)).corner_radius(CornerRadius::same(8)).inner_margin(Margin::same(10)).show(
                ui,
                |ui| {
                    ui.label(RichText::new(format!("Also saved to {}", crate::util::log_path().display())).size(11.0).color(MUTED));
                    egui::ScrollArea::vertical().max_height(150.0).stick_to_bottom(true).auto_shrink([false, true]).show(ui, |ui| {
                        for (t, l) in &self.log {
                            ui.label(RichText::new(format!("{t}  {l}")).monospace().size(11.5).color(MUTED));
                        }
                    });
                },
            );
        }
    }

    fn device_list(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Available displays").size(16.0).strong());
        ui.label(RichText::new("Pick the TV, adapter or PC to show your screen on.").size(12.5).color(MUTED));
        ui.add_space(6.0);
        let list: Vec<Receiver> = self.all_receivers().into_iter().cloned().collect();
        let casting = self.cast.is_some();
        let bottom_h = 118.0;
        let h = (ui.available_height() - bottom_h).max(120.0);
        egui::ScrollArea::vertical().max_height(h).auto_shrink([false, false]).show(ui, |ui| {
            if list.is_empty() {
                self.empty_state(ui);
            }
            for r in &list {
                let selected = self.selected.as_deref() == Some(r.id.as_str());
                let resp = egui::Frame::new()
                    .fill(if selected { ACCENT_DIM } else { CARD })
                    .stroke(Stroke::new(if selected { 1.5 } else { 1.0 }, if selected { ACCENT } else { LINE }))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let (ir, _) = ui.allocate_exact_size(Vec2::new(40.0, 40.0), Sense::hover());
                            ui.painter().rect_filled(ir, CornerRadius::same(8), if selected { ACCENT.gamma_multiply(0.25) } else { LINE });
                            draw_screen_icon(ui.painter(), ir.center(), 24.0, if selected { Color32::WHITE } else { ACCENT }, r.via == Via::WifiDirect);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 3.0;
                                ui.label(RichText::new(&r.name).size(15.0).strong());
                                ui.label(RichText::new(&r.address).size(12.0).color(MUTED));
                                ui.horizontal(|ui| {
                                    let (t, c) = match r.via {
                                        Via::Network => ("Network", OK),
                                        Via::WifiDirect => ("Wi-Fi Direct", ACCENT),
                                        Via::Manual => ("Added by you", WARN),
                                    };
                                    badge(ui, t, c);
                                    if let Some(s) = r.strength {
                                        badge(ui, &format!("signal {s}%"), MUTED);
                                    }
                                    if casting && self.cast_name == r.name {
                                        badge(ui, "casting", OK);
                                    }
                                });
                            });
                        });
                    })
                    .response;
                let resp = resp.interact(Sense::click());
                if resp.clicked() && !casting {
                    self.selected = Some(r.id.clone());
                }
                if resp.hovered() && !casting {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                ui.add_space(2.0);
            }
        });

        // Add by address.
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            if let Some(e) = &self.manual_error {
                ui.label(RichText::new(e).size(12.0).color(BAD));
            }
            ui.horizontal(|ui| {
                let te = egui::TextEdit::singleline(&mut self.manual_addr).hint_text("e.g. 192.168.1.40").desired_width(220.0);
                let r = ui.add(te);
                let go = ui.add_enabled(!self.manual_addr.trim().is_empty(), egui::Button::new("Add"));
                if go.clicked() || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))) {
                    match scan::manual(&self.manual_addr) {
                        Ok(rcv) => {
                            self.manual_error = None;
                            self.selected = Some(rcv.id.clone());
                            self.push_log(format!("Added display {} by address", rcv.address));
                            self.manual.retain(|m| m.id != rcv.id);
                            self.manual.push(rcv);
                            self.manual_addr.clear();
                        }
                        Err(e) => self.manual_error = Some(e),
                    }
                }
            });
            ui.label(RichText::new("Not listed? Add a network display by its address").size(12.0).color(MUTED));
            ui.separator();
        });
    }

    fn empty_state(&mut self, ui: &mut egui::Ui) {
        ui.add_space(18.0);
        ui.vertical_centered(|ui| {
            let (r, _) = ui.allocate_exact_size(Vec2::new(90.0, 70.0), Sense::hover());
            let t = ui.input(|i| i.time) as f32;
            let p = ui.painter();
            draw_screen_icon(p, r.center(), 54.0, MUTED, false);
            if self.scanning_net || self.scanning_p2p {
                let c = r.center() - Vec2::new(0.0, 4.0);
                let rad = 10.0 + (t * 30.0) % 30.0;
                p.circle_stroke(c, rad, Stroke::new(1.5, ACCENT.gamma_multiply(1.0 - (rad - 10.0) / 30.0)));
            }
            ui.add_space(4.0);
            let searching = self.scanning_net || self.scanning_p2p;
            ui.label(RichText::new(if searching { "Looking for displays…" } else { "No displays found yet" }).size(15.0).strong());
        });
        ui.add_space(8.0);
        for tip in [
            "Turn on the TV, adapter or PC and open its screen-mirroring / “Project to this PC” screen.",
            "Displays that support Miracast over your home network appear here automatically.",
            "Wi-Fi Direct displays need a Wi-Fi card that supports Wi-Fi Direct.",
        ] {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("•").color(ACCENT));
                ui.label(RichText::new(tip).size(12.5).color(MUTED));
            });
        }
    }

    fn main_area(&mut self, ui: &mut egui::Ui) {
        if let Some(sys) = &self.sys {
            if !sys.missing.is_empty() {
                egui::Frame::new().fill(BAD.gamma_multiply(0.15)).corner_radius(CornerRadius::same(10)).inner_margin(Margin::same(12)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new(format!("Missing on this computer: {}", sys.missing.join(", "))).color(BAD));
                });
                ui.add_space(8.0);
            }
            if let (Some(l), None) = (&sys.leftover, &self.cast) {
                let l = l.clone();
                let mut clean = false;
                egui::Frame::new().fill(WARN.gamma_multiply(0.15)).corner_radius(CornerRadius::same(10)).inner_margin(Margin::same(12)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("A virtual screen ({l}) was left behind by an earlier session.")).color(WARN));
                        if ui.button("Remove it").clicked() {
                            clean = true;
                        }
                    });
                });
                if clean && self.shot.is_none() {
                    display::clean_leftover();
                    self.push_log(format!("Removed leftover virtual screen {l}"));
                    if let Some(s) = &mut self.sys {
                        s.leftover = None;
                    }
                    self.monitors = display::monitors(&self.desktop);
                }
                ui.add_space(8.0);
            }
        }
        if let Some(fw) = self.sys.as_ref().map(|s| s.firewall.clone()) {
            if let (Some(kind), false) = (fw.kind, fw.opened) {
                let mut click = false;
                egui::Frame::new().fill(WARN.gamma_multiply(0.15)).corner_radius(CornerRadius::same(10)).inner_margin(Margin::same(12)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.set_max_width(ui.available_width() - 270.0);
                            ui.label(RichText::new("This computer's firewall may block the display").strong().color(WARN));
                            ui.label(
                                RichText::new(format!(
                                    "Network displays connect back to this computer to start the picture. The firewall ({}) blocks incoming connections; allow Miracast for your home network once (asks for your password).",
                                    kind.label()
                                ))
                                .size(12.5)
                                .color(MUTED),
                            );
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let t = if self.firewall_busy { "Waiting for password…" } else { "Allow Miracast through the firewall" };
                            if ui.add_enabled(!self.firewall_busy, egui::Button::new(t)).clicked() {
                                click = true;
                            }
                        });
                    });
                });
                if click && self.shot.is_none() {
                    self.firewall_busy = true;
                    self.push_log("Asking for permission to open the firewall for Miracast…".into());
                    scan::open_firewall(kind, self.tx.clone(), ui.ctx().clone());
                }
                ui.add_space(8.0);
            }
        }
        if let Some(e) = self.last_error.clone() {
            egui::Frame::new().fill(BAD.gamma_multiply(0.15)).corner_radius(CornerRadius::same(10)).inner_margin(Margin::same(12)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new(e.clone()).color(BAD));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("✕").clicked() {
                            self.last_error = None;
                        }
                    });
                });
            });
            ui.add_space(8.0);
        }

        if self.cast.is_some() {
            self.casting_view(ui);
            return;
        }
        let Some(r) = self.selected_receiver() else {
            self.welcome(ui);
            return;
        };
        self.setup_view(ui, r);
    }

    fn welcome(&mut self, ui: &mut egui::Ui) {
        card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Project your screen").size(22.0).strong());
            ui.add_space(4.0);
            ui.label(RichText::new("Choose a display on the left. You can then either duplicate one of your screens on it, or use it as an extra screen that extends your desktop.").color(MUTED));
            ui.add_space(14.0);
            let steps = [
                ("1", "Pick a display", "Found on your network or over Wi-Fi Direct"),
                ("2", "Duplicate or extend", "A virtual screen is added to your desktop"),
                ("3", "Cast", "Stop at any time and the screen is removed"),
            ];
            let gap = 10.0;
            let (row, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 74.0), Sense::hover());
            let bw = (row.width() - gap * 2.0) / 3.0;
            let p = ui.painter();
            for (i, (n, t, d)) in steps.iter().enumerate() {
                let r = Rect::from_min_size(row.min + Vec2::new(i as f32 * (bw + gap), 0.0), Vec2::new(bw, row.height()));
                p.rect_filled(r, CornerRadius::same(10), PANEL);
                let c = r.min + Vec2::new(26.0, 26.0);
                p.circle_filled(c, 13.0, ACCENT_DIM);
                p.text(c, Align2::CENTER_CENTER, *n, FontId::proportional(14.0), ACCENT);
                p.text(r.min + Vec2::new(50.0, 18.0), Align2::LEFT_CENTER, *t, FontId::proportional(14.5), TEXT);
                let g = p.layout(d.to_string(), FontId::proportional(12.0), MUTED, bw - 62.0);
                p.galley(r.min + Vec2::new(50.0, 32.0), g, MUTED);
            }
        });
        ui.add_space(12.0);
        card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Your screens now").strong());
            ui.add_space(6.0);
            let m = self.monitors.clone();
            layout_preview(ui, &m, None, None, 170.0);
        });
    }

    fn setup_view(&mut self, ui: &mut egui::Ui, r: Receiver) {
        let extend_err = self.sys.as_ref().and_then(|s| s.extend.clone().err());
        let ready = self.sys.as_ref().map(|s| s.encoder.is_some()).unwrap_or(false)
            && !matches!(self.desktop, Desktop::Unknown)
            && !(self.mode == ModeKind::Extend && extend_err.is_some());
        let mut start = false;
        card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (ir, _) = ui.allocate_exact_size(Vec2::new(54.0, 54.0), Sense::hover());
                ui.painter().rect_filled(ir, CornerRadius::same(12), ACCENT_DIM);
                draw_screen_icon(ui.painter(), ir.center(), 32.0, ACCENT, r.via == Via::WifiDirect);
                ui.vertical(|ui| {
                    ui.set_max_width((ui.available_width() - 210.0).max(120.0));
                    ui.spacing_mut().item_spacing.y = 3.0;
                    ui.add(egui::Label::new(RichText::new(format!("Project to {}", r.name)).size(20.0).strong()).truncate());
                    ui.add(egui::Label::new(RichText::new(format!("{} · {}", r.detail, r.address)).color(MUTED).size(12.5)).truncate());
                    if self.mode == ModeKind::Extend && extend_err.is_some() {
                        ui.label(RichText::new("Extend needs a one-time setup (see below), or choose Duplicate").size(12.0).color(WARN));
                    } else if !ready {
                        ui.label(RichText::new("Checking this computer…").size(12.0).color(WARN));
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let label = match self.mode {
                        ModeKind::Duplicate => "▶  Start casting",
                        ModeKind::Extend => "▶  Start casting",
                    };
                    let b = egui::Button::new(RichText::new(label).size(16.0).strong().color(Color32::WHITE))
                        .fill(if ready { ACCENT } else { ACCENT.gamma_multiply(0.35) })
                        .corner_radius(CornerRadius::same(10))
                        .min_size(Vec2::new(190.0, 46.0));
                    if ui.add_enabled(ready, b).clicked() {
                        start = true;
                    }
                });
            });
        });
        if start {
            let ctx = ui.ctx().clone();
            self.start_cast(&ctx, r.clone());
            return;
        }
        ui.add_space(12.0);

        card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("How should the new screen be used?").size(15.0).strong());
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let w = (ui.available_width() - 10.0) / 2.0;
                for (k, title, sub) in [
                    (ModeKind::Duplicate, "Duplicate", "Show the same picture as one of your screens"),
                    (ModeKind::Extend, "Extend", "Add it as an extra screen next to your others"),
                ] {
                    let sel = self.mode == k;
                    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 96.0), Sense::click());
                    let p = ui.painter();
                    p.rect_filled(rect, CornerRadius::same(10), if sel { ACCENT_DIM } else if resp.hovered() { CARD_HOVER } else { PANEL });
                    p.rect_stroke(rect, CornerRadius::same(10), Stroke::new(if sel { 2.0 } else { 1.0 }, if sel { ACCENT } else { LINE }), StrokeKind::Inside);
                    // Icon
                    let ic = Rect::from_min_size(rect.min + Vec2::new(14.0, 22.0), Vec2::new(70.0, 50.0));
                    let col = if sel { Color32::WHITE } else { ACCENT };
                    match k {
                        ModeKind::Duplicate => {
                            let a = Rect::from_min_size(ic.min, Vec2::new(44.0, 30.0));
                            let b = a.translate(Vec2::new(20.0, 14.0));
                            p.rect_filled(b, CornerRadius::same(3), PANEL);
                            p.rect_stroke(a, CornerRadius::same(3), Stroke::new(1.8, col.gamma_multiply(0.6)), StrokeKind::Middle);
                            p.rect_stroke(b, CornerRadius::same(3), Stroke::new(1.8, col), StrokeKind::Middle);
                            p.text(b.center(), Align2::CENTER_CENTER, "1", FontId::proportional(13.0), col);
                        }
                        ModeKind::Extend => {
                            let a = Rect::from_min_size(ic.min + Vec2::new(0.0, 10.0), Vec2::new(32.0, 24.0));
                            let b = a.translate(Vec2::new(36.0, 0.0));
                            p.rect_stroke(a, CornerRadius::same(3), Stroke::new(1.8, col.gamma_multiply(0.6)), StrokeKind::Middle);
                            p.rect_stroke(b, CornerRadius::same(3), Stroke::new(1.8, col), StrokeKind::Middle);
                            p.text(a.center(), Align2::CENTER_CENTER, "1", FontId::proportional(13.0), col.gamma_multiply(0.7));
                            p.text(b.center(), Align2::CENTER_CENTER, "2", FontId::proportional(13.0), col);
                        }
                    }
                    p.text(rect.min + Vec2::new(98.0, 26.0), Align2::LEFT_CENTER, title, FontId::proportional(16.0), TEXT);
                    let galley = p.layout(sub.to_string(), FontId::proportional(12.5), MUTED, rect.width() - 112.0);
                    p.galley(rect.min + Vec2::new(98.0, 40.0), galley, MUTED);
                    if resp.clicked() {
                        self.mode = k;
                    }
                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                }
            });
            ui.add_space(10.0);
            if let (ModeKind::Extend, Some(why)) = (self.mode, extend_err.clone()) {
                let mut go = false;
                egui::Frame::new().fill(WARN.gamma_multiply(0.12)).corner_radius(CornerRadius::same(10)).inner_margin(Margin::same(12)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("Extend needs virtual display support").strong().color(WARN));
                    ui.label(
                        RichText::new(format!(
                            "Your graphics driver cannot add a screen by itself ({why}). A one-time setup installs the small “evdi” virtual display driver (the same one DisplayLink docks use). The new screen then works like a real monitor and appears in your display settings. It asks for your password and may take a few minutes. If it still doesn't appear afterwards, log out and back in once."
                        ))
                        .size(12.5)
                        .color(MUTED),
                    );
                    ui.add_space(4.0);
                    let t = if self.virt_busy { "Setting up… (this can take a few minutes)" } else { "Set up virtual displays" };
                    if ui.add_enabled(!self.virt_busy, egui::Button::new(t)).clicked() {
                        go = true;
                    }
                });
                if go && self.shot.is_none() {
                    self.virt_busy = true;
                    self.push_log("Installing virtual display support (evdi)…".into());
                    scan::setup_virtual_displays(self.desktop.clone(), self.tx.clone(), ui.ctx().clone());
                }
                ui.add_space(8.0);
            }
            let names: Vec<String> = self.monitors.iter().map(|m| m.name.clone()).collect();
            egui::Grid::new("opts").num_columns(2).spacing([14.0, 10.0]).show(ui, |ui| {
                match self.mode {
                    ModeKind::Duplicate => {
                        ui.label(RichText::new("Screen to duplicate").color(MUTED));
                        egui::ComboBox::from_id_salt("mirror_src").selected_text(&self.mirror_src).width(220.0).show_ui(ui, |ui| {
                            for n in &names {
                                ui.selectable_value(&mut self.mirror_src, n.clone(), n);
                            }
                        });
                        ui.end_row();
                    }
                    ModeKind::Extend => {
                        ui.label(RichText::new("Place the new screen").color(MUTED));
                        ui.horizontal(|ui| {
                            egui::ComboBox::from_id_salt("side").selected_text(self.side.label()).width(150.0).show_ui(ui, |ui| {
                                for s in [Side::Right, Side::Left, Side::Above, Side::Below] {
                                    ui.selectable_value(&mut self.side, s, s.label());
                                }
                            });
                            egui::ComboBox::from_id_salt("next_to").selected_text(&self.next_to).width(140.0).show_ui(ui, |ui| {
                                for n in &names {
                                    ui.selectable_value(&mut self.next_to, n.clone(), n);
                                }
                            });
                        });
                        ui.end_row();
                    }
                }
                ui.label(RichText::new("Picture size").color(MUTED));
                let lbl = |m: MaxRes| match m {
                    MaxRes::Auto => "Best the display supports",
                    MaxRes::P2160 => "4K (3840×2160, 30 fps)",
                    MaxRes::P1080 => "Full HD (1080p)",
                    MaxRes::P720 => "HD (720p)",
                    MaxRes::P480 => "Small (480p)",
                };
                egui::ComboBox::from_id_salt("res").selected_text(lbl(self.max_res)).width(220.0).show_ui(ui, |ui| {
                    for m in [MaxRes::Auto, MaxRes::P2160, MaxRes::P1080, MaxRes::P720, MaxRes::P480] {
                        ui.selectable_value(&mut self.max_res, m, lbl(m));
                    }
                });
                ui.end_row();
                ui.label(RichText::new("Options").color(MUTED));
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.audio, "Play computer sound on the display");
                    ui.checkbox(&mut self.allow60, "Smooth motion (60 fps)");
                });
                ui.end_row();
            });
            ui.add_space(8.0);
            let m = self.monitors.clone();
            let (vw, vh) = self.virtual_size();
            match self.mode {
                ModeKind::Extend => layout_preview(ui, &m, Some((self.side, self.next_to.clone(), vw, vh)), None, 120.0),
                ModeKind::Duplicate => layout_preview(ui, &m, None, Some(self.mirror_src.clone()), 120.0),
            }
        });
        ui.add_space(12.0);
    }

    fn casting_view(&mut self, ui: &mut egui::Ui) {
        let stage = self.stage.unwrap_or(Stage::Connecting);
        card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (ir, _) = ui.allocate_exact_size(Vec2::new(54.0, 54.0), Sense::hover());
                let streaming = stage == Stage::Streaming;
                ui.painter().rect_filled(ir, CornerRadius::same(12), if streaming { OK.gamma_multiply(0.25) } else { ACCENT_DIM });
                draw_screen_icon(ui.painter(), ir.center(), 32.0, if streaming { OK } else { ACCENT }, true);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    let title = if streaming { format!("Casting to {}", self.cast_name) } else { format!("Connecting to {}", self.cast_name) };
                    ui.label(RichText::new(title).size(20.0).strong());
                    ui.label(RichText::new(stage.label()).color(if streaming { OK } else { MUTED }));
                });
            });
            ui.add_space(12.0);
            // Progress steps.
            let steps = [Stage::CreatingDisplay, Stage::Connecting, Stage::Waiting, Stage::Negotiating, Stage::Streaming];
            let names = ["Add screen", "Connect", "Answer", "Agree", "Cast"];
            let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 52.0), Sense::hover());
            let p = ui.painter();
            let n = steps.len() as f32;
            let xs: Vec<f32> = (0..steps.len()).map(|i| rect.left() + 20.0 + (rect.width() - 40.0) * i as f32 / (n - 1.0)).collect();
            let y = rect.top() + 14.0;
            p.line_segment([Pos2::new(xs[0], y), Pos2::new(xs[4], y)], Stroke::new(2.0, LINE));
            let t = ui.input(|i| i.time) as f32;
            for (i, s) in steps.iter().enumerate() {
                let c = Pos2::new(xs[i], y);
                let done = stage > *s || (stage == Stage::Streaming && *s == Stage::Streaming);
                let cur = stage == *s && !done;
                if i > 0 && (done || cur) {
                    p.line_segment([Pos2::new(xs[i - 1], y), c], Stroke::new(2.0, OK));
                }
                if done {
                    p.circle_filled(c, 10.0, OK);
                    p.text(c, Align2::CENTER_CENTER, "✔", FontId::proportional(11.0), BG);
                } else if cur {
                    p.circle_filled(c, 10.0, ACCENT_DIM);
                    let a = t * 4.0;
                    let pts: Vec<Pos2> = (0..=10).map(|k| {
                        let ang = a + k as f32 * 0.4;
                        c + Vec2::new(ang.cos(), ang.sin()) * 10.0
                    }).collect();
                    p.add(egui::Shape::line(pts, Stroke::new(2.5, ACCENT)));
                } else {
                    p.circle_stroke(c, 9.0, Stroke::new(2.0, LINE));
                }
                p.text(Pos2::new(c.x, y + 26.0), Align2::CENTER_CENTER, names[i], FontId::proportional(12.0), if done || cur { TEXT } else { MUTED });
            }
        });
        ui.add_space(12.0);
        if let Some(l) = self.live.clone() {
            card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::Grid::new("live").num_columns(4).spacing([24.0, 10.0]).show(ui, |ui| {
                    let kv = |ui: &mut egui::Ui, k: &str, v: String| {
                        ui.label(RichText::new(k).color(MUTED));
                        ui.label(RichText::new(v).strong());
                    };
                    kv(ui, "Picture", l.resolution.clone());
                    kv(ui, "Virtual screen", l.screen.clone());
                    ui.end_row();
                    kv(ui, "Data rate", format!("{:.1} Mbit/s", l.kbps as f32 / 1000.0));
                    let s = l.started.elapsed().as_secs();
                    kv(ui, "Time", format!("{:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60));
                    ui.end_row();
                    kv(ui, "Encoder", l.encoder.clone());
                    kv(ui, "Sound", if l.audio { "on".into() } else { "off".into() });
                    ui.end_row();
                });
                if l.paused {
                    ui.label(RichText::new("The display has paused the picture.").color(WARN));
                }
            });
            ui.add_space(12.0);
            if let Some(area) = l.area {
                self.window_mover(ui, area);
                ui.add_space(12.0);
            }
        } else {
            card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("If the display asks whether to allow this computer, accept it there. Every step is listed under “Activity” at the top.").color(MUTED));
                for (_, l) in self.log.iter().rev().take(4).collect::<Vec<_>>().into_iter().rev() {
                    ui.label(RichText::new(l).monospace().size(11.5).color(MUTED));
                }
            });
            ui.add_space(12.0);
        }
        let stopping = stage == Stage::Stopping;
        let text = if stopping { "Stopping…" } else { "Stop casting and remove the screen" };
        if big_button(ui, text, BAD, !stopping).clicked() {
            if let Some(c) = &self.cast {
                c.request_stop();
                self.stage = Some(Stage::Stopping);
                self.push_log("Stopping…".into());
            }
        }
    }
}

impl App {
    fn window_mover(&mut self, ui: &mut egui::Ui, area: (i32, i32, u32, u32)) {
        if self.windows_at.map(|t| t.elapsed() > Duration::from_secs(3)).unwrap_or(true) {
            self.windows = crate::x11win::list().into_iter().filter(|w| w.title != "Outcast").collect();
            self.windows_at = Some(Instant::now());
        }
        let on_screen = |w: &crate::x11win::Win| {
            let cx = w.x + w.w as i32 / 2;
            let cy = w.y + w.h as i32 / 2;
            cx >= area.0 && cx < area.0 + area.2 as i32 && cy >= area.1 && cy < area.1 + area.3 as i32
        };
        card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Put a window on the wireless screen").size(15.0).strong());
            ui.label(
                RichText::new("You can drag windows there, or send one directly. Windows still there when you stop are brought back automatically.")
                    .size(12.5)
                    .color(MUTED),
            );
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let sel = self.window_pick.and_then(|id| self.windows.iter().find(|w| w.id == id)).map(|w| w.title.clone()).unwrap_or_else(|| "Choose a window…".into());
                let mut short = sel.chars().take(48).collect::<String>();
                if sel.chars().count() > 48 {
                    short.push('…');
                }
                egui::ComboBox::from_id_salt("winpick").selected_text(short).width(ui.available_width() - 150.0).show_ui(ui, |ui| {
                    for w in &self.windows {
                        let mut t: String = w.title.chars().take(70).collect();
                        if on_screen(w) {
                            t.push_str("   (on the wireless screen)");
                        }
                        ui.selectable_value(&mut self.window_pick, Some(w.id), t);
                    }
                });
                if ui.add_enabled(self.window_pick.is_some(), egui::Button::new("Send it there")).clicked() {
                    if let Some(id) = self.window_pick {
                        let ok = crate::x11win::move_to(id, area);
                        let title = self.windows.iter().find(|w| w.id == id).map(|w| w.title.clone()).unwrap_or_default();
                        self.push_log(if ok { format!("Moved “{title}” to the wireless screen") } else { "Could not move that window".into() });
                        self.windows_at = None;
                    }
                }
            });
        });
    }
}

/// Draw the screens to scale, with the planned virtual screen (extend) or
/// highlighted source (duplicate).
fn layout_preview(ui: &mut egui::Ui, mons: &[Monitor], extend: Option<(Side, String, u32, u32)>, mirror: Option<String>, height: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(10), Color32::from_rgb(11, 14, 20));
    if mons.is_empty() {
        p.text(rect.center(), Align2::CENTER_CENTER, "No screen information", FontId::proportional(13.0), MUTED);
        return;
    }
    let mut boxes: Vec<(String, f32, f32, f32, f32, bool)> =
        mons.iter().map(|m| (m.name.clone(), m.x as f32, m.y as f32, m.w as f32, m.h as f32, false)).collect();
    if let Some((side, next, w, h)) = &extend {
        let r = mons.iter().find(|m| &m.name == next).or(mons.first()).unwrap();
        let (w, h) = (*w as f32, *h as f32);
        let (x, y) = match side {
            Side::Right => (r.x as f32 + r.w as f32, r.y as f32),
            Side::Left => (r.x as f32 - w, r.y as f32),
            Side::Above => (r.x as f32, r.y as f32 - h),
            Side::Below => (r.x as f32, r.y as f32 + r.h as f32),
        };
        // Avoid drawing on top of another screen: push further out if needed.
        let mut x = x;
        let mut y = y;
        for _ in 0..4 {
            let hit = boxes.iter().find(|b| !b.5 && x < b.1 + b.3 && x + w > b.1 && y < b.2 + b.4 && y + h > b.2).cloned();
            match (hit, side) {
                (Some(b), Side::Right) => x = b.1 + b.3,
                (Some(b), Side::Left) => x = b.1 - w,
                (Some(b), Side::Above) => y = b.2 - h,
                (Some(b), Side::Below) => y = b.2 + b.4,
                (None, _) => break,
            }
        }
        boxes.push(("New screen".into(), x, y, w, h, true));
    }
    let minx = boxes.iter().map(|b| b.1).fold(f32::MAX, f32::min);
    let miny = boxes.iter().map(|b| b.2).fold(f32::MAX, f32::min);
    let maxx = boxes.iter().map(|b| b.1 + b.3).fold(f32::MIN, f32::max);
    let maxy = boxes.iter().map(|b| b.2 + b.4).fold(f32::MIN, f32::max);
    let inner = rect.shrink(16.0);
    let s = (inner.width() / (maxx - minx)).min(inner.height() / (maxy - miny));
    let off = inner.center() - Vec2::new((maxx - minx) * s / 2.0, (maxy - miny) * s / 2.0);
    for (name, x, y, w, h, virt) in &boxes {
        let r = Rect::from_min_size(Pos2::new(off.x + (x - minx) * s, off.y + (y - miny) * s), Vec2::new(w * s, h * s)).shrink(2.0);
        let highlighted = mirror.as_deref() == Some(name.as_str());
        if *virt {
            p.rect_filled(r, CornerRadius::same(6), ACCENT.gamma_multiply(0.18));
            let pts = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()];
            p.extend(egui::Shape::dashed_line(&pts, Stroke::new(1.5, ACCENT), 6.0, 4.0));
        } else {
            p.rect_filled(r, CornerRadius::same(6), if highlighted { ACCENT_DIM } else { CARD });
            p.rect_stroke(r, CornerRadius::same(6), Stroke::new(1.2, if highlighted { ACCENT } else { LINE }), StrokeKind::Inside);
        }
        let label = if highlighted { format!("{name}\n→ duplicated") } else { name.clone() };
        p.text(r.center() - Vec2::new(0.0, 7.0), Align2::CENTER_CENTER, label, FontId::proportional(12.5), if *virt { ACCENT } else { TEXT });
        p.text(r.center() + Vec2::new(0.0, if highlighted { 18.0 } else { 9.0 }), Align2::CENTER_CENTER, format!("{}×{}", *w as u32, *h as u32), FontId::proportional(11.0), MUTED);
    }
}
