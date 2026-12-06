// Outcast — a Miracast sender for Linux.
// A project by Paolo Ciccone, written with Craft Anything.
// Copyright (c) 2026 Paolo Ciccone. Released under the MIT License (see LICENSE).

//! Background work for the window: the system check and receiver searches.

use crate::cast::Target;
use crate::display::Desktop;
use crate::p2p::{self, P2pStatus};
use crate::stream::{self, Encoder};
use eframe::egui;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::mpsc::Sender;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Via {
    Network,
    WifiDirect,
    Manual,
}

#[derive(Clone, Debug)]
pub struct Receiver {
    pub id: String,
    pub name: String,
    pub via: Via,
    pub address: String,
    pub detail: String,
    pub strength: Option<u8>,
    pub target: Target,
}

#[derive(Clone, Debug)]
pub struct SysInfo {
    /// Ok if "Extend" can create a real virtual screen; Err(reason) if a one-time setup is needed.
    pub extend: Result<(), String>,
    pub firewall: crate::firewall::Status,
    pub ffmpeg: bool,
    pub encoder: Option<Encoder>,
    pub p2p: P2pStatus,
    pub p2p_device: Option<String>,
    pub interfaces: Vec<(String, Ipv4Addr)>,
    pub leftover: Option<String>,
    pub missing: Vec<String>,
}

pub enum Msg {
    Sys(SysInfo),
    NetworkScan(Vec<Receiver>),
    /// Receivers found by checking the Miracast port directly.
    PortScan(Vec<Receiver>),
    Firewall(Result<String, String>),
    VirtSetup(Result<(), String>),
    P2pScan(Result<Vec<Receiver>, String>),
}

pub fn system_check(desktop: Desktop, tx: Sender<Msg>, ctx: egui::Context) {
    std::thread::spawn(move || {
        let ffmpeg = crate::util::which("ffmpeg");
        let (p2p, p2p_device) = p2p::status();
        let leftover = if matches!(desktop, Desktop::X11 { .. }) { crate::display::leftover() } else { None };
        let mut missing = Vec::new();
        if !ffmpeg {
            missing.push("ffmpeg (video encoder)".to_string());
        }
        match desktop {
            Desktop::X11 { .. } if !crate::util::which("xrandr") => missing.push("xrandr (screen setup)".into()),
            Desktop::Sway | Desktop::Hyprland if !crate::util::which("wf-recorder") => {
                missing.push("wf-recorder (screen capture)".into())
            }
            Desktop::Gnome | Desktop::Kde | Desktop::OtherWayland if !crate::util::which("gst-launch-1.0") => {
                missing.push("GStreamer with PipeWire plugin (screen capture)".into())
            }
            _ => {}
        }
        // Show what we know so far, then probe the encoder (takes a moment).
        let mut info = SysInfo { extend: crate::display::extend_support(&desktop), firewall: crate::firewall::detect(), ffmpeg, encoder: None, p2p, p2p_device, interfaces: crate::mdns::interfaces(), leftover, missing };
        let _ = tx.send(Msg::Sys(info.clone()));
        ctx.request_repaint();
        info.encoder = stream::probe_encoder();
        let _ = tx.send(Msg::Sys(info));
        ctx.request_repaint();
    });
}

