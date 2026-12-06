// Outcast — a Miracast sender for Linux.
// A project by Paolo Ciccone, written with Craft Anything.
// Copyright (c) 2026 Paolo Ciccone. Released under the MIT License (see LICENSE).

//! Minimal mDNS / DNS-SD browser used to find "Miracast over Infrastructure"
//! receivers (they advertise `_display._tcp.local`, normally on TCP port 7250).
//!
//! We send "legacy unicast" queries from an ephemeral port on every IPv4
//! interface, so responders answer straight back to us and we never need to
//! share port 5353 with avahi.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant};

const SERVICE: &str = "_display._tcp.local";
const MDNS_ADDR: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);

const T_A: u16 = 1;
const T_PTR: u16 = 12;
const T_TXT: u16 = 16;
const T_SRV: u16 = 33;

#[derive(Clone, Debug)]
pub struct Found {
    pub instance: String,
    pub friendly: String,
    pub ip: Ipv4Addr,
    pub port: u16,
    pub txt: Vec<String>,
    pub via_iface: String,
}

#[derive(Debug)]
enum Rdata {
    Ptr(String),
    Srv { port: u16, target: String },
    Txt(Vec<String>),
    A(Ipv4Addr),
    Other,
}

#[derive(Debug)]
struct Record {
    name: String,
    rtype: u16,
    data: Rdata,
}

fn encode_name(out: &mut Vec<u8>, name: &str) {
    for label in name.trim_end_matches('.').split('.') {
        out.push(label.len() as u8);
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0);
}

fn build_query(id: u16, questions: &[(String, u16)]) -> Vec<u8> {
    let mut p = Vec::with_capacity(64);
    p.extend_from_slice(&id.to_be_bytes());
    p.extend_from_slice(&0u16.to_be_bytes()); // flags: standard query
    p.extend_from_slice(&(questions.len() as u16).to_be_bytes());
    p.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    for (name, qtype) in questions {
        encode_name(&mut p, name);
        p.extend_from_slice(&qtype.to_be_bytes());
        p.extend_from_slice(&1u16.to_be_bytes()); // IN
    }
    p
}

fn read_name(pkt: &[u8], mut pos: usize) -> Option<(String, usize)> {
    let mut labels: Vec<String> = Vec::new();
    let mut end_pos: Option<usize> = None;
    let mut jumps = 0;
    loop {
        let len = *pkt.get(pos)? as usize;
        if len == 0 {
            if end_pos.is_none() {
                end_pos = Some(pos + 1);
            }
            break;
        }
        if len & 0xC0 == 0xC0 {
            let ptr = ((len & 0x3F) << 8) | *pkt.get(pos + 1)? as usize;
            if end_pos.is_none() {
                end_pos = Some(pos + 2);
            }
            jumps += 1;
            if jumps > 32 {
                return None;
            }
            pos = ptr;
            continue;
        }
        let label = pkt.get(pos + 1..pos + 1 + len)?;
        labels.push(String::from_utf8_lossy(label).into_owned());
        pos += 1 + len;
    }
    Some((labels.join("."), end_pos?))
}

fn parse_packet(pkt: &[u8]) -> Vec<Record> {
    let mut out = Vec::new();
    if pkt.len() < 12 {
        return out;
    }
    let flags = u16::from_be_bytes([pkt[2], pkt[3]]);
    if flags & 0x8000 == 0 {
        return out; // not a response
    }
    let qd = u16::from_be_bytes([pkt[4], pkt[5]]) as usize;
    let total = u16::from_be_bytes([pkt[6], pkt[7]]) as usize
        + u16::from_be_bytes([pkt[8], pkt[9]]) as usize
        + u16::from_be_bytes([pkt[10], pkt[11]]) as usize;
    let mut pos = 12;
    for _ in 0..qd {
        let Some((_, p)) = read_name(pkt, pos) else { return out };
        pos = p + 4;
    }
    for _ in 0..total {
        let Some((name, p)) = read_name(pkt, pos) else { return out };
        pos = p;
        if pos + 10 > pkt.len() {
            return out;
        }
        let rtype = u16::from_be_bytes([pkt[pos], pkt[pos + 1]]);
        let rdlen = u16::from_be_bytes([pkt[pos + 8], pkt[pos + 9]]) as usize;
        let rd_start = pos + 10;
        let rd_end = rd_start + rdlen;
        if rd_end > pkt.len() {
            return out;
        }
        let data = match rtype {
            T_PTR => read_name(pkt, rd_start).map(|(n, _)| Rdata::Ptr(n)).unwrap_or(Rdata::Other),
            T_SRV if rdlen >= 7 => {
                let port = u16::from_be_bytes([pkt[rd_start + 4], pkt[rd_start + 5]]);
                read_name(pkt, rd_start + 6)
                    .map(|(t, _)| Rdata::Srv { port, target: t })
                    .unwrap_or(Rdata::Other)
            }
            T_TXT => {
                let mut v = Vec::new();
                let mut i = rd_start;
                while i < rd_end {
                    let l = pkt[i] as usize;
                    if i + 1 + l > rd_end {
                        break;
                    }
                    if l > 0 {
                        v.push(String::from_utf8_lossy(&pkt[i + 1..i + 1 + l]).into_owned());
                    }
                    i += 1 + l;
                }
                Rdata::Txt(v)
            }
            T_A if rdlen == 4 => Rdata::A(Ipv4Addr::new(
                pkt[rd_start],
                pkt[rd_start + 1],
                pkt[rd_start + 2],
                pkt[rd_start + 3],
            )),
            _ => Rdata::Other,
        };
        out.push(Record { name, rtype, data });
        pos = rd_end;
    }
    out
}

