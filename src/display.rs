// Outcast — a Miracast sender for Linux.
// A project by Paolo Ciccone, written with Craft Anything.
// Copyright (c) 2026 Paolo Ciccone. Released under the MIT License (see LICENSE).

//! Desktop detection, monitor listing and virtual display management.
//!
//! X11:   a real RandR VIRTUAL output when the driver has one (Intel, some
//!        others); otherwise a RandR 1.5 "monitor" carved out of an enlarged
//!        screen area, which is what works on NVIDIA/AMD drivers.
//! Wayland: GNOME (Mutter virtual monitor), KDE and others (desktop portal
//!        virtual source), sway and Hyprland (headless outputs).

use crate::util::{run, run_ok, which};
use crate::wayland;
use serde_json::Value as Json;

#[derive(Clone, Debug, PartialEq)]
pub enum Desktop {
    X11 { display: String },
    Gnome,
    Kde,
    Sway,
    Hyprland,
    OtherWayland,
    Unknown,
}

impl Desktop {
    pub fn label(&self) -> String {
        let de = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        let de = de.split(':').next().unwrap_or("").to_string();
        match self {
            Desktop::X11 { .. } if de.is_empty() => "X11".into(),
            Desktop::X11 { .. } => format!("X11 · {de}"),
            Desktop::Gnome => "Wayland · GNOME".into(),
            Desktop::Kde => "Wayland · KDE Plasma".into(),
            Desktop::Sway => "Wayland · sway".into(),
            Desktop::Hyprland => "Wayland · Hyprland".into(),
            Desktop::OtherWayland => format!("Wayland · {}", if de.is_empty() { "unknown" } else { &de }),
            Desktop::Unknown => "No desktop session found".into(),
        }
    }
}

pub fn detect() -> Desktop {
    let session = std::env::var("XDG_SESSION_TYPE").unwrap_or_default();
    let wl = std::env::var_os("WAYLAND_DISPLAY").is_some();
    let de = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_lowercase();
    if session == "wayland" || (wl && session != "x11") {
        if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() || de.contains("hyprland") {
            return Desktop::Hyprland;
        }
        if std::env::var_os("SWAYSOCK").is_some() || de.contains("sway") {
            return Desktop::Sway;
        }
        if de.contains("gnome") {
            return Desktop::Gnome;
        }
        if de.contains("kde") {
            return Desktop::Kde;
        }
        return Desktop::OtherWayland;
    }
    if let Ok(d) = std::env::var("DISPLAY") {
        return Desktop::X11 { display: d };
    }
    Desktop::Unknown
}

#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub primary: bool,
}

/// List the screens currently in use.
pub fn monitors(d: &Desktop) -> Vec<Monitor> {
    let mut v = match d {
        Desktop::X11 { .. } => x11_monitors(),
        Desktop::Sway => sway_outputs(),
        Desktop::Hyprland => hypr_monitors(),
        Desktop::Gnome => wayland::gnome_monitors().unwrap_or_default(),
        Desktop::Kde => kde_monitors(),
        _ => Vec::new(),
    };
    v.retain(|m| !m.name.starts_with("MIRACAST"));
    v
}

fn x11_monitors() -> Vec<Monitor> {
    let (_, out, _) = run("xrandr", &["--current", "--listmonitors"]);
    let mut v = Vec::new();
    for l in out.lines().skip(1) {
        // " 0: +*HDMI-0 2560/597x1440/336+0+0  HDMI-0"
        let toks: Vec<&str> = l.split_whitespace().collect();
        if toks.len() < 3 {
            continue;
        }
        let flags_name = toks[1];
        let primary = flags_name.contains('*');
        let name = flags_name.trim_start_matches(['+', '*']).to_string();
        if let Some((w, h, x, y)) = parse_geom(toks[2]) {
            v.push(Monitor { name, x, y, w, h, primary });
        }
    }
    v
}

/// Parse "2560/597x1440/336+0+0" or "1920x1080+10+20".
fn parse_geom(s: &str) -> Option<(u32, u32, i32, i32)> {
    let (wh, rest) = s.split_once('+')?;
    let (xs, ys) = rest.split_once('+')?;
    let (w, h) = wh.split_once('x')?;
    let w = w.split('/').next()?.parse().ok()?;
    let h = h.split('/').next()?.parse().ok()?;
    Some((w, h, xs.parse().ok()?, ys.parse().ok()?))
}

