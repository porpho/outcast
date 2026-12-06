// Outcast — a Miracast sender for Linux.
// A project by Paolo Ciccone, written with Craft Anything.
// Copyright (c) 2026 Paolo Ciccone. Released under the MIT License (see LICENSE).

//! Capture + H.264/AAC encode with ffmpeg (MPEG-TS on stdout), then wrap
//! the transport stream in RTP (payload type 33) and send it over UDP to
//! the receiver, as Miracast requires.

use crate::display::Capture;
use crate::rtsp::Negotiated;
use std::io::{BufRead, BufReader, Read};
use std::net::{SocketAddr, UdpSocket};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoder {
    Nvenc,
    Vaapi,
    X264,
}

impl Encoder {
    pub fn label(&self) -> &'static str {
        match self {
            Encoder::Nvenc => "NVIDIA hardware (NVENC)",
            Encoder::Vaapi => "GPU hardware (VA-API)",
            Encoder::X264 => "Software (x264)",
        }
    }
}

/// Find the best working H.264 encoder by actually trying each one.
pub fn probe_encoder() -> Option<Encoder> {
    if !crate::util::which("ffmpeg") {
        return None;
    }
    let tries: [(Encoder, &[&str]); 3] = [
        (Encoder::Nvenc, &["-c:v", "h264_nvenc"]),
        (Encoder::Vaapi, &["-vaapi_device", "/dev/dri/renderD128", "-vf", "format=nv12,hwupload", "-c:v", "h264_vaapi"]),
        (Encoder::X264, &["-c:v", "libx264"]),
    ];
    for (enc, args) in tries {
        let mut a: Vec<&str> =
            vec!["-hide_banner", "-loglevel", "error", "-nostdin", "-f", "lavfi", "-i", "color=c=black:s=320x240:r=30", "-frames:v", "3"];
        if enc == Encoder::Vaapi {
            // -vaapi_device is a global option and must precede the input.
            a = vec!["-hide_banner", "-loglevel", "error", "-nostdin", "-vaapi_device", "/dev/dri/renderD128", "-f", "lavfi", "-i", "color=c=black:s=320x240:r=30", "-frames:v", "3", "-vf", "format=nv12,hwupload", "-c:v", "h264_vaapi"];
        } else {
            a.extend_from_slice(args);
        }
        a.extend_from_slice(&["-f", "null", "-"]);
        let ok = Command::new("ffmpeg").args(&a).stdout(Stdio::null()).stderr(Stdio::null()).status().map(|s| s.success()).unwrap_or(false);
        if ok {
            return Some(enc);
        }
    }
    None
}

#[derive(Default)]
pub struct Stats {
    pub bytes: AtomicU64,
    pub packets: AtomicU64,
    pub paused: AtomicBool,
    pub last_error: Mutex<Option<String>>,
}

pub struct Streamer {
    children: Vec<Child>,
    stop: Arc<AtomicBool>,
    pump: Option<std::thread::JoinHandle<()>>,
    pub stats: Arc<Stats>,
    pub command_line: String,
    feed_stop: Arc<AtomicBool>,
    feeder: Option<std::thread::JoinHandle<()>>,
}

fn bitrate(n: &Negotiated) -> u32 {
    let px = n.width * n.height * n.fps;
    if px >= 3840 * 2160 * 24 {
        20_000
    } else if px >= 1920 * 1080 * 50 {
        12_000
    } else if px >= 1920 * 1080 * 24 {
        8_000
    } else if px >= 1280 * 720 * 50 {
        6_000
    } else if px >= 1280 * 720 * 24 {
        4_500
    } else {
        2_500
    }
}

