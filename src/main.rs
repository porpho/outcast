// Outcast — a Miracast sender for Linux.
// A project by Paolo Ciccone, written with Craft Anything.
// Copyright (c) 2026 Paolo Ciccone. Released under the MIT License (see LICENSE).

//! Outcast — a Miracast sender for Linux.

mod app;
mod cast;
mod display;
mod evdi;
mod firewall;
mod mdns;
mod mice;
mod p2p;
mod rtsp;
mod scan;
mod selftest;
mod stream;
mod sweep;
mod util;
mod wayland;
mod x11win;

use eframe::egui;
use std::path::PathBuf;

fn main() -> eframe::Result {
    let mut screenshot: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--screenshot" => screenshot = args.next().map(PathBuf::from),
            "--discover" => {
                selftest::discover();
                return Ok(());
            }
            "--loopback-test" => {
                let ok = selftest::loopback(8);
                std::process::exit(if ok { 0 } else { 1 });
            }
            "--list-windows" => {
                for w in x11win::list() {
                    println!("{:>10}  {}x{}+{}+{}  {}", w.id, w.w, w.h, w.x, w.y, w.title.chars().take(30).collect::<String>());
                }
                return Ok(());
            }
            "--cast-test" => {
                let addr = args.next().unwrap_or_default();
                let ok = selftest::cast_test(&addr, 10);
                std::process::exit(if ok { 0 } else { 1 });
            }
            "--probe-caps" => {
                let addr = args.next().unwrap_or_default();
                let ok = selftest::probe_caps(&addr);
                std::process::exit(if ok { 0 } else { 1 });
            }
            "--feed-test" => {
                let ok = selftest::feed_test();
                std::process::exit(if ok { 0 } else { 1 });
            }
            "--extend-test" => {
                let ok = selftest::extend_test();
                std::process::exit(if ok { 0 } else { 1 });
            }
            "--help" | "-h" => {
                println!("Outcast — cast your Linux desktop to Miracast receivers\n\n  --screenshot <file.png>   draw ~120 frames, save the window as PNG and exit\n  --discover                list Miracast displays found and exit\n  --loopback-test           cast to a pretend display on this computer to check the whole pipeline");
                return Ok(());
            }
            _ => {}
        }
    }

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Outcast")
        .with_app_id("outcast")
        .with_inner_size([1080.0, 720.0])
        .with_min_inner_size([900.0, 600.0]);
    if let Ok(img) = image::load_from_memory(include_bytes!("../packaging/outcast-256.png")) {
        let img = img.to_rgba8();
        let (width, height) = img.dimensions();
        viewport = viewport.with_icon(egui::IconData { rgba: img.into_raw(), width, height });
    }
    if screenshot.is_some() {
        viewport = viewport.with_active(false);
        #[cfg(target_os = "windows")]
        {
            viewport = viewport.with_window_level(egui::WindowLevel::AlwaysOnBottom);
        }
    }
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native("Outcast", options, Box::new(move |cc| Ok(Box::new(app::App::new(cc, screenshot)))))
}