struct XOutput {
    name: String,
    connected: bool,
    geom: Option<(u32, u32, i32, i32)>,
}

/// Current RandR state. Uses `--current` so the NVIDIA driver doesn't
/// re-probe every connector (slow, and it makes the screens blink).
fn x11_state() -> Result<((u32, u32), Vec<XOutput>), String> {
    x11_state_ex(false)
}

fn x11_state_ex(probe: bool) -> Result<((u32, u32), Vec<XOutput>), String> {
    let out = if probe { run_ok("xrandr", &[])? } else { run_ok("xrandr", &["--current"])? };
    let mut screen = (0, 0);
    let mut outs = Vec::new();
    for l in out.lines() {
        if l.starts_with("Screen ") {
            if let Some(c) = l.split(", current ").nth(1) {
                let parts: Vec<&str> = c.split(|ch| ch == ' ' || ch == ',').collect();
                if parts.len() >= 3 {
                    screen = (parts[0].parse().unwrap_or(0), parts[2].parse().unwrap_or(0));
                }
            }
            continue;
        }
        if l.starts_with(' ') || l.is_empty() {
            continue;
        }
        let toks: Vec<&str> = l.split_whitespace().collect();
        if toks.len() < 2 {
            continue;
        }
        let geom = toks.iter().take(4).find_map(|t| parse_geom(t));
        outs.push(XOutput { name: toks[0].into(), connected: toks[1] == "connected", geom });
    }
    Ok((screen, outs))
}

/// Where to put an extended screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Right,
    Left,
    Above,
    Below,
}

