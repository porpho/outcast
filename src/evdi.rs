// Outcast — a Miracast sender for Linux.
// A project by Paolo Ciccone, written with Craft Anything.
// Copyright (c) 2026 Paolo Ciccone. Released under the MIT License (see LICENSE).

//! Real virtual displays on X11 through the `evdi` kernel driver (the one
//! DisplayLink docks use). The NVIDIA driver cannot create outputs itself, but
//! it can drive an evdi output through "reverse PRIME", so the new screen is a
//! genuine monitor: KDE/GNOME draw on it, it shows up in display settings, and
//! the mouse moves onto it normally.
//!
//! libevdi is loaded at run time (dlopen) so the app still starts without it.

use std::ffi::{c_char, c_int, c_uint, c_void, CString};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

type Handle = *mut c_void;

struct Lib {
    check_device: unsafe extern "C" fn(c_int) -> c_int,
    open: unsafe extern "C" fn(c_int) -> Handle,
    close: unsafe extern "C" fn(Handle),
    connect: Option<unsafe extern "C" fn(Handle, *const u8, c_uint, u32)>,
    connect2: Option<unsafe extern "C" fn(Handle, *const u8, c_uint, u32, u32)>,
    disconnect: unsafe extern "C" fn(Handle),
    event_ready: unsafe extern "C" fn(Handle) -> c_int,
    handle_events: unsafe extern "C" fn(Handle, *mut EventContext),
    register_buffer: unsafe extern "C" fn(Handle, EvdiBuffer),
    unregister_buffer: unsafe extern "C" fn(Handle, c_int),
    request_update: unsafe extern "C" fn(Handle, c_int) -> bool,
    grab_pixels: unsafe extern "C" fn(Handle, *mut EvdiRect, *mut c_int),
    enable_cursor_events: Option<unsafe extern "C" fn(Handle, bool)>,
}

// Mirrors of the libevdi structures (evdi_lib.h, stable since 1.9).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct EvdiRect {
    x1: c_int,
    y1: c_int,
    x2: c_int,
    y2: c_int,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct EvdiMode {
    width: c_int,
    height: c_int,
    refresh_rate: c_int,
    bits_per_pixel: c_int,
    pixel_format: c_uint,
}

#[repr(C)]
pub struct EvdiBuffer {
    id: c_int,
    buffer: *mut c_void,
    width: c_int,
    height: c_int,
    stride: c_int,
    rects: *mut EvdiRect,
    rect_count: c_int,
}

#[repr(C)]
pub struct EventContext {
    dpms: extern "C" fn(c_int, *mut c_void),
    mode_changed: extern "C" fn(EvdiMode, *mut c_void),
    update_ready: extern "C" fn(c_int, *mut c_void),
    crtc_state: extern "C" fn(c_int, *mut c_void),
    cursor_set: extern "C" fn(),
    cursor_move: extern "C" fn(),
    ddcci: extern "C" fn(),
    user_data: *mut c_void,
}

unsafe fn sym(h: *mut c_void, name: &str) -> *mut c_void {
    let c = CString::new(name).unwrap();
    unsafe { libc::dlsym(h, c.as_ptr() as *const c_char) }
}

fn load() -> Option<&'static Lib> {
    static LIB: std::sync::OnceLock<Option<Lib>> = std::sync::OnceLock::new();
    LIB.get_or_init(|| unsafe {
        let mut h = std::ptr::null_mut();
        for n in ["libevdi.so.1", "libevdi.so.0", "libevdi.so"] {
            let c = CString::new(n).unwrap();
            h = libc::dlopen(c.as_ptr(), libc::RTLD_NOW);
            if !h.is_null() {
                break;
            }
        }
        if h.is_null() {
            return None;
        }
        macro_rules! need {
            ($n:expr) => {{
                let p = sym(h, $n);
                if p.is_null() {
                    return None;
                }
                std::mem::transmute(p)
            }};
        }
        let c1 = sym(h, "evdi_connect");
        let c2 = sym(h, "evdi_connect2");
        Some(Lib {
            check_device: need!("evdi_check_device"),
            open: need!("evdi_open"),
            close: need!("evdi_close"),
            connect: (!c1.is_null()).then(|| std::mem::transmute(c1)),
            connect2: (!c2.is_null()).then(|| std::mem::transmute(c2)),
            disconnect: need!("evdi_disconnect"),
            event_ready: need!("evdi_get_event_ready"),
            handle_events: need!("evdi_handle_events"),
            register_buffer: need!("evdi_register_buffer"),
            unregister_buffer: need!("evdi_unregister_buffer"),
            request_update: need!("evdi_request_update"),
            grab_pixels: need!("evdi_grab_pixels"),
            enable_cursor_events: {
                let p = sym(h, "evdi_enable_cursor_events");
                (!p.is_null()).then(|| std::mem::transmute(p))
            },
        })
    })
    .as_ref()
}

