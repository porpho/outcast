// Outcast — a Miracast sender for Linux.
// A project by Paolo Ciccone, written with Craft Anything.
// Copyright (c) 2026 Paolo Ciccone. Released under the MIT License (see LICENSE).

//! Wayland screen sources over D-Bus:
//! * GNOME: org.gnome.Mutter.ScreenCast (RecordVirtual = new virtual monitor,
//!   RecordMonitor = mirror), no dialog.
//! * KDE and others: xdg-desktop-portal ScreenCast (source type VIRTUAL for
//!   extend, MONITOR for mirror); the desktop shows its own permission dialog.
//! Both hand back a PipeWire stream node that the stream engine captures.

use crate::display::Monitor;
use std::collections::HashMap;
use std::sync::mpsc;
use std::time::Duration;
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

pub struct Cast {
    conn: Connection,
    kind: CastKind,
}

enum CastKind {
    Mutter { session: OwnedObjectPath },
    Portal { session: OwnedObjectPath },
}

const MUTTER: &str = "org.gnome.Mutter.ScreenCast";
const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";

fn e(x: impl std::fmt::Display) -> String {
    x.to_string()
}

/// Wait for the first signal `member` on (path, iface), started before `trigger` runs.
fn signal_after<T, F>(conn: &Connection, dest: &str, path: &str, iface: &str, member: &'static str, timeout: Duration, trigger: F) -> Result<zbus::Message, String>
where
    F: FnOnce() -> Result<T, String>,
{
    let p = Proxy::new(conn, dest.to_string(), path.to_string(), iface.to_string()).map_err(e)?;
    let mut it = p.receive_signal(member).map_err(e)?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        if let Some(m) = it.next() {
            let _ = tx.send(m);
        }
    });
    trigger()?;
    rx.recv_timeout(timeout).map_err(|_| format!("no answer from the desktop ({member})"))
}

impl Cast {
    /// GNOME: virtual monitor (connector None) or mirror of `connector`.
    pub fn mutter(connector: Option<&str>) -> Result<(Cast, u32), String> {
        let conn = Connection::session().map_err(e)?;
        let sc = Proxy::new(&conn, MUTTER, "/org/gnome/Mutter/ScreenCast", MUTTER).map_err(e)?;
        let opts: HashMap<&str, Value> = HashMap::new();
        let session: OwnedObjectPath = sc
            .call("CreateSession", &(opts,))
            .map_err(|x| format!("GNOME refused screen sharing: {x}"))?;
        let sp = Proxy::new(&conn, MUTTER, session.as_str().to_string(), format!("{MUTTER}.Session")).map_err(e)?;
        let mut ropts: HashMap<&str, Value> = HashMap::new();
        ropts.insert("cursor-mode", Value::from(1u32));
        let stream: OwnedObjectPath = match connector {
            Some(c) => sp.call("RecordMonitor", &(c, ropts)).map_err(e)?,
            None => {
                ropts.insert("is-platform", Value::from(false));
                sp.call("RecordVirtual", &(ropts,)).map_err(|x| format!("GNOME could not create a virtual monitor: {x}"))?
            }
        };
        let msg = signal_after(&conn, MUTTER, stream.as_str(), &format!("{MUTTER}.Stream"), "PipeWireStreamAdded", Duration::from_secs(10), || {
            sp.call::<_, _, ()>("Start", &()).map_err(e)
        })?;
        let (node,): (u32,) = msg.body().deserialize().map_err(e)?;
        Ok((Cast { conn, kind: CastKind::Mutter { session } }, node))
    }

