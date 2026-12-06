// Outcast — a Miracast sender for Linux.
// A project by Paolo Ciccone, written with Craft Anything.
// Copyright (c) 2026 Paolo Ciccone. Released under the MIT License (see LICENSE).

//! Command-line checks that need no window:
//!   --discover        list receivers found on the network / Wi-Fi Direct
//!   --loopback-test   run a full cast (duplicate mode, no desktop changes)
//!                     to a pretend receiver on this computer and check that
//!                     the handshake completes and a valid H.264 stream arrives.

use crate::cast::{self, CastEvent, Target};
use crate::display;
use crate::rtsp::{MaxRes, Prefs};
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

pub fn discover() {
    let (st, dev) = crate::p2p::status();
    println!("Wi-Fi Direct: {st:?}");
    println!("Interfaces: {:?}", crate::mdns::interfaces());
    println!("Searching the network for 4 s…");
    let found = crate::mdns::browse(Duration::from_secs(4));
    if found.is_empty() {
        println!("  no Miracast-over-network displays answered");
        let other = crate::mdns::browse_service("_services._dns-sd._udp.local", Duration::from_secs(3));
        let mut hosts: Vec<String> = other.iter().map(|f| f.ip.to_string()).collect();
        hosts.sort();
        hosts.dedup();
        println!("  (network search check: {} service types from {} device(s) answered: {:?})", other.len(), hosts.len(), other.iter().map(|f| f.friendly.clone()).collect::<Vec<_>>());
    }
    for f in found {
        println!("  {} at {}:{} (via {}) txt={:?}", f.friendly, f.ip, f.port, f.via_iface, f.txt);
    }
    println!("Checking the Miracast port ({}) on the local network…", crate::sweep::MICE_PORT);
    for h in crate::sweep::sweep() {
        println!("  {} at {} (via {}, hardware id {})", h.name, h.ip, h.iface, h.mac.unwrap_or_else(|| "?".into()));
    }
    if let Some(d) = dev {
        println!("Searching Wi-Fi Direct for 12 s…");
        match crate::p2p::find(&d, 12) {
            Ok(p) => p.iter().for_each(|p| println!("  {} {} ({}) {}%", p.name, p.mac, p.role, p.strength)),
            Err(e) => println!("  failed: {e}"),
        }
    }
}

fn read_rtsp(s: &mut TcpStream, buf: &mut Vec<u8>) -> String {
    loop {
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..end]).to_string();
            let clen = head
                .lines()
                .find_map(|l| l.strip_prefix("Content-Length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                .unwrap_or(0);
            if buf.len() >= end + 4 + clen {
                let msg = String::from_utf8_lossy(&buf[..end + 4 + clen]).to_string();
                buf.drain(..end + 4 + clen);
                return msg;
            }
        }
        let mut t = [0u8; 4096];
        let n = s.read(&mut t).expect("read");
        assert!(n > 0, "source closed");
        buf.extend_from_slice(&t[..n]);
    }
}

fn cseq(m: &str) -> String {
    m.lines().find_map(|l| l.strip_prefix("CSeq:").map(|v| v.trim().to_string())).unwrap_or_default()
}