/// Is the evdi kernel module loaded?
pub fn module_loaded() -> bool {
    std::path::Path::new("/sys/module/evdi").exists()
}

pub fn library_present() -> bool {
    load().is_some()
}

/// DRM card numbers that belong to evdi.
pub fn cards() -> Vec<i32> {
    let mut v = Vec::new();
    if let Ok(rd) = std::fs::read_dir("/sys/class/drm") {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let Some(n) = name.strip_prefix("card").and_then(|s| s.parse::<i32>().ok()) else { continue };
            let drv = std::fs::read_link(e.path().join("device/driver")).map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
            let dev = std::fs::canonicalize(e.path()).map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
            if drv.ends_with("/evdi") || dev.contains("/evdi") {
                v.push(n);
            }
        }
    }
    v.sort();
    v
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Support {
    /// Everything is in place.
    Ready,
    /// Driver/library missing or no device: the one-time setup is needed.
    NeedsSetup(String),
}

pub fn support() -> Support {
    if !library_present() {
        return Support::NeedsSetup("the virtual display library (libevdi) is not installed".into());
    }
    if !module_loaded() {
        return Support::NeedsSetup("the virtual display driver (evdi) is not loaded".into());
    }
    if cards().is_empty() {
        return Support::NeedsSetup("no virtual display device has been created yet".into());
    }
    Support::Ready
}

/// Upstream evdi release used when the distribution's driver is too old for
/// the running kernel (Debian 13 ships 1.14.8, which fails on kernel 6.14+).
/// Pinned by checksum; it supports kernels up to 6.17 and works with
/// libevdi 1.9 and newer.
pub const UPSTREAM_VERSION: &str = "1.14.16";
const UPSTREAM_URL: &str = "https://github.com/DisplayLink/evdi/archive/refs/tags/v1.14.16.tar.gz";
const UPSTREAM_SHA256: &str = "4f0e3d3cfc44c8371ae4f0a21ff01f97e46466cbb878c4e6307e97fc48318094";

