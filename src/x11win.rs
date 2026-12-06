// Outcast — a Miracast sender for Linux.
// A project by Paolo Ciccone, written with Craft Anything.
// Copyright (c) 2026 Paolo Ciccone. Released under the MIT License (see LICENSE).

//! Window helpers for X11 extend mode: list top-level windows, move one onto
//! the wireless screen, and bring windows back when that screen goes away.

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConnectionExt, EventMask, Window,
};
use x11rb::rust_connection::RustConnection;

#[derive(Clone, Debug, PartialEq)]
pub struct Win {
    pub id: u32,
    pub title: String,
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

struct X {
    c: RustConnection,
    root: Window,
}

fn atom(c: &RustConnection, name: &str) -> Option<u32> {
    c.intern_atom(false, name.as_bytes()).ok()?.reply().ok().map(|r| r.atom)
}

fn open() -> Option<X> {
    let (c, n) = x11rb::connect(None).ok()?;
    let root = c.setup().roots[n].root;
    Some(X { c, root })
}

/// Normal application windows with their on-screen position.
pub fn list() -> Vec<Win> {
    let Some(x) = open() else { return Vec::new() };
    let c = &x.c;
    let (Some(list_a), Some(name_a), Some(utf8), Some(type_a), Some(normal)) = (
        atom(c, "_NET_CLIENT_LIST"),
        atom(c, "_NET_WM_NAME"),
        atom(c, "UTF8_STRING"),
        atom(c, "_NET_WM_WINDOW_TYPE"),
        atom(c, "_NET_WM_WINDOW_TYPE_NORMAL"),
    ) else {
        return Vec::new();
    };
    let Ok(Ok(r)) = c.get_property(false, x.root, list_a, AtomEnum::WINDOW, 0, 4096).map(|p| p.reply()) else {
        return Vec::new();
    };
    let ids: Vec<u32> = r.value32().map(|v| v.collect()).unwrap_or_default();
    let mut out = Vec::new();
    for id in ids {
        // Only normal windows (skip panels, docks, desktop).
        if let Ok(Ok(t)) = c.get_property(false, id, type_a, AtomEnum::ATOM, 0, 16).map(|p| p.reply()) {
            let types: Vec<u32> = t.value32().map(|v| v.collect()).unwrap_or_default();
            if !types.is_empty() && !types.contains(&normal) {
                continue;
            }
        }
        let mut title = c
            .get_property(false, id, name_a, utf8, 0, 1024)
            .ok()
            .and_then(|p| p.reply().ok())
            .map(|p| String::from_utf8_lossy(&p.value).into_owned())
            .unwrap_or_default();
        if title.is_empty() {
            title = c
                .get_property(false, id, AtomEnum::WM_NAME, AtomEnum::STRING, 0, 1024)
                .ok()
                .and_then(|p| p.reply().ok())
                .map(|p| String::from_utf8_lossy(&p.value).into_owned())
                .unwrap_or_default();
        }
        if title.is_empty() {
            continue;
        }
        let Ok(Ok(g)) = c.get_geometry(id).map(|g| g.reply()) else { continue };
        let Ok(Ok(t)) = c.translate_coordinates(id, x.root, 0, 0).map(|t| t.reply()) else { continue };
        out.push(Win { id, title, x: t.dst_x as i32, y: t.dst_y as i32, w: g.width as u32, h: g.height as u32 });
    }
    out
}

fn client_msg(x: &X, win: u32, ty: u32, data: [u32; 5]) {
    let ev = ClientMessageEvent::new(32, win, ty, data);
    let _ = x.c.send_event(false, x.root, EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY, ev);
}

/// Un-maximize and move/resize a window to the given area.
pub fn move_to(id: u32, area: (i32, i32, u32, u32)) -> bool {
    let Some(x) = open() else { return false };
    let c = &x.c;
    if let (Some(state), Some(mv), Some(mh), Some(mvr)) = (
        atom(c, "_NET_WM_STATE"),
        atom(c, "_NET_WM_STATE_MAXIMIZED_VERT"),
        atom(c, "_NET_WM_STATE_MAXIMIZED_HORZ"),
        atom(c, "_NET_MOVERESIZE_WINDOW"),
    ) {
        client_msg(&x, id, state, [0, mv, mh, 2, 0]);
        let (ax, ay, aw, ah) = area;
        // Leave a little room for the title bar and borders.
        let flags = (1 << 8) | (1 << 9) | (1 << 10) | (1 << 11) | (2 << 12);
        client_msg(&x, id, mvr, [flags, (ax + 8) as u32, (ay + 8) as u32, aw.saturating_sub(16), ah.saturating_sub(48)]);
        let _ = c.flush();
        return true;
    }
    false
}

/// Windows whose centre lies inside `area`.
pub fn inside(area: (i32, i32, u32, u32)) -> Vec<Win> {
    let (ax, ay, aw, ah) = area;
    list()
        .into_iter()
        .filter(|w| {
            let cx = w.x + w.w as i32 / 2;
            let cy = w.y + w.h as i32 / 2;
            cx >= ax && cx < ax + aw as i32 && cy >= ay && cy < ay + ah as i32
        })
        .collect()
}

/// Move every window on the wireless screen back onto `home`.
pub fn bring_back(area: (i32, i32, u32, u32), home: (i32, i32, u32, u32)) -> usize {
    let ws = inside(area);
    for (i, w) in ws.iter().enumerate() {
        let off = 30 * i as i32;
        let wdt = w.w.min(home.2.saturating_sub(80));
        let hgt = w.h.min(home.3.saturating_sub(120));
        move_to(w.id, (home.0 + 40 + off, home.1 + 40 + off, wdt + 16, hgt + 48));
    }
    ws.len()
}