/// Plays the receiver side. Returns (rtp packets, bytes, ts file path).
fn fake_sink(mice: TcpListener, rtp_port: u16, run_for: Duration, stop_cast: mpsc::Sender<()>) -> Result<(u64, u64, String), String> {
    let (mut ctl, _) = mice.accept().map_err(|e| e.to_string())?;
    let mut hdr = [0u8; 4];
    ctl.read_exact(&mut hdr).map_err(|e| e.to_string())?;
    let size = u16::from_be_bytes([hdr[0], hdr[1]]) as usize;
    let mut body = vec![0u8; size - 4];
    ctl.read_exact(&mut body).map_err(|e| e.to_string())?;
    if hdr[2] != 1 || hdr[3] != 1 {
        return Err(format!("bad SOURCE_READY header {hdr:?}"));
    }
    let mut port = 0u16;
    let mut i = 0;
    while i + 3 <= body.len() {
        let t = body[i];
        let l = u16::from_be_bytes([body[i + 1], body[i + 2]]) as usize;
        if t == 2 {
            port = u16::from_be_bytes([body[i + 3], body[i + 4]]);
        }
        i += 3 + l;
    }
    println!("[sink] SOURCE_READY ok, RTSP port {port}");
    let mut s = TcpStream::connect(("127.0.0.1", port)).map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    // M1
    let m1 = read_rtsp(&mut s, &mut buf);
    assert!(m1.starts_with("OPTIONS * RTSP/1.0"), "M1 {m1}");
    write!(s, "RTSP/1.0 200 OK\r\nCSeq: {}\r\nPublic: org.wfa.wfd1.0, GET_PARAMETER, SET_PARAMETER\r\n\r\n", cseq(&m1)).unwrap();
    // M2
    write!(s, "OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nRequire: org.wfa.wfd1.0\r\n\r\n").unwrap();
    let r2 = read_rtsp(&mut s, &mut buf);
    assert!(r2.contains("200 OK") && r2.contains("org.wfa.wfd1.0"), "M2 reply {r2}");
    // M3
    let m3 = read_rtsp(&mut s, &mut buf);
    assert!(m3.starts_with("GET_PARAMETER"), "M3 {m3}");
    let caps = format!(
        "wfd_video_formats: 00 00 01 10 0001ffff 1fffffff 00000fff 00 0000 0000 00 none none\r\nwfd_audio_codecs: LPCM 00000003 00, AAC 00000001 00\r\nwfd_client_rtp_ports: RTP/AVP/UDP;unicast {rtp_port} 0 mode=play\r\nwfd_content_protection: none\r\nintel_friendly_name: Loopback Test Sink\r\n"
    );
    write!(s, "RTSP/1.0 200 OK\r\nCSeq: {}\r\nContent-Type: text/parameters\r\nContent-Length: {}\r\n\r\n{caps}", cseq(&m3), caps.len()).unwrap();
    // Optional extra questions (the Miracast R2 list), then M4.
    let four_k = std::env::var_os("LWD_TEST_4K").is_some();
    let m4 = loop {
        let m = read_rtsp(&mut s, &mut buf);
        if !m.starts_with("GET_PARAMETER") {
            break m;
        }
        let body = if four_k && m.contains("wfd2_video_formats") {
            "wfd2_video_formats: 40 01 10 0040 0000000fdeff 00015fffffff 000000000fff 10 0000 001f 11, 01 02 0040 0000000fdeff 00015fffffff 000000000fff 10 0000 001f 11 00\r\nwfd2_audio_codecs: AAC 0000000f 02\r\n"
        } else {
            ""
        };
        println!("[sink] extra question answered ({})", if body.is_empty() { "nothing" } else { "4K list" });
        write!(s, "RTSP/1.0 200 OK\r\nCSeq: {}\r\nContent-Type: text/parameters\r\nContent-Length: {}\r\n\r\n{body}", cseq(&m), body.len()).unwrap();
    };
    println!("[sink] M4 body:\n{}", m4.split("\r\n\r\n").nth(1).unwrap_or(""));
    write!(s, "RTSP/1.0 200 OK\r\nCSeq: {}\r\n\r\n", cseq(&m4)).unwrap();
    // M5
    let m5 = read_rtsp(&mut s, &mut buf);
    assert!(m5.contains("wfd_trigger_method: SETUP"), "M5 {m5}");
    write!(s, "RTSP/1.0 200 OK\r\nCSeq: {}\r\n\r\n", cseq(&m5)).unwrap();
    // M6
    let udp = UdpSocket::bind(("127.0.0.1", rtp_port)).map_err(|e| e.to_string())?;
    write!(s, "SETUP rtsp://127.0.0.1/wfd1.0/streamid=0 RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP/UDP;unicast;client_port={rtp_port}\r\n\r\n").unwrap();
    let r6 = read_rtsp(&mut s, &mut buf);
    assert!(r6.contains("200 OK") && r6.contains("Session:"), "M6 reply {r6}");
    // M7
    write!(s, "PLAY rtsp://127.0.0.1/wfd1.0/streamid=0 RTSP/1.0\r\nCSeq: 3\r\n\r\n").unwrap();
    let r7 = read_rtsp(&mut s, &mut buf);
    assert!(r7.contains("200 OK"), "M7 reply {r7}");
    println!("[sink] handshake M1–M7 complete");

    udp.set_read_timeout(Some(Duration::from_millis(200))).ok();
    let path = std::env::temp_dir().join(format!("lwd-loopback-{}.ts", std::process::id()));
    let mut file = std::fs::File::create(&path).map_err(|e| e.to_string())?;
    let (mut pkts, mut bytes, mut bad) = (0u64, 0u64, 0u64);
    let start = Instant::now();
    let mut p = vec![0u8; 2048];
    while start.elapsed() < run_for {
        if let Ok(n) = udp.recv(&mut p) {
            if n < 12 || p[1] & 0x7f != 33 || (n - 12) % 188 != 0 || p[12] != 0x47 {
                bad += 1;
                continue;
            }
            pkts += 1;
            bytes += (n - 12) as u64;
            file.write_all(&p[12..n]).ok();
        }
    }
    drop(file);
    if bad > 0 {
        return Err(format!("{bad} malformed RTP packets"));
    }
    // Ask the source to stop; expect trigger TEARDOWN then reply.
    let _ = stop_cast.send(());
    s.set_read_timeout(Some(Duration::from_secs(5))).ok();
    let t = read_rtsp(&mut s, &mut buf);
    if t.contains("wfd_trigger_method: TEARDOWN") {
        write!(s, "RTSP/1.0 200 OK\r\nCSeq: {}\r\n\r\n", cseq(&t)).unwrap();
        write!(s, "TEARDOWN rtsp://127.0.0.1/wfd1.0/streamid=0 RTSP/1.0\r\nCSeq: 4\r\n\r\n").unwrap();
        let r = read_rtsp(&mut s, &mut buf);
        assert!(r.contains("200 OK"), "TEARDOWN reply {r}");
        println!("[sink] teardown handshake ok");
    } else {
        println!("[sink] (got {t:?} instead of teardown trigger)");
    }
    Ok((pkts, bytes, path.display().to_string()))
}