    /// Desktop portal: virtual (extend) or monitor (mirror) source.
    pub fn portal(virtual_source: bool) -> Result<(Cast, u32, std::os::fd::OwnedFd), String> {
        let conn = Connection::session().map_err(e)?;
        let sc = Proxy::new(&conn, PORTAL, PORTAL_PATH, "org.freedesktop.portal.ScreenCast").map_err(e)?;
        let types: u32 = sc.get_property("AvailableSourceTypes").unwrap_or(1);
        let want: u32 = if virtual_source { 4 } else { 1 };
        if types & want == 0 {
            return Err(if virtual_source {
                "this desktop cannot create virtual screens; choose Duplicate instead".into()
            } else {
                "this desktop does not offer screen sharing".into()
            });
        }
        let sender = conn.unique_name().map(|n| n.as_str().trim_start_matches(':').replace('.', "_")).unwrap_or_default();
        let mut n = 0u32;
        let mut call = |method: &str, build: &dyn Fn(&str) -> Result<(), String>| -> Result<HashMap<String, OwnedValue>, String> {
            n += 1;
            let token = format!("lwd{}_{}", std::process::id(), n);
            let req_path = format!("{PORTAL_PATH}/request/{sender}/{token}");
            let msg = signal_after(&conn, PORTAL, &req_path, "org.freedesktop.portal.Request", "Response", Duration::from_secs(120), || build(&token))?;
            let (code, res): (u32, HashMap<String, OwnedValue>) = msg.body().deserialize().map_err(e)?;
            if code != 0 {
                return Err(format!("screen sharing was {} ({method})", if code == 1 { "cancelled" } else { "refused" }));
            }
            Ok(res)
        };
        let res = call("CreateSession", &|tok| {
            let mut o: HashMap<&str, Value> = HashMap::new();
            o.insert("handle_token", Value::from(tok));
            o.insert("session_handle_token", Value::from(format!("{tok}s")));
            sc.call::<_, _, OwnedObjectPath>("CreateSession", &(o,)).map(|_| ()).map_err(e)
        })?;
        let session_str: String = res
            .get("session_handle")
            .and_then(|v| match &**v {
                Value::Str(s) => Some(s.to_string()),
                Value::ObjectPath(p) => Some(p.to_string()),
                _ => None,
            })
            .ok_or("the desktop did not open a screen-sharing session")?;
        let session = OwnedObjectPath::try_from(session_str.clone()).map_err(e)?;
        let s2 = session.clone();
        call("SelectSources", &|tok| {
            let mut o: HashMap<&str, Value> = HashMap::new();
            o.insert("handle_token", Value::from(tok));
            o.insert("types", Value::from(want));
            o.insert("multiple", Value::from(false));
            o.insert("cursor_mode", Value::from(2u32));
            sc.call::<_, _, OwnedObjectPath>("SelectSources", &(s2.clone(), o)).map(|_| ()).map_err(e)
        })?;
        let s3 = session.clone();
        let res = call("Start", &|tok| {
            let mut o: HashMap<&str, Value> = HashMap::new();
            o.insert("handle_token", Value::from(tok));
            sc.call::<_, _, OwnedObjectPath>("Start", &(s3.clone(), "", o)).map(|_| ()).map_err(e)
        })?;
        let node = res
            .get("streams")
            .and_then(|v| match &**v {
                Value::Array(a) => a.iter().find_map(|s| match s {
                    Value::Structure(st) => match st.fields().first() {
                        Some(Value::U32(n)) => Some(*n),
                        _ => None,
                    },
                    _ => None,
                }),
                _ => None,
            })
            .ok_or("the desktop did not provide a screen stream")?;
        let fd: zbus::zvariant::OwnedFd = sc
            .call("OpenPipeWireRemote", &(session.clone(), HashMap::<&str, Value>::new()))
            .map_err(e)?;
        let fd: std::os::fd::OwnedFd = fd.into();
        Ok((Cast { conn, kind: CastKind::Portal { session } }, node, fd))
    }

    pub fn stop(self) {
        match &self.kind {
            CastKind::Mutter { session } => {
                if let Ok(p) = Proxy::new(&self.conn, MUTTER, session.as_str().to_string(), format!("{MUTTER}.Session")) {
                    let _: zbus::Result<()> = p.call("Stop", &());
                }
            }
            CastKind::Portal { session } => {
                if let Ok(p) = Proxy::new(&self.conn, PORTAL, session.as_str().to_string(), "org.freedesktop.portal.Session") {
                    let _: zbus::Result<()> = p.call("Close", &());
                }
            }
        }
    }
}

type MonSpec = (String, String, String, String);
type MonMode = (String, i32, i32, f64, f64, Vec<f64>, HashMap<String, OwnedValue>);
type PhysMon = (MonSpec, Vec<MonMode>, HashMap<String, OwnedValue>);
type Logical = (i32, i32, f64, u32, bool, Vec<MonSpec>, HashMap<String, OwnedValue>);

/// GNOME's screens, from org.gnome.Mutter.DisplayConfig.
pub fn gnome_monitors() -> Result<Vec<Monitor>, String> {
    let conn = Connection::session().map_err(e)?;
    let p = Proxy::new(&conn, "org.gnome.Mutter.DisplayConfig", "/org/gnome/Mutter/DisplayConfig", "org.gnome.Mutter.DisplayConfig")
        .map_err(e)?;
    let (_serial, phys, logical, _props): (u32, Vec<PhysMon>, Vec<Logical>, HashMap<String, OwnedValue>) =
        p.call("GetCurrentState", &()).map_err(e)?;
    let mut out = Vec::new();
    for (x, y, scale, _t, primary, specs, _) in logical {
        for spec in specs {
            let size = phys.iter().find(|m| m.0 .0 == spec.0).and_then(|m| {
                m.1.iter()
                    .find(|md| md.6.get("is-current").map(|v| matches!(&**v, Value::Bool(true))).unwrap_or(false))
                    .map(|md| (md.1, md.2))
            });
            let (w, h) = size.unwrap_or((1920, 1080));
            let s = if scale > 0.0 { scale } else { 1.0 };
            out.push(Monitor { name: spec.0.clone(), x, y, w: (w as f64 / s) as u32, h: (h as f64 / s) as u32, primary });
        }
    }
    Ok(out)
}