/// `sweep`: also check the Miracast port on every local address (done at
/// start-up and when the person asks; not on the quiet automatic refresh, so
/// adapters are not poked every few seconds).
pub fn scan_network(tx: Sender<Msg>, ctx: egui::Context, sweep: bool) {
    std::thread::spawn(move || {
        // Search two ways at once: mDNS announcements, and a direct check of
        // the Miracast-over-network port for receivers that never announce.
        let swept = sweep.then(|| std::thread::spawn(crate::sweep::sweep));
        let found = crate::mdns::browse(Duration::from_millis(3200));
        let list: Vec<Receiver> = found
            .into_iter()
            .map(|f| {
                let detail = f
                    .txt
                    .iter()
                    .find(|t| t.to_lowercase().starts_with("container_id="))
                    .map(|_| "Miracast over your network".to_string())
                    .unwrap_or_else(|| "Miracast over your network".into());
                Receiver {
                    id: format!("net:{}:{}", f.ip, f.port),
                    name: f.friendly.clone(),
                    via: Via::Network,
                    address: format!("{} · via {}", f.ip, f.via_iface),
                    detail,
                    strength: None,
                    target: Target::Network { ip: IpAddr::V4(f.ip), port: f.port },
                }
            })
            .collect();
        let _ = tx.send(Msg::NetworkScan(list.clone()));
        ctx.request_repaint();
        let Some(swept) = swept else { return };
        let mut ports = Vec::new();
        for h in swept.join().unwrap_or_default() {
            if list.iter().any(|r| matches!(r.target, Target::Network { ip, .. } if ip == IpAddr::V4(h.ip))) {
                continue;
            }
            let ms = h.mac.as_deref().map(crate::sweep::is_microsoft).unwrap_or(false);
            ports.push(Receiver {
                id: format!("net:{}:{}", h.ip, crate::sweep::MICE_PORT),
                name: h.name.clone(),
                via: Via::Network,
                address: format!("{} · via {}", h.ip, h.iface),
                detail: if ms { "Miracast over your network (Microsoft adapter)".into() } else { "Miracast over your network".into() },
                strength: None,
                target: Target::Network { ip: IpAddr::V4(h.ip), port: crate::sweep::MICE_PORT },
            });
        }
        let _ = tx.send(Msg::PortScan(ports));
        ctx.request_repaint();
    });
}

pub fn scan_p2p(device: String, tx: Sender<Msg>, ctx: egui::Context) {
    std::thread::spawn(move || {
        let r = p2p::find(&device, 12)
            .map(|peers| {
                peers
                    .into_iter()
                    .map(|p| Receiver {
                        id: format!("p2p:{}", p.mac),
                        name: p.name.clone(),
                        via: Via::WifiDirect,
                        address: p.mac.clone(),
                        detail: format!("Wi-Fi Direct {}", p.role),
                        strength: Some(p.strength),
                        target: Target::WifiDirect(p),
                    })
                    .collect()
            })
            .map_err(|e| e.to_string());
        let _ = tx.send(Msg::P2pScan(r));
        ctx.request_repaint();
    });
}

/// A receiver typed in by hand ("192.168.1.20" or "192.168.1.20:7250").
pub fn manual(addr: &str) -> Result<Receiver, String> {
    let addr = addr.trim();
    let (host, port) = match addr.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().map_err(|_| "the port after ':' must be a number")?),
        None => (addr, 7250),
    };
    let ip: IpAddr = match host.parse() {
        Ok(ip) => ip,
        Err(_) => {
            use std::net::ToSocketAddrs;
            (host, port)
                .to_socket_addrs()
                .ok()
                .and_then(|mut a| a.next())
                .map(|a| a.ip())
                .ok_or("that is not an IP address or a name this computer can find")?
        }
    };
    Ok(Receiver {
        id: format!("net:{ip}:{port}"),
        name: host.to_string(),
        via: Via::Manual,
        address: format!("{ip}:{port}"),
        detail: "Added by address".into(),
        strength: None,
        target: Target::Network { ip, port },
    })
}

pub fn open_firewall(kind: crate::firewall::Kind, tx: Sender<Msg>, ctx: egui::Context) {
    std::thread::spawn(move || {
        let r = crate::firewall::open(kind);
        let _ = tx.send(Msg::Firewall(r));
        ctx.request_repaint();
    });
}

/// One-time install of the virtual display driver (asks for the password).
pub fn setup_virtual_displays(desktop: Desktop, tx: Sender<Msg>, ctx: egui::Context) {
    std::thread::spawn(move || {
        let r = match crate::evdi::setup() {
            Ok(()) => crate::display::extend_support(&desktop),
            Err(e) => Err(e),
        };
        let _ = tx.send(Msg::VirtSetup(r));
        ctx.request_repaint();
    });
}