pub fn loopback(seconds: u64) -> bool {
    let desktop = display::detect();
    let mons = display::monitors(&desktop);
    let src = mons.iter().find(|m| m.primary).or(mons.first()).map(|m| m.name.clone()).unwrap_or_default();
    println!("Desktop {:?}, duplicating {src}", desktop.label());
    let Some(enc) = crate::stream::probe_encoder() else {
        println!("FAIL: no working encoder");
        return false;
    };
    println!("Encoder: {}", enc.label());
    let mice = TcpListener::bind("127.0.0.1:0").unwrap();
    let mice_port = mice.local_addr().unwrap().port();
    let rtp_port = 19000 + (crate::util::random_u32() % 1000) as u16;
    let (stop_tx, stop_rx) = mpsc::channel();
    let sink = std::thread::spawn(move || fake_sink(mice, rtp_port, Duration::from_secs(seconds), stop_tx));

    let (tx, rx) = mpsc::channel();
    let req = cast::Request {
        target: Target::Network { ip: IpAddr::V4(Ipv4Addr::LOCALHOST), port: mice_port },
        name: "Loopback Test Sink".into(),
        mode: display::Mode::Mirror { source: src },
        prefs: Prefs {
            max_res: if std::env::var_os("LWD_TEST_4K").is_some() { MaxRes::P2160 } else { MaxRes::Auto },
            allow_60fps: false,
            audio: true,
            mice: true,
            want_4k: false,
        },
        encoder: enc,
        desktop,
    };
    let handle = cast::start(req, tx, eframe::egui::Context::default());
    let done = Arc::new(AtomicBool::new(false));
    let kb = Arc::new(AtomicU64::new(0));
    let mut ended_err = None;
    let mut stop_sent = false;
    let deadline = Instant::now() + Duration::from_secs(seconds + 40);
    while Instant::now() < deadline {
        if !stop_sent && stop_rx.try_recv().is_ok() {
            handle.request_stop();
            stop_sent = true;
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(CastEvent::Log(l)) => println!("[source] {l}"),
            Ok(CastEvent::Stage(s)) => println!("[source] stage: {}", s.label()),
            Ok(CastEvent::Live(l)) => kb.store(l.kbps as u64, Ordering::Relaxed),
            Ok(CastEvent::Ended(e)) => {
                ended_err = e;
                done.store(true, Ordering::Relaxed);
                break;
            }
            Err(_) => {}
        }
    }
    let res = sink.join();
    let ok_end = done.load(Ordering::Relaxed);
    match res {
        Ok(Ok((pkts, bytes, path))) => {
            println!("[sink] received {pkts} RTP packets, {:.1} MB, last rate {} kbit/s", bytes as f64 / 1e6, kb.load(Ordering::Relaxed));
            let (_, probe, _) = crate::util::run(
                "ffprobe",
                &["-v", "error", "-show_entries", "stream=codec_name,profile,width,height,r_frame_rate", "-of", "compact", &path],
            );
            println!("[check] ffprobe: {}", probe.trim().replace('\n', " | "));
            let (_, frames, _) = crate::util::run(
                "ffprobe",
                &["-v", "error", "-select_streams", "v", "-count_frames", "-show_entries", "stream=nb_read_frames", "-of", "csv=p=0", &path],
            );
            let nframes: u32 = frames.lines().find_map(|l| l.trim().parse().ok()).unwrap_or(0);
            println!("[check] decodable video frames: {nframes}");
            let _ = std::fs::remove_file(&path);
            let good = pkts > 100 && probe.contains("h264") && nframes > 10 && ok_end && ended_err.is_none();
            println!("{}", if good { "PASS" } else { "FAIL" });
            if let Some(e) = ended_err {
                println!("source ended with error: {e}");
            }
            good
        }
        Ok(Err(e)) => {
            println!("FAIL: sink error: {e}; source error: {ended_err:?}");
            false
        }
        Err(_) => {
            println!("FAIL: sink panicked; source error: {ended_err:?}");
            false
        }
    }
}

