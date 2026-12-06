// Outcast — a Miracast sender for Linux.
// A project by Paolo Ciccone, written with Craft Anything.
// Copyright (c) 2026 Paolo Ciccone. Released under the MIT License (see LICENSE).

//! "Miracast over Infrastructure" control channel (TCP port 7250 on the
//! receiver). The source announces itself with SOURCE_READY, telling the
//! receiver which RTSP port to connect back to; STOP_PROJECTION ends it.

use std::io::Write;
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

const VERSION: u8 = 0x01;
const CMD_SOURCE_READY: u8 = 0x01;
const CMD_STOP_PROJECTION: u8 = 0x02;

const TLV_FRIENDLY_NAME: u8 = 0x00;
const TLV_RTSP_PORT: u8 = 0x02;
const TLV_SOURCE_ID: u8 = 0x03;

fn tlv(out: &mut Vec<u8>, t: u8, v: &[u8]) {
    out.push(t);
    out.extend_from_slice(&(v.len() as u16).to_be_bytes());
    out.extend_from_slice(v);
}

fn utf16le(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect()
}

fn message(cmd: u8, tlvs: &[(u8, Vec<u8>)]) -> Vec<u8> {
    let mut body = Vec::new();
    for (t, v) in tlvs {
        tlv(&mut body, *t, v);
    }
    let size = (body.len() + 4) as u16;
    let mut m = Vec::with_capacity(size as usize);
    m.extend_from_slice(&size.to_be_bytes());
    m.push(VERSION);
    m.push(cmd);
    m.extend_from_slice(&body);
    m
}

pub struct Control {
    stream: TcpStream,
    name: String,
    source_id: [u8; 16],
}

impl Control {
    pub fn connect(addr: SocketAddr, name: &str, source_id: [u8; 16]) -> std::io::Result<Self> {
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(8))?;
        stream.set_nodelay(true).ok();
        stream.set_write_timeout(Some(Duration::from_secs(4))).ok();
        Ok(Self { stream, name: name.to_string(), source_id })
    }

    pub fn source_ready(&mut self, rtsp_port: u16) -> std::io::Result<()> {
        let m = message(
            CMD_SOURCE_READY,
            &[
                (TLV_FRIENDLY_NAME, utf16le(&self.name)),
                (TLV_RTSP_PORT, rtsp_port.to_be_bytes().to_vec()),
                (TLV_SOURCE_ID, self.source_id.to_vec()),
            ],
        );
        self.stream.write_all(&m)
    }

    pub fn stop_projection(&mut self) {
        let m = message(
            CMD_STOP_PROJECTION,
            &[(TLV_FRIENDLY_NAME, utf16le(&self.name)), (TLV_SOURCE_ID, self.source_id.to_vec())],
        );
        let _ = self.stream.write_all(&m);
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_ready_layout() {
        let m = message(CMD_SOURCE_READY, &[(TLV_RTSP_PORT, 7236u16.to_be_bytes().to_vec())]);
        assert_eq!(m, vec![0, 9, 1, 1, 2, 0, 2, 0x1c, 0x44]);
    }
}