/// Download (as the normal user) and verify the upstream driver source.
fn fetch_upstream() -> Option<String> {
    let dir = std::env::var_os("XDG_CACHE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".cache")))
        .map(crate::util::app_dir)?;
    let _ = std::fs::create_dir_all(&dir);
    let file = dir.join(format!("evdi-{UPSTREAM_VERSION}.tar.gz"));
    let path = file.to_string_lossy().to_string();
    let good = |p: &str| {
        crate::util::run("sha256sum", &[p]).1.split_whitespace().next() == Some(UPSTREAM_SHA256)
    };
    if !good(&path) {
        let _ = crate::util::run("curl", &["-fsSL", "--max-time", "60", "-o", &path, UPSTREAM_URL]);
        if !good(&path) {
            let _ = std::fs::remove_file(&file);
            return None;
        }
    }
    Some(path)
}

/// The root part of the setup (run with pkexec; arguments: tarball, sha256, version).
/// 1. repair a half-installed distribution package, 2. try the distribution
/// driver, 3. if it does not build for this kernel, build the pinned upstream
/// driver with DKMS, 4. load it and create one virtual display device now and
/// at every boot.
const ROOT_SCRIPT: &str = r#"
set -u
export DEBIAN_FRONTEND=noninteractive
TAR="$1"; SHA="$2"; VER="$3"; KVER=$(uname -r)
say() { echo "LWD: $*" >&2; }
have_module() { modinfo -k "$KVER" evdi >/dev/null 2>&1; }
purge_distro() { dpkg --purge --force-remove-reinstreq evdi-dkms >/dev/null 2>&1 || apt-get -y purge evdi-dkms >/dev/null 2>&1 || true; }

if command -v apt-get >/dev/null 2>&1; then
  st=$(dpkg-query -W -f='${Status}' evdi-dkms 2>/dev/null || true)
  case "$st" in
    "install ok installed") : ;;
    *half*|*unpacked*|*reinst*) say "removing the half-installed evdi package"; purge_distro ;;
    *) apt-get install -y evdi-dkms libevdi1 >&2 || { say "the distribution driver does not build for kernel $KVER"; purge_distro; } ;;
  esac
  apt-get install -y libevdi1 dkms >&2 || { say "could not install libevdi1 and dkms"; exit 5; }
  if ! have_module; then
    purge_distro
    [ -n "$TAR" ] && [ -f "$TAR" ] || { say "the newer driver could not be downloaded (no internet?)"; exit 4; }
    echo "$SHA  $TAR" | sha256sum -c - >/dev/null 2>&1 || { say "the downloaded driver failed its checksum"; exit 4; }
    T=$(mktemp -d)
    tar xzf "$TAR" -C "$T" --strip-components=1 || { say "could not unpack the driver"; exit 4; }
    rm -rf "/usr/src/evdi-$VER"
    cp -r "$T/module" "/usr/src/evdi-$VER"
    rm -rf "$T"
    dkms remove -m evdi -v "$VER" --all >/dev/null 2>&1 || true
    if ! { dkms add -m evdi -v "$VER" >&2 && dkms build -m evdi -v "$VER" -k "$KVER" >&2 && dkms install -m evdi -v "$VER" -k "$KVER" --force >&2; }; then
      say "building the evdi $VER driver failed for kernel $KVER (details: /var/lib/dkms/evdi/$VER/build/make.log)"
      exit 6
    fi
  fi
elif command -v dnf >/dev/null 2>&1; then
  dnf install -y evdi libevdi >&2 || dnf install -y akmod-evdi libevdi >&2 || { say "could not install evdi with dnf"; exit 5; }
elif command -v pacman >/dev/null 2>&1; then
  pacman -S --noconfirm evdi >&2 || { say "could not install evdi with pacman (it may be in the AUR as evdi-dkms)"; exit 5; }
elif command -v zypper >/dev/null 2>&1; then
  zypper --non-interactive install evdi libevdi1 >&2 || { say "could not install evdi with zypper"; exit 5; }
else
  say "please install the evdi driver and libevdi with your package manager"; exit 3
fi

echo evdi > /etc/modules-load.d/linux-wireless-display.conf
echo 'options evdi initial_device_count=1' > /etc/modprobe.d/linux-wireless-display-evdi.conf
modprobe -r evdi >/dev/null 2>&1 || true
modprobe evdi initial_device_count=1 || { say "the driver is installed but the kernel refused to load it (Secure Boot may require signing it)"; exit 7; }
if ! ls -d /sys/bus/platform/devices/evdi.* >/dev/null 2>&1; then echo 1 > /sys/devices/evdi/add 2>/dev/null || true; fi
sleep 1
say "done"
"#;

/// Run the whole one-time setup. Asks for the administrator password.
pub fn setup() -> Result<(), String> {
    if !crate::util::which("pkexec") {
        return Err("pkexec is not installed, so the driver cannot be installed from here".into());
    }
    let tar = fetch_upstream().unwrap_or_default();
    let (ok, out, err) = crate::util::run("pkexec", &["sh", "-c", ROOT_SCRIPT, "lwd-setup", &tar, UPSTREAM_SHA256, UPSTREAM_VERSION]);
    if ok {
        return Ok(());
    }
    if err.contains("dismissed") || err.contains("Not authorized") || (err.trim().is_empty() && out.trim().is_empty()) {
        return Err("the password prompt was cancelled".into());
    }
    let mine: Vec<&str> = err.lines().filter_map(|l| l.strip_prefix("LWD: ")).collect();
    if let Some(last) = mine.last() {
        return Err(last.to_string());
    }
    let tail: Vec<&str> = err.lines().filter(|l| !l.trim().is_empty()).collect();
    Err(tail[tail.len().saturating_sub(3)..].join(" "))
}

