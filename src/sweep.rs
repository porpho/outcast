// Outcast — a Miracast sender for Linux.
// A project by Paolo Ciccone, written with Craft Anything.
// Copyright (c) 2026 Paolo Ciccone. Released under the MIT License (see LICENSE).

//! Fallback receiver search: some receivers (for example Microsoft's
//! Wireless Display Adapter) accept "Miracast over the network" on TCP port
//! 7250 but never answer mDNS. We find them by trying that port on every
//! address of the local networks (quick, parallel, connect-only).

use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const MICE_PORT: u16 = 7250;

#[derive(Clone, Debug)]
pub struct Hit {
    pub ip: Ipv4Addr,
    pub iface: String,
    pub mac: Option<String>,
    pub name: String,
}

/// Networks worth sweeping: real LAN interfaces, at most /22 (1022 hosts).
fn networks() -> Vec<(String, Ipv4Addr, u8)> {
    let mut v = Vec::new();
    if let Ok(list) = if_addrs::get_if_addrs() {
        for i in list {
            let n = &i.name;
            if i.is_loopback()
                || ["veth", "docker", "br-", "virbr", "tailscale", "tun", "wg", "zt", "vmnet", "vboxnet"].iter().any(|p| n.starts_with(p))
            {
                continue;
            }
            if let if_addrs::IfAddr::V4(a) = &i.addr {
                if a.prefixlen >= 22 && a.prefixlen < 31 {
                    v.push((n.clone(), a.ip, a.prefixlen));
                }
            }
        }
    }
    v
}

/// MAC address for an IP from the kernel's neighbour table.
pub fn mac_of(ip: Ipv4Addr) -> Option<String> {
    let arp = std::fs::read_to_string("/proc/net/arp").ok()?;
    arp.lines().skip(1).find_map(|l| {
        let t: Vec<&str> = l.split_whitespace().collect();
        (t.len() >= 4 && t[0] == ip.to_string() && t[3] != "00:00:00:00:00:00").then(|| t[3].to_lowercase())
    })
}

/// Address blocks registered to Microsoft (used only to name the device).
const MICROSOFT_OUI: &[&str] = &[
    "00:03:ff", "00:0d:3a", "00:12:5a", "00:15:5d", "00:17:fa", "00:1d:d8", "00:22:48", "00:25:ae", "00:50:f2", "28:18:78", "30:59:b7",
    "38:56:3d", "48:50:73", "4c:3b:df", "50:1a:c5", "58:82:a8", "60:45:bd", "6c:5d:3a", "70:bc:10", "7c:1e:52", "7c:ed:8d", "84:63:d6",
    "98:5f:d3", "b4:0e:de", "b8:31:b5", "bc:83:85", "c0:33:5e", "c4:9d:ed", "c8:3f:26", "d4:8f:33", "dc:98:40", "e4:2a:ac", "ec:59:e7",
    "f0:1d:bc",
];

pub fn is_microsoft(mac: &str) -> bool {
    MICROSOFT_OUI.iter().any(|o| mac.starts_with(o))
}

fn probe(ip: Ipv4Addr, timeout: Duration) -> bool {
    TcpStream::connect_timeout(&SocketAddr::from((ip, MICE_PORT)), timeout)
        .map(|s| {
            let _ = s.shutdown(std::net::Shutdown::Both);
        })
        .is_ok()
}

/// Try port 7250 on every host of the local networks. Takes ~2 s for a /24.
pub fn sweep() -> Vec<Hit> {
    let mut targets: Vec<(Ipv4Addr, String)> = Vec::new();
    let mut own: Vec<Ipv4Addr> = Vec::new();
    for (iface, ip, prefix) in networks() {
        own.push(ip);
        let mask = u32::MAX << (32 - prefix as u32);
        let base = u32::from(ip) & mask;
        let count = 1u32 << (32 - prefix as u32);
        for h in 1..count - 1 {
            let t = Ipv4Addr::from(base | h);
            if !targets.iter().any(|(x, _)| *x == t) {
                targets.push((t, iface.clone()));
            }
        }
    }
    targets.retain(|(t, _)| !own.contains(t));
    let hits = Arc::new(Mutex::new(Vec::new()));
    for chunk in targets.chunks(128) {
        let handles: Vec<_> = chunk
            .iter()
            .cloned()
            .map(|(ip, iface)| {
                let hits = hits.clone();
                std::thread::spawn(move || {
                    if probe(ip, Duration::from_millis(450)) {
                        hits.lock().unwrap().push((ip, iface));
                    }
                })
            })
            .collect();
        for h in handles {
            let _ = h.join();
        }
    }
    let mut out: Vec<Hit> = hits
        .lock()
        .unwrap()
        .iter()
        .map(|(ip, iface)| {
            let mac = mac_of(*ip);
            let name = match &mac {
                Some(m) if is_microsoft(m) => "Microsoft Wireless Display Adapter".to_string(),
                _ => format!("Wireless display ({ip})"),
            };
            Hit { ip: *ip, iface: iface.clone(), mac, name }
        })
        .collect();
    out.sort_by_key(|h| h.ip);
    out
}