pub fn start(capture: Capture, n: &Negotiated, enc: Encoder) -> Result<Streamer, String> {
    let mut children: Vec<Child> = Vec::new();
    let mut args: Vec<String> = ["-hide_banner", "-loglevel", "error", "-nostdin"].iter().map(|s| s.to_string()).collect();
    let fps = n.fps.to_string();
    let mut ffmpeg_stdin = Stdio::null();
    let mut evdi_feed: Option<(Arc<crate::evdi::Frames>, u32, u32, u32)> = None;
    if enc == Encoder::Vaapi {
        args.extend(["-vaapi_device".into(), "/dev/dri/renderD128".into()]);
    }
    match capture {
        Capture::X11 { display, x, y, w, h } => {
            let disp = if display.contains('.') { display } else { format!("{display}.0") };
            args.extend([
                "-thread_queue_size".into(),
                "64".into(),
                "-f".into(),
                "x11grab".into(),
                "-framerate".into(),
                fps.clone(),
                "-video_size".into(),
                format!("{w}x{h}"),
                "-draw_mouse".into(),
                "1".into(),
                "-i".into(),
                format!("{disp}+{x},{y}"),
            ]);
        }
        Capture::Wlr { output } => {
            let mut child = Command::new("wf-recorder")
                .args(["-y", "-o", &output, "-c", "rawvideo", "-x", "yuv420p", "-m", "nut", "-f", "pipe:1"])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("could not start wf-recorder: {e}"))?;
            ffmpeg_stdin = Stdio::from(child.stdout.take().ok_or("wf-recorder gave no output")?);
            children.push(child);
            args.extend(["-thread_queue_size".into(), "64".into(), "-f".into(), "nut".into(), "-i".into(), "pipe:0".into()]);
        }
        Capture::Evdi { frames, fps: efps } => {
            let (w, h) = {
                let f = frames.data.lock().unwrap();
                (f.width.max(2), f.height.max(2))
            };
            ffmpeg_stdin = Stdio::piped();
            evdi_feed = Some((frames, efps, w, h));
            args.extend([
                "-f".into(),
                "rawvideo".into(),
                "-pix_fmt".into(),
                "bgr0".into(),
                "-video_size".into(),
                format!("{w}x{h}"),
                "-framerate".into(),
                efps.to_string(),
                "-i".into(),
                "pipe:0".into(),
            ]);
        }
        Capture::PipeWire { node, fd } => {
            if !crate::util::which("gst-launch-1.0") {
                return Err("capturing a Wayland screen needs GStreamer ('gst-launch-1.0' with the PipeWire plugin); please install it".into());
            }
            let mut src = format!("pipewiresrc path={node} do-timestamp=true keepalive-time=500 always-copy=true");
            let mut cmd = Command::new("gst-launch-1.0");
            if let Some(fd) = fd {
                use std::os::fd::{AsRawFd, IntoRawFd};
                let raw = fd.as_raw_fd();
                src = format!("pipewiresrc fd={raw} path={node} do-timestamp=true keepalive-time=500 always-copy=true");
                let raw = fd.into_raw_fd();
                use std::os::unix::process::CommandExt;
                unsafe {
                    cmd.pre_exec(move || {
                        let flags = libc::fcntl(raw, libc::F_GETFD);
                        libc::fcntl(raw, libc::F_SETFD, flags & !libc::FD_CLOEXEC);
                        Ok(())
                    });
                }
            }
            let pipeline = format!(
                "{src} ! videoconvert ! videoscale ! videorate ! video/x-raw,format=I420,width={w},height={h},framerate={fps}/1 ! fdsink fd=1",
                w = n.width,
                h = n.height
            );
            let mut child = cmd
                .arg("-q")
                .args(pipeline.split(' '))
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("could not start GStreamer: {e}"))?;
            ffmpeg_stdin = Stdio::from(child.stdout.take().ok_or("GStreamer gave no output")?);
            children.push(child);
            args.extend([
                "-f".into(),
                "rawvideo".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
                "-video_size".into(),
                format!("{}x{}", n.width, n.height),
                "-framerate".into(),
                fps.clone(),
                "-i".into(),
                "pipe:0".into(),
            ]);
        }
    }
    if n.aac_audio {
        args.extend(
            ["-thread_queue_size", "1024", "-f", "pulse", "-fragment_size", "3840", "-i", "@DEFAULT_MONITOR@"].iter().map(|s| s.to_string()),
        );
    }
    let (w, h) = (n.width, n.height);
    let fit = format!("scale={w}:{h}:force_original_aspect_ratio=decrease:flags=bicubic,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2,fps={fps}");
    let kb = bitrate(n);
    let profile = if n.h264_high { "high" } else { "baseline" };
    match enc {
        Encoder::Nvenc => {
            args.extend(["-vf".into(), format!("{fit},format=yuv420p")]);
            args.extend(
                [
                    "-c:v", "h264_nvenc", "-preset", "p1", "-tune", "ull", "-zerolatency", "1", "-rc", "cbr", "-bf", "0", "-forced-idr", "1",
                    "-profile:v", profile, "-level:v", n.level,
                ]
                .iter()
                .map(|s| s.to_string()),
            );
        }
        Encoder::Vaapi => {
            args.extend(["-vf".into(), format!("{fit},format=nv12,hwupload")]);
            args.extend(
                ["-c:v", "h264_vaapi", "-bf", "0", "-profile:v", if n.h264_high { "high" } else { "constrained_baseline" }]
                    .iter()
                    .map(|s| s.to_string()),
            );
        }
        Encoder::X264 => {
            args.extend(["-vf".into(), format!("{fit},format=yuv420p")]);
            args.extend(
                [
                    "-c:v", "libx264", "-preset", "ultrafast", "-tune", "zerolatency", "-bf", "0", "-profile:v", profile, "-level:v", n.level,
                    "-x264-params", "repeat-headers=1",
                ]
                .iter()
                .map(|s| s.to_string()),
            );
        }
    }
    args.extend([
        "-b:v".into(),
        format!("{kb}k"),
        "-maxrate".into(),
        format!("{kb}k"),
        "-bufsize".into(),
        format!("{}k", kb / 2),
        "-g".into(),
        fps.clone(),
    ]);
    if n.aac_audio {
        args.extend(["-c:a", "aac", "-b:a", "128k", "-ar", "48000", "-ac", "2"].iter().map(|s| s.to_string()));
    } else {
        args.push("-an".into());
    }
    args.extend(
        [
            "-f", "mpegts", "-mpegts_pmt_start_pid", "0x100", "-mpegts_start_pid", "0x1011", "-pcr_period", "20", "-muxdelay", "0", "-muxpreload",
            "0", "-flush_packets", "1", "pipe:1",
        ]
        .iter()
        .map(|s| s.to_string()),
    );
    let command_line = format!("ffmpeg {}", args.join(" "));

    let mut ff = Command::new("ffmpeg")
        .args(&args)
        .stdin(ffmpeg_stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not start ffmpeg: {e}"))?;
    let mut out = ff.stdout.take().ok_or("ffmpeg gave no output")?;
    let err = ff.stderr.take();
    let feed_stop = Arc::new(AtomicBool::new(false));
    let mut feeder = None;
    if let (Some((frames, efps, w, h)), Some(mut input)) = (evdi_feed, ff.stdin.take()) {
        // Feed the virtual monitor's frames to ffmpeg at a steady rate
        // (repeating the last one when nothing on screen changed).
        let fs = feed_stop.clone();
        feeder = Some(std::thread::spawn(move || {
            use std::io::Write;
            let size = w as usize * h as usize * 4;
            let mut out_frame = vec![0u8; size];
            let period = std::time::Duration::from_micros(1_000_000 / efps.max(1) as u64);
            let mut next = Instant::now();
            while !fs.load(Ordering::Relaxed) {
                {
                    let f = frames.data.lock().unwrap();
                    if f.width == w && f.height == h && f.pixels.len() >= size {
                        out_frame.copy_from_slice(&f.pixels[..size]);
                    } else if f.width > 0 && !f.pixels.is_empty() {
                        // Size changed: copy what fits, top-left aligned.
                        out_frame.iter_mut().for_each(|b| *b = 0);
                        let src_stride = f.width as usize * 4;
                        let rows = (f.height.min(h)) as usize;
                        let cols = (f.width.min(w)) as usize * 4;
                        for r in 0..rows {
                            let s0 = r * src_stride;
                            if s0 + cols <= f.pixels.len() {
                                out_frame[r * w as usize * 4..r * w as usize * 4 + cols].copy_from_slice(&f.pixels[s0..s0 + cols]);
                            }
                        }
                    }
                }
                if input.write_all(&out_frame).is_err() {
                    break;
                }
                next += period;
                let now = Instant::now();
                if next > now {
                    std::thread::sleep(next - now);
                } else {
                    next = now;
                }
            }
        }));
    }
    children.push(ff);

    let stats = Arc::new(Stats::default());
    if let Some(err) = err {
        let st = stats.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                if !line.trim().is_empty() {
                    *st.last_error.lock().unwrap() = Some(line);
                }
            }
        });
    }

    let sock = UdpSocket::bind("0.0.0.0:50000").or_else(|_| UdpSocket::bind("0.0.0.0:0")).map_err(|e| e.to_string())?;
    let dest = SocketAddr::new(n.sink_ip, n.rtp_port);
    let stop = Arc::new(AtomicBool::new(false));
    let (st, stp) = (stats.clone(), stop.clone());
    let pump = std::thread::spawn(move || {
        let start = Instant::now();
        let ssrc = crate::util::random_u32();
        let mut seq: u16 = (crate::util::random_u32() & 0xffff) as u16;
        let mut buf: Vec<u8> = Vec::with_capacity(64 * 1024);
        let mut tmp = vec![0u8; 32 * 1024];
        let mut pkt = vec![0u8; 12 + 7 * 188];
        while !stp.load(Ordering::Relaxed) {
            let n = match out.read(&mut tmp) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            buf.extend_from_slice(&tmp[..n]);
            // Re-align on the TS sync byte if needed.
            if buf.first() != Some(&0x47) {
                if let Some(p) = buf.iter().position(|&b| b == 0x47) {
                    buf.drain(..p);
                } else {
                    buf.clear();
                }
            }
            let mut off = 0;
            while buf.len() - off >= 188 {
                let count = ((buf.len() - off) / 188).min(7);
                let len = count * 188;
                let ts = (start.elapsed().as_micros() as u64 * 9 / 100) as u32;
                pkt[0] = 0x80;
                pkt[1] = 33;
                pkt[2..4].copy_from_slice(&seq.to_be_bytes());
                pkt[4..8].copy_from_slice(&ts.to_be_bytes());
                pkt[8..12].copy_from_slice(&ssrc.to_be_bytes());
                pkt[12..12 + len].copy_from_slice(&buf[off..off + len]);
                if !st.paused.load(Ordering::Relaxed) {
                    if sock.send_to(&pkt[..12 + len], dest).is_ok() {
                        st.bytes.fetch_add(len as u64, Ordering::Relaxed);
                        st.packets.fetch_add(1, Ordering::Relaxed);
                    }
                    seq = seq.wrapping_add(1);
                }
                off += len;
            }
            buf.drain(..off);
        }
    });

    Ok(Streamer { children, stop, pump: Some(pump), stats, command_line, feed_stop, feeder })
}

impl Streamer {
    /// Is the encoder still running?
    pub fn alive(&mut self) -> bool {
        self.children.iter_mut().all(|c| matches!(c.try_wait(), Ok(None)))
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.feed_stop.store(true, Ordering::Relaxed);
        for c in self.children.iter_mut().rev() {
            unsafe {
                libc::kill(c.id() as i32, libc::SIGTERM);
            }
        }
        let deadline = Instant::now() + std::time::Duration::from_millis(1500);
        for c in self.children.iter_mut() {
            while Instant::now() < deadline {
                if let Ok(Some(_)) = c.try_wait() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            let _ = c.kill();
            let _ = c.wait();
        }
        if let Some(p) = self.pump.take() {
            let _ = p.join();
        }
        if let Some(f) = self.feeder.take() {
            let _ = f.join();
        }
    }
}

impl Drop for Streamer {
    fn drop(&mut self) {
        if self.pump.is_some() {
            self.stop();
        }
    }
}