impl Side {
    pub fn label(&self) -> &'static str {
        match self {
            Side::Right => "To the right of",
            Side::Left => "To the left of",
            Side::Above => "Above",
            Side::Below => "Below",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Mode {
    Mirror { source: String },
    Extend { side: Side, next_to: String },
}

/// What the stream engine should capture.
pub enum Capture {
    X11 { display: String, x: i32, y: i32, w: u32, h: u32 },
    Wlr { output: String },
    PipeWire { node: u32, fd: Option<std::os::fd::OwnedFd> },
    /// Frames collected directly from an evdi virtual monitor.
    Evdi { frames: std::sync::Arc<crate::evdi::Frames>, fps: u32 },
}

enum Kind {
    None,
    XVirtualOutput { output: String, mode: String },
    Evdi { output: String, monitor: crate::evdi::Monitor },
    Sway { output: String },
    Hypr { output: String },
    Wl(wayland::Cast),
}

#[derive(Clone, Debug)]
struct XRestore {
    fb: (u32, u32),
    positions: Vec<(String, i32, i32)>,
}

pub struct VirtualDisplay {
    /// True for an extended X11 screen whose windows we can manage.
    pub x11_extended: bool,
    pub label: String,
    pub geometry: Option<(i32, i32, u32, u32)>,
    kind: Kind,
}

impl VirtualDisplay {
    /// Why the virtual screen had to be removed while casting, if it was.
    pub fn failure(&self) -> Option<String> {
        match &self.kind {
            Kind::Evdi { monitor, .. } if monitor.was_tripped() => Some(
                "the desktop stopped responding while the virtual screen was on, so it was unplugged automatically. Duplicate mode still works; please tell me what you saw".into(),
            ),
            _ => None,
        }
    }

    pub fn remove(&mut self, log: &mut dyn FnMut(String)) {
        // Before an extended X11 screen disappears, rescue the windows on it.
        if matches!(self.kind, Kind::Evdi { .. } | Kind::XVirtualOutput { .. }) {
            if let Some(area) = self.geometry {
                let mons = x11_monitors();
                if let Some(home) = mons.iter().find(|m| m.primary && !m.name.contains("MIRACAST")).or(mons.iter().find(|m| !m.name.contains("MIRACAST"))) {
                    let n = crate::x11win::bring_back(area, (home.x, home.y, home.w, home.h));
                    if n > 0 {
                        log(format!("Moved {n} window(s) back to {}", home.name));
                        std::thread::sleep(std::time::Duration::from_millis(300));
                    }
                }
            }
        }
        match std::mem::replace(&mut self.kind, Kind::None) {
            Kind::None => {}
            Kind::XVirtualOutput { output, mode } => {
                let _ = run("xrandr", &["--output", &output, "--off"]);
                let _ = run("xrandr", &["--delmode", &output, &mode]);
                let _ = run("xrandr", &["--rmmode", &mode]);
                log(format!("Removed virtual screen {output}"));
            }
            Kind::Evdi { output, mut monitor } => {
                let _ = run("xrandr", &["--output", &output, "--off"]);
                std::thread::sleep(std::time::Duration::from_millis(300));
                monitor.unplug();
                log(format!("Unplugged virtual monitor {output}"));
            }
            Kind::Sway { output } => {
                let _ = run("swaymsg", &["output", &output, "unplug"]);
                log(format!("Removed virtual output {output}"));
            }
            Kind::Hypr { output } => {
                let _ = run("hyprctl", &["output", "remove", &output]);
                log(format!("Removed virtual output {output}"));
            }
            Kind::Wl(c) => {
                c.stop();
                log("Closed the screen-sharing session and its virtual screen".into());
            }
        }
        forget_restore();
    }
}

impl Drop for VirtualDisplay {
    fn drop(&mut self) {
        self.remove(&mut |_| {});
    }
}

fn x11_restore(name: &str, r: &XRestore) {
    let _ = run("xrandr", &["--delmonitor", name]);
    let mut args: Vec<String> = Vec::new();
    for (o, x, y) in &r.positions {
        args.extend(["--output".into(), o.clone(), "--pos".into(), format!("{x}x{y}")]);
    }
    args.extend(["--fb".into(), format!("{}x{}", r.fb.0, r.fb.1)]);
    let a: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let _ = run("xrandr", &a);
}

// ---- crash safety: remember how to undo an X11 virtual screen ----------

fn restore_path() -> std::path::PathBuf {
    crate::util::config_dir().join("pending-restore.json")
}

fn forget_restore() {
    let _ = std::fs::remove_file(restore_path());
}

/// A virtual screen left behind by a previous run that ended abruptly.
pub fn leftover() -> Option<String> {
    if let Ok(s) = std::fs::read_to_string(restore_path()) {
        if let Ok(j) = serde_json::from_str::<Json>(&s) {
            return j["name"].as_str().map(String::from);
        }
    }
    let (_, out, _) = run("xrandr", &["--current", "--listmonitors"]);
    out.lines()
        .find_map(|l| l.split_whitespace().nth(1).filter(|n| n.contains("MIRACAST")).map(|n| n.trim_start_matches(['+', '*']).to_string()))
}

pub fn clean_leftover() {
    if let Ok(s) = std::fs::read_to_string(restore_path()) {
        if let Ok(j) = serde_json::from_str::<Json>(&s) {
            let name = j["name"].as_str().unwrap_or("MIRACAST-1").to_string();
            let fb = (j["fb"][0].as_u64().unwrap_or(0) as u32, j["fb"][1].as_u64().unwrap_or(0) as u32);
            let positions = j["positions"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|p| Some((p[0].as_str()?.to_string(), p[1].as_i64()? as i32, p[2].as_i64()? as i32)))
                        .collect()
                })
                .unwrap_or_default();
            if fb.0 > 0 {
                x11_restore(&name, &XRestore { fb, positions });
            } else {
                let _ = run("xrandr", &["--delmonitor", &name]);
            }
        }
    } else if let Some(n) = leftover() {
        let _ = run("xrandr", &["--delmonitor", &n]);
    }
    forget_restore();
}

// ---- creation ----------------------------------------------------------