// ---- EDID for the virtual monitor ------------------------------------------

struct Timing {
    w: u32,
    h: u32,
    clock_10khz: u32,
    hblank: u32,
    hoff: u32,
    hsync: u32,
    vblank: u32,
    voff: u32,
    vsync: u32,
}

fn timing(w: u32, h: u32) -> Timing {
    match (w, h) {
        // CEA 3840×2160 at 30 Hz (297 MHz).
        (3840, 2160) => Timing { w, h, clock_10khz: 29700, hblank: 560, hoff: 176, hsync: 88, vblank: 90, voff: 8, vsync: 10 },
        (1920, 1080) => Timing { w, h, clock_10khz: 14850, hblank: 280, hoff: 88, hsync: 44, vblank: 45, voff: 4, vsync: 5 },
        (1280, 720) => Timing { w, h, clock_10khz: 7425, hblank: 370, hoff: 110, hsync: 40, vblank: 30, voff: 5, vsync: 5 },
        _ => Timing { w: 720, h: 480, clock_10khz: 2700, hblank: 138, hoff: 16, hsync: 62, vblank: 45, voff: 9, vsync: 6 },
    }
}

fn dtd(t: &Timing) -> [u8; 18] {
    let (hmm, vmm) = (527u32, 296u32);
    let mut d = [0u8; 18];
    d[0..2].copy_from_slice(&(t.clock_10khz as u16).to_le_bytes());
    d[2] = t.w as u8;
    d[3] = t.hblank as u8;
    d[4] = (((t.w >> 8) & 0xF) << 4 | ((t.hblank >> 8) & 0xF)) as u8;
    d[5] = t.h as u8;
    d[6] = t.vblank as u8;
    d[7] = (((t.h >> 8) & 0xF) << 4 | ((t.vblank >> 8) & 0xF)) as u8;
    d[8] = t.hoff as u8;
    d[9] = t.hsync as u8;
    d[10] = (((t.voff & 0xF) << 4) | (t.vsync & 0xF)) as u8;
    d[11] = (((t.hoff >> 8) & 3) << 6 | ((t.hsync >> 8) & 3) << 4 | ((t.voff >> 4) & 3) << 2 | ((t.vsync >> 4) & 3)) as u8;
    d[12] = hmm as u8;
    d[13] = vmm as u8;
    d[14] = (((hmm >> 8) & 0xF) << 4 | ((vmm >> 8) & 0xF)) as u8;
    d[17] = 0x1E;
    d
}

fn text_descriptor(tag: u8, s: &str) -> [u8; 18] {
    let mut d = [0u8; 18];
    d[3] = tag;
    let mut t = [0x20u8; 13];
    let b = s.as_bytes();
    let n = b.len().min(12);
    t[..n].copy_from_slice(&b[..n]);
    t[n] = 0x0A;
    d[5..].copy_from_slice(&t);
    d
}

/// A 128-byte EDID whose preferred mode is `w`×`h` at 60 Hz.
pub fn edid(w: u32, h: u32) -> [u8; 128] {
    let mut e = [0u8; 128];
    e[0..8].copy_from_slice(&[0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0]);
    // Manufacturer "LWD", product 1, serial 1, week 1 of 2025, EDID 1.3.
    let m: u16 = (12 << 10) | (23 << 5) | 4;
    e[8..10].copy_from_slice(&m.to_be_bytes());
    e[10] = 1;
    e[12] = 1;
    e[16] = 1;
    e[17] = 35;
    e[18] = 1;
    e[19] = 3;
    e[20] = 0x80;
    e[21] = 53;
    e[22] = 30;
    e[23] = 0x78;
    e[24] = 0x0A;
    e[25..35].copy_from_slice(&[0xEE, 0x91, 0xA3, 0x54, 0x4C, 0x99, 0x26, 0x0F, 0x50, 0x54]);
    e[35] = 0x21; // 640x480@60, 800x600@60
    e[36] = 0x08; // 1024x768@60
    for i in 0..8 {
        e[38 + i * 2] = 1;
        e[39 + i * 2] = 1;
    }
    let preferred = timing(w, h);
    let other = if (w, h) == (1920, 1080) { timing(1280, 720) } else { timing(1920, 1080) };
    e[54..72].copy_from_slice(&dtd(&preferred));
    e[72..90].copy_from_slice(&dtd(&other));
    e[90..108].copy_from_slice(&text_descriptor(0xFC, "Miracast"));
    let mut range = [0u8; 18];
    range[3] = 0xFD;
    range[5..18].copy_from_slice(&[24, 76, 15, 90, 30, 0, 0x0A, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20]);
    e[108..126].copy_from_slice(&range);
    let sum: u32 = e[..127].iter().map(|&b| b as u32).sum();
    e[127] = ((256 - (sum % 256)) % 256) as u8;
    e
}