/// Add an "extend" virtual screen for a few seconds, check it can be
/// captured, then remove it and confirm the desktop is back as it was.
pub fn extend_test() -> bool {
    let d = display::detect();
    let before = display::monitors(&d);
    let right = before.iter().max_by_key(|m| m.x + m.w as i32).map(|m| m.name.clone()).unwrap_or_default();
    let mut log = |s: String| println!("[display] {s}");
    let mode = display::Mode::Extend { side: display::Side::Right, next_to: right };
    let (mut vd, cap) = match display::create(&d, &mode, 1920, 1080, 30, &mut log) {
        Ok(v) => v,
        Err(e) => {
            println!("FAIL: {e}");
            return false;
        }
    };
    let (_, lm, _) = crate::util::run("xrandr", &["--listmonitors"]);
    println!("[display] monitors while extended:\n{lm}");
    let mut grabbed = false;
    if let display::Capture::Evdi { frames, .. } = &cap {
        let c0 = frames.data.lock().unwrap().count;
        let t0 = Instant::now();
        // Check that X keeps responding while the virtual monitor is on.
        let (xr_ok, _, _) = crate::util::run("timeout", &["5", "xrandr", "--listmonitors"]);
        std::thread::sleep(Duration::from_secs(3));
        let f = frames.data.lock().unwrap();
        let n = f.count - c0;
        let lit = f.pixels.chunks(4).filter(|p| p[0] as u32 + p[1] as u32 + p[2] as u32 > 30).count();
        println!(
            "[display] frames from the virtual monitor: {n} in {:.1}s ({}x{}), {:.0}% non-black; X answered while on: {xr_ok}",
            t0.elapsed().as_secs_f32(),
            f.width,
            f.height,
            100.0 * lit as f64 / (f.pixels.len() / 4).max(1) as f64
        );
        grabbed = n > 20 && xr_ok;
    }
    if let display::Capture::X11 { display, x, y, w, h } = &cap {
        let (ok, _, err) = crate::util::run(
            "ffmpeg",
            &["-hide_banner", "-loglevel", "error", "-f", "x11grab", "-video_size", &format!("{w}x{h}"), "-i", &format!("{display}+{x},{y}"), "-frames:v", "1", "-f", "null", "-"],
        );
        println!("[display] capture of the new screen area: {}", if ok { "ok".to_string() } else { err });
        grabbed = ok;
    }
    std::thread::sleep(Duration::from_secs(3));
    vd.remove(&mut log);
    std::thread::sleep(Duration::from_millis(500));
    let after = display::monitors(&d);
    let restored = after == before;
    println!("[display] restored exactly: {restored}");
    let good = lm.lines().count() > 1 + before.len() && grabbed && restored;
    println!("{}", if good { "PASS" } else { "FAIL" });
    good
}