/// Create the virtual screen for a cast and say what to capture.
pub fn create(
    d: &Desktop,
    mode: &Mode,
    w: u32,
    h: u32,
    fps: u32,
    log: &mut dyn FnMut(String),
) -> Result<(VirtualDisplay, Capture), String> {
    match d {
        Desktop::X11 { display } => x11_create(display, mode, w, h, fps, log),
        Desktop::Sway => sway_create(mode, w, h, log),
        Desktop::Hyprland => hypr_create(mode, w, h, log),
        Desktop::Gnome => {
            let (cast, node) = match mode {
                Mode::Mirror { source } => wayland::Cast::mutter(Some(source))?,
                Mode::Extend { .. } => wayland::Cast::mutter(None)?,
            };
            let label = match mode {
                Mode::Mirror { source } => format!("Mirror of {source}"),
                Mode::Extend { .. } => {
                    log("GNOME placed the new screen; you can move it in Settings › Displays".into());
                    format!("Virtual screen {w}×{h}")
                }
            };
            Ok((VirtualDisplay { x11_extended: false, label, geometry: None, kind: Kind::Wl(cast) }, Capture::PipeWire { node, fd: None }))
        }
        Desktop::Kde | Desktop::OtherWayland => {
            let virt = matches!(mode, Mode::Extend { .. });
            log("Asking the desktop for permission to share the screen (a dialog may appear)…".into());
            let (cast, node, fd) = wayland::Cast::portal(virt)?;
            let label = if virt { format!("Virtual screen {w}×{h}") } else { "Mirror (screen chosen in the dialog)".into() };
            Ok((VirtualDisplay { x11_extended: false, label, geometry: None, kind: Kind::Wl(cast) }, Capture::PipeWire { node, fd: Some(fd) }))
        }
        Desktop::Unknown => Err("No X11 or Wayland desktop session was found".into()),
    }
}

fn find_monitor(list: &[Monitor], name: &str) -> Option<Monitor> {
    list.iter().find(|m| m.name == name).cloned().or_else(|| list.iter().find(|m| m.primary).cloned()).or_else(|| list.first().cloned())
}

fn modeline(w: u32, h: u32, hz: u32) -> Vec<String> {
    let htot = w + 160;
    let vtot = h + ((h as f64 * 0.0287).ceil() as u32).max(23);
    let clock = (htot as f64 * vtot as f64 * hz as f64 / 1e6 * 4.0).round() / 4.0;
    vec![
        format!("{clock:.2}"),
        w.to_string(),
        (w + 48).to_string(),
        (w + 80).to_string(),
        htot.to_string(),
        h.to_string(),
        (h + 3).to_string(),
        (h + 8).to_string(),
        vtot.to_string(),
        "+hsync".into(),
        "-vsync".into(),
    ]
}