fn lc(s: &str) -> String {
    s.trim_end_matches('.').to_ascii_lowercase()
}

/// IPv4 interfaces worth querying (name, address).
pub fn interfaces() -> Vec<(String, Ipv4Addr)> {
    let mut v = Vec::new();
    if let Ok(list) = if_addrs::get_if_addrs() {
        for i in list {
            if i.is_loopback() {
                continue;
            }
            if let std::net::IpAddr::V4(ip) = i.ip() {
                let n = i.name.clone();
                if n.starts_with("veth") || n.starts_with("docker") || n.starts_with("br-") {
                    continue;
                }
                v.push((n, ip));
            }
        }
    }
    v
}

/// Browse for `_display._tcp` receivers for roughly `duration`.
pub fn browse(duration: Duration) -> Vec<Found> {
    browse_service(SERVICE, duration)
}

/// Browse any DNS-SD service type (e.g. "_display._tcp.local").
pub fn browse_service(service: &str, duration: Duration) -> Vec<Found> {
    let ifaces = interfaces();
    let mut socks: Vec<(String, UdpSocket)> = Vec::new();
    for (name, ip) in &ifaces {
        let Ok(s) = UdpSocket::bind(SocketAddrV4::new(*ip, 0)) else { continue };
        let _ = s.set_multicast_ttl_v4(255);
        set_multicast_if(&s, *ip);
        let _ = s.set_nonblocking(true);
        socks.push((name.clone(), s));
    }
    if socks.is_empty() {
        return Vec::new();
    }

    let mut records: Vec<(Record, Ipv4Addr, String)> = Vec::new();
    let start = Instant::now();
    let mut next_send = start;
    let mut round = 0u16;
    let mut buf = vec![0u8; 9000];
    while start.elapsed() < duration {
        if Instant::now() >= next_send {
            round += 1;
            // Ask for the service list, plus details for any instance we have
            // already heard about without its address.
            let mut qs = vec![(service.to_string(), T_PTR)];
            for (r, _, _) in &records {
                if let Rdata::Ptr(inst) = &r.data {
                    qs.push((inst.clone(), T_SRV));
                    qs.push((inst.clone(), T_TXT));
                }
                if let Rdata::Srv { target, .. } = &r.data {
                    qs.push((target.clone(), T_A));
                }
            }
            qs.sort();
            qs.dedup();
            qs.truncate(24);
            let pkt = build_query(0x4d00 + round, &qs);
            for (_, s) in &socks {
                let _ = s.send_to(&pkt, SocketAddrV4::new(MDNS_ADDR, 5353));
            }
            next_send = Instant::now() + Duration::from_millis(700 + 300 * round as u64);
        }
        let mut got = false;
        for (iface, s) in &socks {
            while let Ok((n, from)) = s.recv_from(&mut buf) {
                got = true;
                let src = match from {
                    SocketAddr::V4(a) => *a.ip(),
                    _ => continue,
                };
                for r in parse_packet(&buf[..n]) {
                    records.push((r, src, iface.clone()));
                }
            }
        }
        if !got {
            std::thread::sleep(Duration::from_millis(40));
        }
    }

    // Resolve PTR -> SRV -> A.
    let mut out: HashMap<String, Found> = HashMap::new();
    for (r, src, iface) in &records {
        if r.rtype == T_PTR && lc(&r.name) == lc(service) {
            if let Rdata::Ptr(inst) = &r.data {
                let key = lc(inst);
                let friendly = inst
                    .strip_suffix(&format!(".{service}"))
                    .or_else(|| inst.split("._display").next())
                    .unwrap_or(inst)
                    .replace("\\032", " ")
                    .to_string();
                out.entry(key).or_insert(Found {
                    instance: inst.clone(),
                    friendly,
                    ip: *src,
                    port: 7250,
                    txt: Vec::new(),
                    via_iface: iface.clone(),
                });
            }
        }
    }
    for f in out.values_mut() {
        let key = lc(&f.instance);
        let mut target = None;
        for (r, src, _) in &records {
            if lc(&r.name) != key {
                continue;
            }
            match &r.data {
                Rdata::Srv { port, target: t } => {
                    f.port = *port;
                    f.ip = *src;
                    target = Some(lc(t));
                }
                Rdata::Txt(t) => f.txt = t.clone(),
                _ => {}
            }
        }
        if let Some(t) = target {
            for (r, _, _) in &records {
                if lc(&r.name) == t {
                    if let Rdata::A(a) = r.data {
                        f.ip = a;
                    }
                }
            }
        }
    }
    let mut v: Vec<Found> = out.into_values().collect();
    v.sort_by(|a, b| a.friendly.cmp(&b.friendly));
    v
}

fn set_multicast_if(s: &UdpSocket, ip: Ipv4Addr) {
    use std::os::fd::AsRawFd;
    let addr = libc::in_addr { s_addr: u32::from_ne_bytes(ip.octets()) };
    unsafe {
        libc::setsockopt(
            s.as_raw_fd(),
            libc::IPPROTO_IP,
            libc::IP_MULTICAST_IF,
            &addr as *const _ as *const libc::c_void,
            std::mem::size_of::<libc::in_addr>() as libc::socklen_t,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip_name() {
        let q = build_query(1, &[(SERVICE.into(), T_PTR)]);
        let (n, _) = read_name(&q, 12).unwrap();
        assert_eq!(n, "_display._tcp.local");
    }
}