/// Cast (duplicate the main screen) to a real network receiver for `secs`.
pub fn cast_test(addr: &str, secs: u64) -> bool {
    let r = match crate::scan::manual(addr) {
        Ok(r) => r,
        Err(e) => {
            println!("FAIL: {e}");
            return false;
        }
    };
    let desktop = display::detect();
    let mons = display::monitors(&desktop);
    let src = mons.iter().find(|m| m.primary).or(mons.first()).map(|m| m.name.clone()).unwrap_or_default();
    let Some(enc) = crate::stream::probe_encoder() else {
        println!("FAIL: no encoder");
        return false;
    };
    let (tx, rx) = mpsc::channel();
    let req = cast::Request {
        target: r.target.clone(),
        name: r.name.clone(),
        mode: display::Mode::Mirror { source: src },
        prefs: Prefs { max_res: MaxRes::Auto, allow_60fps: false, audio: true, mice: true, want_4k: false },
        encoder: enc,
        desktop,
    };
    let handle = cast::start(req, tx, eframe::egui::Context::default());
    let mut streaming_since: Option<Instant> = None;
    let mut max_kbps = 0;
    let deadline = Instant::now() + Duration::from_secs(secs + 90);
    let mut err = None;
    while Instant::now() < deadline {
        if streaming_since.map(|t| t.elapsed() > Duration::from_secs(secs)).unwrap_or(false) {
            handle.request_stop();
        }
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(CastEvent::Log(l)) => println!("[cast] {l}"),
            Ok(CastEvent::Stage(s)) => {
                println!("[cast] stage: {}", s.label());
                if s == cast::Stage::Streaming {
                    streaming_since = Some(Instant::now());
                }
            }
            Ok(CastEvent::Live(l)) => max_kbps = max_kbps.max(l.kbps),
            Ok(CastEvent::Ended(e)) => {
                err = e;
                break;
            }
            Err(_) => {}
        }
    }
    println!("peak rate {max_kbps} kbit/s, error: {err:?}");
    streaming_since.is_some() && err.is_none()
}

/// Feed synthetic virtual-monitor frames through the encoder to a local UDP
/// port and check that a decodable stream comes out (no desktop changes).
pub fn feed_test() -> bool {
    use crate::evdi::{Frame, Frames};
    let (w, h) = (1920u32, 1080u32);
    let frames = Arc::new(Frames::new());
    *frames.data.lock().unwrap() = Frame { width: w, height: h, pixels: vec![0; (w * h * 4) as usize], count: 1 };
    let stop = Arc::new(AtomicBool::new(false));
    let (f2, s2) = (frames.clone(), stop.clone());
    let painter = std::thread::spawn(move || {
        let mut t = 0u8;
        while !s2.load(Ordering::Relaxed) {
            {
                let mut f = f2.data.lock().unwrap();
                for (i, px) in f.pixels.chunks_mut(4).enumerate() {
                    px[0] = (i as u32 % w) as u8 ^ t;
                    px[1] = (i as u32 / w) as u8;
                    px[2] = t;
                }
                f.count += 1;
            }
            t = t.wrapping_add(8);
            std::thread::sleep(Duration::from_millis(33));
        }
    });
    let port = 21000 + (crate::util::random_u32() % 1000) as u16;
    let udp = UdpSocket::bind(("127.0.0.1", port)).unwrap();
    udp.set_read_timeout(Some(Duration::from_millis(200))).ok();
    let neg = crate::rtsp::Negotiated {
        width: 1920,
        height: 1080,
        fps: 30,
        h264_high: false,
        level: "4.0",
        aac_audio: false,
        rtp_port: port,
        sink_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        sink_name: None,
        sink_4k: false,
    };
    let enc = crate::stream::probe_encoder().unwrap_or(crate::stream::Encoder::X264);
    let mut st = match crate::stream::start(display::Capture::Evdi { frames, fps: 30 }, &neg, enc) {
        Ok(s) => s,
        Err(e) => {
            println!("FAIL: {e}");
            return false;
        }
    };
    let path = std::env::temp_dir().join(format!("lwd-feed-{}.ts", std::process::id()));
    let mut file = std::fs::File::create(&path).unwrap();
    let start = Instant::now();
    let mut p = vec![0u8; 2048];
    while start.elapsed() < Duration::from_secs(4) {
        if let Ok(n) = udp.recv(&mut p) {
            if n > 12 {
                file.write_all(&p[12..n]).ok();
            }
        }
    }
    st.stop();
    stop.store(true, Ordering::Relaxed);
    let _ = painter.join();
    let p = path.display().to_string();
    let (_, frames_out, _) = crate::util::run(
        "ffprobe",
        &["-v", "error", "-select_streams", "v", "-count_frames", "-show_entries", "stream=nb_read_frames,width,height", "-of", "csv=p=0", &p],
    );
    let _ = std::fs::remove_file(&path);
    println!("[feed] ffprobe: {}", frames_out.trim().replace('\n', " | "));
    let n: u32 = frames_out.lines().find_map(|l| l.split(',').last()?.trim().parse().ok()).unwrap_or(0);
    let ok = n > 60;
    println!("{}", if ok { "PASS" } else { "FAIL" });
    ok
}

