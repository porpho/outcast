// Outcast — a Miracast sender for Linux.
// A project by Paolo Ciccone, written with Craft Anything.
// Copyright (c) 2026 Paolo Ciccone. Released under the MIT License (see LICENSE).

//! Wi-Fi Direct (Wi-Fi P2P) discovery and connection through NetworkManager's
//! D-Bus API. This is the "classic" Miracast path used by TVs and dongles.

use std::collections::HashMap;
use std::time::{Duration, Instant};
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedObjectPath, Value};

const NM: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const DEV_IFACE: &str = "org.freedesktop.NetworkManager.Device";
const P2P_IFACE: &str = "org.freedesktop.NetworkManager.Device.WifiP2P";
const PEER_IFACE: &str = "org.freedesktop.NetworkManager.WifiP2PPeer";
const ACTIVE_IFACE: &str = "org.freedesktop.NetworkManager.Connection.Active";

const TYPE_WIFI: u32 = 2;
const TYPE_WIFI_P2P: u32 = 30;

/// Our own WFD information element: we are a source, session available,
/// RTSP control port 7236, 50 Mbit/s max throughput.
pub fn source_wfd_ies(port: u16) -> Vec<u8> {
    let p = port.to_be_bytes();
    vec![0x00, 0x00, 0x06, 0x00, 0x10, p[0], p[1], 0x00, 0x32]
}

#[derive(Clone, Debug)]
pub struct Peer {
    pub path: String,
    pub device_path: String,
    pub name: String,
    pub mac: String,
    pub strength: u8,
    pub role: &'static str,
}

#[derive(Clone, Debug)]
pub enum P2pStatus {
    /// No NetworkManager / no system bus.
    NoNetworkManager(String),
    /// Wi-Fi present, but its driver offers no Wi-Fi Direct.
    Unsupported { wifi: Vec<(String, String)> },
    Ready { iface: String },
}

fn conn() -> zbus::Result<Connection> {
    Connection::system()
}

fn proxy<'a>(c: &'a Connection, path: &'a str, iface: &'a str) -> zbus::Result<Proxy<'a>> {
    Proxy::new(c, NM, path.to_string(), iface)
}

fn devices(c: &Connection) -> zbus::Result<Vec<OwnedObjectPath>> {
    let nm = proxy(c, NM_PATH, NM)?;
    nm.call("GetDevices", &())
}

/// Find out whether Wi-Fi Direct is usable and on which device.
pub fn status() -> (P2pStatus, Option<String>) {
    let c = match conn() {
        Ok(c) => c,
        Err(e) => return (P2pStatus::NoNetworkManager(e.to_string()), None),
    };
    let devs = match devices(&c) {
        Ok(d) => d,
        Err(e) => return (P2pStatus::NoNetworkManager(e.to_string()), None),
    };
    let mut wifi = Vec::new();
    for d in devs {
        let Ok(p) = proxy(&c, d.as_str(), DEV_IFACE) else { continue };
        let t: u32 = p.get_property("DeviceType").unwrap_or(0);
        let iface: String = p.get_property("Interface").unwrap_or_default();
        if t == TYPE_WIFI_P2P {
            return (P2pStatus::Ready { iface }, Some(d.as_str().to_string()));
        }
        if t == TYPE_WIFI {
            let drv: String = p.get_property("Driver").unwrap_or_default();
            wifi.push((iface, drv));
        }
    }
    (P2pStatus::Unsupported { wifi }, None)
}

fn wfd_role(ies: &[u8]) -> Option<&'static str> {
    let mut i = 0;
    while i + 3 <= ies.len() {
        let id = ies[i];
        let len = u16::from_be_bytes([ies[i + 1], ies[i + 2]]) as usize;
        if id == 0 && len >= 2 && i + 5 <= ies.len() {
            let info = u16::from_be_bytes([ies[i + 3], ies[i + 4]]);
            return Some(match info & 3 {
                0 => "source",
                1 => "display",
                2 => "secondary display",
                _ => "dual-role",
            });
        }
        i += 3 + len;
    }
    None
}

/// Run a Wi-Fi Direct search for `secs` seconds and return Miracast sinks.
pub fn find(device_path: &str, secs: u32) -> zbus::Result<Vec<Peer>> {
    let c = conn()?;
    let dev = proxy(&c, device_path, P2P_IFACE)?;
    let mut opts: HashMap<&str, Value> = HashMap::new();
    opts.insert("timeout", Value::from(secs as i32));
    let _: () = dev.call("StartFind", &(opts,))?;
    std::thread::sleep(Duration::from_secs(secs.min(8) as u64));
    peers(&c, device_path)
}

