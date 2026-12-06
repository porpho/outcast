// Outcast — a Miracast sender for Linux.
// A project by Paolo Ciccone, written with Craft Anything.
// Copyright (c) 2026 Paolo Ciccone. Released under the MIT License (see LICENSE).

//! Miracast over the network needs the receiver to connect *back* to this
//! computer (TCP 7236). A firewall that drops incoming connections stops
//! that silently, so we detect common firewalls and offer to open the port
//! for the local network only (through the system's password prompt).

use crate::util::{run, which};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Ufw,
    Firewalld,
}

impl Kind {
    pub fn label(&self) -> &'static str {
        match self {
            Kind::Ufw => "ufw",
            Kind::Firewalld => "firewalld",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Status {
    pub kind: Option<Kind>,
    /// We already opened the port earlier (remembered in our settings).
    pub opened: bool,
}

fn marker() -> std::path::PathBuf {
    crate::util::config_dir().join("firewall-opened")
}

pub fn detect() -> Status {
    let ufw_on = std::fs::read_to_string("/etc/ufw/ufw.conf")
        .map(|s| s.lines().any(|l| l.trim().eq_ignore_ascii_case("ENABLED=yes")))
        .unwrap_or(false);
    let ufw_present = which("ufw") || std::path::Path::new("/usr/sbin/ufw").exists() || std::path::Path::new("/sbin/ufw").exists();
    let kind = if ufw_on && ufw_present {
        Some(Kind::Ufw)
    } else if run("systemctl", &["is-active", "--quiet", "firewalld"]).0 {
        Some(Kind::Firewalld)
    } else {
        None
    };
    Status { kind, opened: marker().exists() }
}

/// Local networks as CIDR strings, e.g. "192.168.50.0/24".
fn local_networks() -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    if let Ok(list) = if_addrs::get_if_addrs() {
        for i in list {
            if i.is_loopback() || ["docker", "veth", "br-", "virbr", "tailscale"].iter().any(|p| i.name.starts_with(p)) {
                continue;
            }
            if let if_addrs::IfAddr::V4(a) = &i.addr {
                let mask = u32::MAX.checked_shl(32 - a.prefixlen as u32).unwrap_or(0);
                let net = std::net::Ipv4Addr::from(u32::from(a.ip) & mask);
                let s = format!("{net}/{}", a.prefixlen);
                if !v.contains(&s) {
                    v.push(s);
                }
            }
        }
    }
    v
}

/// Open TCP 7236 (and the RTP/RTCP ports) for the local networks. Asks for
/// the administrator password through pkexec. Blocks until done.
pub fn open(kind: Kind) -> Result<String, String> {
    if !which("pkexec") {
        return Err("pkexec is not installed, so the firewall cannot be changed from here".into());
    }
    let nets = local_networks();
    if nets.is_empty() {
        return Err("no local network found".into());
    }
    let script = match kind {
        Kind::Ufw => nets
            .iter()
            .map(|n| {
                format!(
                    "ufw allow proto tcp from {n} to any port 7236:7249 comment 'Miracast control' && ufw allow proto udp from {n} to any port 50000:50001 comment 'Miracast stream'"
                )
            })
            .collect::<Vec<_>>()
            .join(" && "),
        Kind::Firewalld => {
            let mut s = String::new();
            for n in &nets {
                s.push_str(&format!(
                    "firewall-cmd --permanent --add-rich-rule='rule family=ipv4 source address={n} port port=7236-7249 protocol=tcp accept' && \
                     firewall-cmd --permanent --add-rich-rule='rule family=ipv4 source address={n} port port=50000-50001 protocol=udp accept' && "
                ));
            }
            s.push_str("firewall-cmd --reload");
            s
        }
    };
    let (ok, out, err) = run("pkexec", &["sh", "-c", &script]);
    if ok {
        let _ = std::fs::create_dir_all(crate::util::config_dir());
        let _ = std::fs::write(marker(), nets.join("\n"));
        Ok(format!("Firewall now lets displays on {} connect to this computer", nets.join(", ")))
    } else {
        let e = format!("{} {}", out.trim(), err.trim());
        Err(if e.contains("dismissed") || e.contains("Not authorized") || e.contains("126") {
            "the password prompt was cancelled".into()
        } else {
            format!("could not change the firewall: {}", e.trim())
        })
    }
}