/// Ask a real network receiver what it supports (no picture is sent).
pub fn probe_caps(addr: &str) -> bool {
    let r = match crate::scan::manual(addr) {
        Ok(r) => r,
        Err(e) => {
            println!("FAIL: {e}");
            return false;
        }
    };
    let crate::cast::Target::Network { ip, port } = r.target else { return false };
    let listener = match TcpListener::bind(("0.0.0.0", 7236)) {
        Ok(l) => l,
        Err(e) => {
            println!("FAIL: port 7236 busy: {e}");
            return false;
        }
    };
    let mut ctl = None;
    for _ in 0..20 {
        match crate::mice::Control::connect(std::net::SocketAddr::new(ip, port), "Linux (capability check)", crate::util::source_id()) {
            Ok(c) => {
                ctl = Some(c);
                break;
            }
            Err(e) => {
                println!("retry: {e}");
                std::thread::sleep(Duration::from_millis(1500));
            }
        }
    }
    let Some(mut ctl) = ctl else { return false };
    ctl.source_ready(7236).ok();
    listener.set_nonblocking(true).ok();
    let start = Instant::now();
    let stream = loop {
        if let Ok((s, _)) = listener.accept() {
            s.set_nonblocking(false).ok();
            break s;
        }
        if start.elapsed() > Duration::from_secs(30) {
            println!("FAIL: no callback");
            ctl.stop_projection();
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let mut sess = crate::rtsp::Session::new(stream, Box::new(|s| println!("[rtsp] {s}"))).unwrap();
    let params = [
        "wfd_video_formats", "wfd_3d_video_formats", "wfd_audio_codecs", "wfd_client_rtp_ports", "wfd_content_protection",
        "wfd_display_edid", "wfd_coupled_sink", "wfd_uibc_capability", "wfd_standby_resume_capability", "wfd_connector_type",
        "wfd_I2C", "wfd_idr_request_capability", "wfd2_video_formats", "wfd2_audio_codecs", "wfd2_aux_stream_formats",
        "wfd2_buffer_length", "wfd2_display_edid", "wfd2_cta_datablock_collection", "wfd2_idr_request_capability",
        "wfd2_sink_device_type", "wfd2_audio_playback_status", "wfd2_error_report", "microsoft_cursor", "microsoft_rtcp_capability",
        "microsoft_latency_management_capability", "microsoft_format_change_capability", "microsoft_diagnostics_capability",
        "microsoft_video_formats", "microsoft_max_bitrate", "microsoft_multiscreen_projection", "microsoft_audio_mute",
        "microsoft_color_space_conversion", "microsoft_teardown_reason", "intel_friendly_name", "intel_sink_manufacturer_name",
        "intel_sink_model_name", "intel_sink_version", "intel_sink_device_URL", "intel_sink_manufacturer_logo",
    ];
    let res = sess.probe(&params);
    match &res {
        Ok(b) => println!("=== M3 answer ===\n{b}\n=== end ==="),
        Err(e) => println!("probe failed: {e}"),
    }
    sess.teardown();
    ctl.stop_projection();
    res.is_ok()
}