fn peers(c: &Connection, device_path: &str) -> zbus::Result<Vec<Peer>> {
    let dev = proxy(c, device_path, P2P_IFACE)?;
    let list: Vec<OwnedObjectPath> = dev.get_property("Peers")?;
    let mut out = Vec::new();
    for p in list {
        let Ok(pp) = proxy(c, p.as_str(), PEER_IFACE) else { continue };
        let ies: Vec<u8> = pp.get_property("WfdIEs").unwrap_or_default();
        let Some(role) = wfd_role(&ies) else { continue };
        if role == "source" {
            continue;
        }
        let name: String = pp.get_property("Name").unwrap_or_default();
        out.push(Peer {
            path: p.as_str().to_string(),
            device_path: device_path.to_string(),
            name: if name.is_empty() { "Wireless display".into() } else { name },
            mac: pp.get_property("HwAddress").unwrap_or_default(),
            strength: pp.get_property("Strength").unwrap_or(0),
            role,
        });
    }
    Ok(out)
}

/// An active Wi-Fi Direct link; dropping it does nothing, call `disconnect`.
pub struct Link {
    c: Connection,
    active: OwnedObjectPath,
}

/// Form a Wi-Fi Direct group with the peer. Blocks until the link is up.
pub fn connect(peer: &Peer, rtsp_port: u16, cancel: &dyn Fn() -> bool) -> Result<Link, String> {
    let c = conn().map_err(|e| e.to_string())?;
    let mut con: HashMap<&str, Value> = HashMap::new();
    con.insert("type", Value::from("wifi-p2p"));
    con.insert("id", Value::from(format!("Miracast {}", peer.name)));
    con.insert("autoconnect", Value::from(false));
    let mut p2p: HashMap<&str, Value> = HashMap::new();
    p2p.insert("peer", Value::from(peer.mac.clone()));
    p2p.insert("wfd-ies", Value::from(source_wfd_ies(rtsp_port)));
    let mut ip4: HashMap<&str, Value> = HashMap::new();
    ip4.insert("method", Value::from("auto"));
    let mut ip6: HashMap<&str, Value> = HashMap::new();
    ip6.insert("method", Value::from("ignore"));
    let mut settings: HashMap<&str, HashMap<&str, Value>> = HashMap::new();
    settings.insert("connection", con);
    settings.insert("wifi-p2p", p2p);
    settings.insert("ipv4", ip4);
    settings.insert("ipv6", ip6);
    let mut opts: HashMap<&str, Value> = HashMap::new();
    opts.insert("persist", Value::from("volatile"));
    let dev = OwnedObjectPath::try_from(peer.device_path.clone()).map_err(|e| e.to_string())?;
    let spec = OwnedObjectPath::try_from(peer.path.clone()).map_err(|e| e.to_string())?;
    let active = {
        let nm = proxy(&c, NM_PATH, NM).map_err(|e| e.to_string())?;
        let (_path, active, _res): (OwnedObjectPath, OwnedObjectPath, HashMap<String, zbus::zvariant::OwnedValue>) = nm
            .call("AddAndActivateConnection2", &(settings, dev, spec, opts))
            .map_err(|e| format!("NetworkManager refused the Wi-Fi Direct link: {e}"))?;
        active
    };
    let link = Link { c, active };
    let start = Instant::now();
    loop {
        if cancel() {
            link.disconnect();
            return Err("cancelled".into());
        }
        let state = {
            let ac = proxy(&link.c, link.active.as_str(), ACTIVE_IFACE).map_err(|e| e.to_string())?;
            ac.get_property::<u32>("State")
        };
        match state {
            Ok(2) => return Ok(link),
            Ok(3) | Ok(4) | Err(_) => return Err("the display rejected the Wi-Fi Direct link".into()),
            _ => {}
        }
        if start.elapsed() > Duration::from_secs(60) {
            link.disconnect();
            return Err("timed out forming the Wi-Fi Direct link".into());
        }
        std::thread::sleep(Duration::from_millis(400));
    }
}

impl Link {
    pub fn disconnect(&self) {
        if let Ok(nm) = proxy(&self.c, NM_PATH, NM) {
            let _: zbus::Result<()> = nm.call("DeactivateConnection", &(self.active.clone(),));
        }
    }
}