fn x11_create(
    display: &str,
    mode: &Mode,
    w: u32,
    h: u32,
    fps: u32,
    log: &mut dyn FnMut(String),
) -> Result<(VirtualDisplay, Capture), String> {
    let mons = x11_monitors();
    match mode {
        Mode::Mirror { source } => {
            let m = find_monitor(&mons, source).ok_or("no screen to mirror")?;
            log(format!("Mirroring {} ({}×{} at {},{})", m.name, m.w, m.h, m.x, m.y));
            Ok((
                VirtualDisplay { x11_extended: false, label: format!("Mirror of {}", m.name), geometry: Some((m.x, m.y, m.w, m.h)), kind: Kind::None },
                Capture::X11 { display: display.into(), x: m.x, y: m.y, w: m.w, h: m.h },
            ))
        }
        Mode::Extend { side, next_to } => {
            let reference = find_monitor(&mons, next_to).ok_or("no screen to place the new one next to")?;
            let (screen, outs) = x11_state()?;
            // Prefer a real VIRTUAL output if the driver offers one.
            if let Some(vo) = outs.iter().find(|o| o.name.to_uppercase().starts_with("VIRTUAL") && o.geom.is_none()) {
                let mode_name = format!("miracast-{w}x{h}");
                let ml = modeline(w, h, fps.clamp(30, 60));
                let mut a: Vec<&str> = vec!["--newmode", &mode_name];
                a.extend(ml.iter().map(|s| s.as_str()));
                let _ = run("xrandr", &a);
                run_ok("xrandr", &["--addmode", &vo.name, &mode_name])?;
                let rel = match side {
                    Side::Right => "--right-of",
                    Side::Left => "--left-of",
                    Side::Above => "--above",
                    Side::Below => "--below",
                };
                run_ok("xrandr", &["--output", &vo.name, "--mode", &mode_name, rel, &reference.name])?;
                std::thread::sleep(std::time::Duration::from_millis(400));
                let g = x11_monitors()
                    .into_iter()
                    .find(|m| m.name == vo.name)
                    .ok_or("the virtual output did not come up")?;
                log(format!("Added virtual output {} at {}×{}+{}+{}", vo.name, g.w, g.h, g.x, g.y));
                return Ok((
                    VirtualDisplay {
                        x11_extended: true,
                        label: format!("{} ({}×{})", vo.name, w, h),
                        geometry: Some((g.x, g.y, g.w, g.h)),
                        kind: Kind::XVirtualOutput { output: vo.name.clone(), mode: mode_name },
                    },
                    Capture::X11 { display: display.into(), x: g.x, y: g.y, w: g.w, h: g.h },
                ));
            }

            // Otherwise: a real virtual monitor through the evdi driver. (Simply
            // enlarging the desktop area does not work: the compositor never
            // draws there and the NVIDIA driver/KDE rearrange the real screens.)
            let _ = screen;
            if let crate::evdi::Support::NeedsSetup(why) = crate::evdi::support() {
                return Err(format!(
                    "Extend needs the one-time virtual display setup ({why}). Click “Set up virtual displays”, or choose Duplicate"
                ));
            }
            let (vw, vh) = match (w, h) {
                (3840, 2160) | (1920, 1080) | (1280, 720) => (w, h),
                _ if w >= 3840 => (3840, 2160),
                _ if w >= 1920 => (1920, 1080),
                _ if w >= 1280 => (1280, 720),
                _ => (720, 480),
            };
            let before: Vec<String> = outs.iter().filter(|o| o.connected).map(|o| o.name.clone()).collect();
            let mut mon = crate::evdi::Monitor::plug(vw, vh, fps.clamp(24, 60))?;
            log(format!("Plugged in a virtual {vw}×{vh} monitor (evdi)"));
            let start = std::time::Instant::now();
            let mut tries = 0u32;
            let output = loop {
                link_providers();
                // A full probe only now and then; normally the hot-plug
                // event already updated the current state.
                tries += 1;
                if let Ok((_, now)) = x11_state_ex(tries % 5 == 0) {
                    if let Some(o) = now.iter().find(|o| o.connected && !before.contains(&o.name)) {
                        break o.name.clone();
                    }
                }
                if start.elapsed() > std::time::Duration::from_secs(10) {
                    mon.unplug();
                    return Err(if x11_providers().len() < 2 {
                        "the desktop has not picked up the virtual display device yet. Log out and back in (or restart) once after the setup, then try again".into()
                    } else {
                        "the virtual monitor did not appear in the screen list".into()
                    });
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            };
            // Give KDE/GNOME a moment to react to the "hot-plugged" monitor, then place it.
            std::thread::sleep(std::time::Duration::from_millis(1200));
            let rel = match side {
                Side::Right => "--right-of",
                Side::Left => "--left-of",
                Side::Above => "--above",
                Side::Below => "--below",
            };
            let mode = format!("{vw}x{vh}");
            if run_ok("xrandr", &["--output", &output, "--mode", &mode, rel, &reference.name]).is_err() {
                run_ok("xrandr", &["--output", &output, "--auto", rel, &reference.name]).map_err(|e| {
                    mon.unplug();
                    e
                })?;
            }
            let mut geom = None;
            for _ in 0..15 {
                std::thread::sleep(std::time::Duration::from_millis(200));
                if let Some(g) = x11_monitors().into_iter().find(|m| m.name == output) {
                    geom = Some(g);
                    break;
                }
            }
            let Some(g) = geom else {
                let _ = run("xrandr", &["--output", &output, "--off"]);
                mon.unplug();
                return Err("the virtual monitor could not be switched on".into());
            };
            // The picture comes straight from the virtual monitor (not a screen grab).
            // Prefer frames straight from the virtual monitor; if none arrive
            // soon, capture its area of the desktop instead (it is a real
            // screen now, so the desktop draws it).
            let direct = mon.wait_for_frames(std::time::Duration::from_secs(4));
            log(format!("Virtual monitor: {}", mon.frames.diagnostics()));
            if mon.was_tripped() {
                let _ = run("xrandr", &["--output", &output, "--off"]);
                mon.unplug();
                return Err("the desktop stopped responding after the virtual screen was switched on, so it was unplugged".into());
            }
            let capture = match direct {
                Some((fw, fh)) => {
                    log(format!("Using the virtual monitor's own frames ({fw}×{fh})"));
                    Capture::Evdi { frames: mon.frames.clone(), fps: fps.clamp(24, 60) }
                }
                None => {
                    log("The virtual monitor sent no frames; capturing its area of the desktop instead".into());
                    Capture::X11 { display: display.into(), x: g.x, y: g.y, w: g.w, h: g.h }
                }
            };
            log(format!(
                "Virtual monitor {output} is on: {}×{} at {},{} ({} {})",
                g.w,
                g.h,
                g.x,
                g.y,
                side.label().to_lowercase(),
                reference.name
            ));
            Ok((
                VirtualDisplay {
                    x11_extended: true,
                    label: format!("{output} ({}×{})", g.w, g.h),
                    geometry: Some((g.x, g.y, g.w, g.h)),
                    kind: Kind::Evdi { output, monitor: mon },
                },
                capture,
            ))
        }
    }
}

/// RandR providers as (id, name, capabilities line).
fn x11_providers() -> Vec<(String, String, String)> {
    let (_, out, _) = run("xrandr", &["--listproviders"]);
    out.lines()
        .filter(|l| l.starts_with("Provider "))
        .filter_map(|l| {
            let id = l.split("id: ").nth(1)?.split_whitespace().next()?.to_string();
            let name = l.split("name:").nth(1).unwrap_or("").trim().to_string();
            Some((id, name, l.to_string()))
        })
        .collect()
}

/// Let the main GPU (e.g. NVIDIA) drive the virtual display's outputs ("reverse PRIME").
fn link_providers() {
    let p = x11_providers();
    let Some(main) = p.first() else { return };
    for (id, _name, line) in p.iter().skip(1) {
        if line.contains("Sink Output") && !line.contains("associated providers: 1") {
            let _ = run("xrandr", &["--setprovideroutputsource", id, &main.0]);
        }
    }
}

/// Can "Extend" work on this desktop, and if not, why.
pub fn extend_support(d: &Desktop) -> Result<(), String> {
    match d {
        Desktop::X11 { .. } => {
            if let Ok((_, outs)) = x11_state() {
                if outs.iter().any(|o| o.name.to_uppercase().starts_with("VIRTUAL")) {
                    return Ok(());
                }
            }
            match crate::evdi::support() {
                crate::evdi::Support::Ready => Ok(()),
                crate::evdi::Support::NeedsSetup(why) => Err(why),
            }
        }
        _ => Ok(()),
    }
}

fn sway_outputs() -> Vec<Monitor> {
    let (_, out, _) = run("swaymsg", &["-t", "get_outputs", "-r"]);
    let j: Json = serde_json::from_str(&out).unwrap_or(Json::Null);
    j.as_array()
        .map(|a| {
            a.iter()
                .filter(|o| o["active"].as_bool().unwrap_or(false))
                .map(|o| Monitor {
                    name: o["name"].as_str().unwrap_or("").into(),
                    x: o["rect"]["x"].as_i64().unwrap_or(0) as i32,
                    y: o["rect"]["y"].as_i64().unwrap_or(0) as i32,
                    w: o["rect"]["width"].as_u64().unwrap_or(0) as u32,
                    h: o["rect"]["height"].as_u64().unwrap_or(0) as u32,
                    primary: o["focused"].as_bool().unwrap_or(false),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn hypr_monitors() -> Vec<Monitor> {
    let (_, out, _) = run("hyprctl", &["monitors", "-j"]);
    let j: Json = serde_json::from_str(&out).unwrap_or(Json::Null);
    j.as_array()
        .map(|a| {
            a.iter()
                .map(|o| Monitor {
                    name: o["name"].as_str().unwrap_or("").into(),
                    x: o["x"].as_i64().unwrap_or(0) as i32,
                    y: o["y"].as_i64().unwrap_or(0) as i32,
                    w: o["width"].as_u64().unwrap_or(0) as u32,
                    h: o["height"].as_u64().unwrap_or(0) as u32,
                    primary: o["focused"].as_bool().unwrap_or(false),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn kde_monitors() -> Vec<Monitor> {
    let (_, out, _) = run("kscreen-doctor", &["-j"]);
    let j: Json = serde_json::from_str(&out).unwrap_or(Json::Null);
    j["outputs"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|o| o["enabled"].as_bool().unwrap_or(false))
                .map(|o| Monitor {
                    name: o["name"].as_str().unwrap_or("").into(),
                    x: o["pos"]["x"].as_i64().unwrap_or(0) as i32,
                    y: o["pos"]["y"].as_i64().unwrap_or(0) as i32,
                    w: o["size"]["width"].as_u64().unwrap_or(1920) as u32,
                    h: o["size"]["height"].as_u64().unwrap_or(1080) as u32,
                    primary: o["priority"].as_u64() == Some(1),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn sway_create(mode: &Mode, w: u32, h: u32, log: &mut dyn FnMut(String)) -> Result<(VirtualDisplay, Capture), String> {
    if !which("wf-recorder") {
        return Err("sway needs the 'wf-recorder' program to capture the screen; please install it".into());
    }
    match mode {
        Mode::Mirror { source } => Ok((
            VirtualDisplay { x11_extended: false, label: format!("Mirror of {source}"), geometry: None, kind: Kind::None },
            Capture::Wlr { output: source.clone() },
        )),
        Mode::Extend { side, next_to } => {
            let before: Vec<String> = sway_all_output_names();
            run_ok("swaymsg", &["create_output"])?;
            let name = sway_all_output_names()
                .into_iter()
                .find(|n| !before.contains(n))
                .ok_or("sway did not create a headless output")?;
            let mons = sway_outputs();
            let r = find_monitor(&mons, next_to).unwrap_or(Monitor { name: String::new(), x: 0, y: 0, w: 0, h: 0, primary: true });
            let (x, y) = place(&r, *side, w, h);
            let _ = run_ok(
                "swaymsg",
                &["output", &name, "mode", &format!("{w}x{h}@60Hz"), "pos", &x.to_string(), &y.to_string()],
            );
            log(format!("Created virtual output {name} at {x},{y}"));
            Ok((
                VirtualDisplay { x11_extended: false, label: format!("{name} ({w}×{h})"), geometry: Some((x, y, w, h)), kind: Kind::Sway { output: name.clone() } },
                Capture::Wlr { output: name },
            ))
        }
    }
}

fn sway_all_output_names() -> Vec<String> {
    let (_, out, _) = run("swaymsg", &["-t", "get_outputs", "-r"]);
    let j: Json = serde_json::from_str(&out).unwrap_or(Json::Null);
    j.as_array().map(|a| a.iter().filter_map(|o| o["name"].as_str().map(String::from)).collect()).unwrap_or_default()
}

fn place(r: &Monitor, side: Side, w: u32, h: u32) -> (i32, i32) {
    match side {
        Side::Right => (r.x + r.w as i32, r.y),
        Side::Left => (r.x - w as i32, r.y),
        Side::Above => (r.x, r.y - h as i32),
        Side::Below => (r.x, r.y + r.h as i32),
    }
}

fn hypr_create(mode: &Mode, w: u32, h: u32, log: &mut dyn FnMut(String)) -> Result<(VirtualDisplay, Capture), String> {
    if !which("wf-recorder") {
        return Err("Hyprland needs the 'wf-recorder' program to capture the screen; please install it".into());
    }
    match mode {
        Mode::Mirror { source } => Ok((
            VirtualDisplay { x11_extended: false, label: format!("Mirror of {source}"), geometry: None, kind: Kind::None },
            Capture::Wlr { output: source.clone() },
        )),
        Mode::Extend { side, next_to } => {
            let name = "MIRACAST-1".to_string();
            run_ok("hyprctl", &["output", "create", "headless", &name])?;
            let mons = hypr_monitors();
            let r = find_monitor(&mons, next_to).unwrap_or(Monitor { name: String::new(), x: 0, y: 0, w: 0, h: 0, primary: true });
            let (x, y) = place(&r, *side, w, h);
            let _ = run_ok("hyprctl", &["keyword", "monitor", &format!("{name},{w}x{h}@60,{x}x{y},1")]);
            log(format!("Created virtual output {name} at {x},{y}"));
            Ok((
                VirtualDisplay { x11_extended: false, label: format!("{name} ({w}×{h})"), geometry: Some((x, y, w, h)), kind: Kind::Hypr { output: name.clone() } },
                Capture::Wlr { output: name },
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn geom() {
        assert_eq!(parse_geom("2560/597x1440/336+0+0"), Some((2560, 1440, 0, 0)));
        assert_eq!(parse_geom("1920x1200+2560+0"), Some((1920, 1200, 2560, 0)));
    }
}