// ---- a connected virtual monitor ---------------------------------------------
//
// A virtual monitor must have an active client: the X server hands each new
// frame to evdi and waits until a client has collected it. Without one the
// whole desktop stalls. So we run the usual client loop (register a buffer,
// request an update, grab the pixels) on a dedicated thread, and keep the
// latest frame for the stream engine.

/// Latest picture of the virtual screen (32-bit BGRX, tightly packed).
pub struct Frames {
    pub data: Mutex<Frame>,
    /// Diagnostics: last mode the X server set, update requests, "ready" events.
    pub mode_seen: Mutex<Option<(i32, i32, i32)>>,
    pub requests: std::sync::atomic::AtomicU64,
    pub ready_events: std::sync::atomic::AtomicU64,
}

impl Frames {
    pub fn new() -> Self {
        Frames {
            data: Mutex::new(Frame::default()),
            mode_seen: Mutex::new(None),
            requests: Default::default(),
            ready_events: Default::default(),
        }
    }

    /// One line describing what the virtual monitor has done so far.
    pub fn diagnostics(&self) -> String {
        let m = *self.mode_seen.lock().unwrap();
        let n = self.data.lock().unwrap().count;
        format!(
            "mode from the desktop: {}; frame requests: {}; ready signals: {}; frames received: {n}",
            m.map(|(w, h, r)| format!("{w}×{h}@{r}")).unwrap_or_else(|| "none yet".into()),
            self.requests.load(Ordering::Relaxed),
            self.ready_events.load(Ordering::Relaxed)
        )
    }
}

#[derive(Default)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    pub count: u64,
}

struct CbState {
    mode: Option<EvdiMode>,
    mode_changed: bool,
    update_ready: bool,
    crtc_on: bool,
}

extern "C" fn on_dpms(_m: c_int, _u: *mut c_void) {}
extern "C" fn on_mode(mode: EvdiMode, u: *mut c_void) {
    let st = unsafe { &mut *(u as *mut CbState) };
    st.mode = Some(mode);
    st.mode_changed = true;
}
extern "C" fn on_update(_buf: c_int, u: *mut c_void) {
    let st = unsafe { &mut *(u as *mut CbState) };
    st.update_ready = true;
}
extern "C" fn on_crtc(state: c_int, u: *mut c_void) {
    let st = unsafe { &mut *(u as *mut CbState) };
    st.crtc_on = state != 0;
}
extern "C" fn noop() {}

pub struct Monitor {
    stop: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
    pub frames: Arc<Frames>,
    /// Set by the watchdog if the desktop froze and we pulled the plug.
    pub tripped: Arc<AtomicBool>,
}

/// Safety net: while the virtual monitor is plugged in, check every second
/// that the X server still answers. If it doesn't for 12 s, set `stop` so the
/// worker unplugs the monitor (this needs no X), which unfreezes the desktop.
fn watchdog(stop: Arc<AtomicBool>, tripped: Arc<AtomicBool>) {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::ConnectionExt;
    let Ok((conn, _)) = x11rb::connect(None) else { return };
    let conn = Arc::new(conn);
    while !stop.load(Ordering::Relaxed) {
        let (tx, rx) = std::sync::mpsc::channel();
        let c = conn.clone();
        std::thread::spawn(move || {
            let ok = c.get_input_focus().ok().and_then(|r| r.reply().ok()).is_some();
            let _ = tx.send(ok);
        });
        match rx.recv_timeout(std::time::Duration::from_secs(12)) {
            Ok(true) => {}
            _ => {
                tripped.store(true, Ordering::Relaxed);
                stop.store(true, Ordering::Relaxed);
                return;
            }
        }
        let _ = conn.flush();
        for _ in 0..10 {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}

/// Runs entirely on one thread: libevdi handles are not thread-safe.
fn client_loop(hv: usize, stop: Arc<AtomicBool>, frames: Arc<Frames>, fps: u32) {
    let lib = load().unwrap();
    let h = hv as Handle;
    let mut st = Box::new(CbState { mode: None, mode_changed: false, update_ready: false, crtc_on: true });
    let mut ctx = EventContext {
        dpms: on_dpms,
        mode_changed: on_mode,
        update_ready: on_update,
        crtc_state: on_crtc,
        cursor_set: noop,
        cursor_move: noop,
        ddcci: noop,
        user_data: &mut *st as *mut CbState as *mut c_void,
    };
    let fd = unsafe { (lib.event_ready)(h) };
    let mut buf: Vec<u8> = Vec::new();
    let mut rects = [EvdiRect::default(); 32];
    let mut buf_id: c_int = 0;
    let mut registered = false;
    let mut waiting = false;
    let mut waiting_since = std::time::Instant::now();
    let frame_time = std::time::Duration::from_micros(1_000_000 / fps.clamp(10, 60) as u64);
    let mut next = std::time::Instant::now();

    let grab = |buf: &[u8], rects: &mut [EvdiRect; 32], w: u32, hgt: u32| {
        let mut n: c_int = rects.len() as c_int;
        unsafe { (lib.grab_pixels)(h, rects.as_mut_ptr(), &mut n) };
        let mut f = frames.data.lock().unwrap();
        f.width = w;
        f.height = hgt;
        f.pixels.clear();
        f.pixels.extend_from_slice(buf);
        f.count += 1;
    };

    while !stop.load(Ordering::Relaxed) {
        // (Re)create the buffer when the X server sets a mode.
        if st.mode_changed {
            st.mode_changed = false;
            if registered {
                unsafe { (lib.unregister_buffer)(h, buf_id) };
                registered = false;
            }
            if let Some(m) = st.mode {
                *frames.mode_seen.lock().unwrap() = Some((m.width, m.height, m.refresh_rate));
                if m.width > 0 && m.height > 0 {
                    buf = vec![0u8; m.width as usize * m.height as usize * 4];
                    buf_id += 1;
                    let b = EvdiBuffer {
                        id: buf_id,
                        buffer: buf.as_mut_ptr() as *mut c_void,
                        width: m.width,
                        height: m.height,
                        stride: m.width * 4,
                        rects: rects.as_mut_ptr(),
                        rect_count: 0,
                    };
                    unsafe { (lib.register_buffer)(h, b) };
                    registered = true;
                    waiting = false;
                }
            }
        }
        let (w, hgt) = st.mode.map(|m| (m.width as u32, m.height as u32)).unwrap_or((0, 0));
        // Ask for the next frame at our frame rate.
        // If a "ready" signal never came, ask again (does no harm).
        if waiting && waiting_since.elapsed() > std::time::Duration::from_millis(500) {
            waiting = false;
        }
        if registered && !waiting && std::time::Instant::now() >= next {
            next = std::time::Instant::now() + frame_time;
            frames.requests.fetch_add(1, Ordering::Relaxed);
            if unsafe { (lib.request_update)(h, buf_id) } {
                grab(&buf, &mut rects, w, hgt);
            } else {
                waiting = true;
                waiting_since = std::time::Instant::now();
            }
        }
        // Wait for events (mode changes, "update ready").
        let wait_ms = if registered && !waiting {
            next.saturating_duration_since(std::time::Instant::now()).as_millis().min(50) as c_int
        } else {
            50
        };
        let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        let r = unsafe { libc::poll(&mut p, 1, wait_ms) };
        if r < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if r > 0 && p.revents & libc::POLLIN != 0 {
            unsafe { (lib.handle_events)(h, &mut ctx) };
        }
        if st.update_ready {
            st.update_ready = false;
            frames.ready_events.fetch_add(1, Ordering::Relaxed);
            if registered && waiting {
                grab(&buf, &mut rects, w, hgt);
                waiting = false;
            }
        }
    }
    if registered {
        unsafe { (lib.unregister_buffer)(h, buf_id) };
    }
    drop(st);
}

impl Monitor {
    /// "Plug in" a virtual monitor with the given resolution and start
    /// collecting its frames (`fps` per second).
    pub fn plug(w: u32, h: u32, fps: u32) -> Result<Monitor, String> {
        let lib = load().ok_or("the virtual display library (libevdi) is not installed")?;
        let card = cards()
            .into_iter()
            .find(|&c| unsafe { (lib.check_device)(c) } == 0)
            .ok_or("no free virtual display device (evdi) was found")?;
        let handle = unsafe { (lib.open)(card) };
        if handle.is_null() {
            return Err(format!("could not open the virtual display device (card{card}); is your user in the 'video' group?"));
        }
        let e = edid(w, h);
        unsafe {
            if let Some(c2) = lib.connect2 {
                c2(handle, e.as_ptr(), e.len() as c_uint, 3840 * 2160, 3840 * 2160 * 60);
            } else if let Some(c1) = lib.connect {
                c1(handle, e.as_ptr(), e.len() as c_uint, 3840 * 2160);
            } else {
                (lib.close)(handle);
                return Err("this libevdi version is not supported".into());
            }
            // Let evdi draw the mouse pointer into the frames for us.
            if let Some(ec) = lib.enable_cursor_events {
                ec(handle, false);
            }
        }
        let stop = Arc::new(AtomicBool::new(false));
        let tripped = Arc::new(AtomicBool::new(false));
        let frames = Arc::new(Frames::new());
        let hv = handle as usize;
        {
            let (s2, t2) = (stop.clone(), tripped.clone());
            std::thread::spawn(move || watchdog(s2, t2));
        }
        let (st, fr) = (stop.clone(), frames.clone());
        let worker = std::thread::spawn(move || {
            client_loop(hv, st, fr, fps);
            let lib = load().unwrap();
            unsafe {
                (lib.disconnect)(hv as Handle);
                (lib.close)(hv as Handle);
            }
        });
        Ok(Monitor { stop, worker: Some(worker), frames, tripped })
    }

    /// Wait until frames of the expected size arrive (the X server has switched the screen on).
    pub fn wait_for_frames(&self, timeout: std::time::Duration) -> Option<(u32, u32)> {
        let start = std::time::Instant::now();
        while start.elapsed() < timeout {
            {
                let f = self.frames.data.lock().unwrap();
                if f.count > 0 && f.width > 0 {
                    return Some((f.width, f.height));
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        None
    }

    /// The monitor was unplugged by the safety watchdog.
    pub fn was_tripped(&self) -> bool {
        self.tripped.load(Ordering::Relaxed)
    }

    pub fn unplug(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.worker.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.unplug();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn edid_4k_mode() {
        let e = edid(3840, 2160);
        assert_eq!(e.iter().map(|&b| b as u32).sum::<u32>() % 256, 0);
        assert_eq!(u16::from_le_bytes([e[54], e[55]]), 29700);
        assert_eq!(e[56] as u32 | ((e[58] as u32 >> 4) << 8), 3840);
        assert_eq!(e[59] as u32 | ((e[61] as u32 >> 4) << 8), 2160);
    }

    #[test]
    fn edid_checksum_and_mode() {
        let e = edid(1920, 1080);
        assert_eq!(e.iter().map(|&b| b as u32).sum::<u32>() % 256, 0);
        // DTD1: 148.5 MHz, 1920 active, 1080 active.
        assert_eq!(u16::from_le_bytes([e[54], e[55]]), 14850);
        assert_eq!(e[56] as u32 | ((e[58] as u32 >> 4) << 8), 1920);
        assert_eq!(e[59] as u32 | ((e[61] as u32 >> 4) << 8), 1080);
    }
}
