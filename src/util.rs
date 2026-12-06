// Outcast — a Miracast sender for Linux.
// A project by Paolo Ciccone, written with Craft Anything.
// Copyright (c) 2026 Paolo Ciccone. Released under the MIT License (see LICENSE).

//! Small helpers shared by the modules.

use std::io::Read;
use std::process::Command;

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut b);
    }
    b
}

pub fn random_u32() -> u32 {
    u32::from_ne_bytes(random_bytes::<4>())
}

/// Is a program available on PATH?
pub fn which(cmd: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(cmd).is_file()))
        .unwrap_or(false)
}

/// Run a command, returning (success, stdout, stderr).
pub fn run(cmd: &str, args: &[&str]) -> (bool, String, String) {
    match Command::new(cmd).args(args).output() {
        Ok(o) => (
            o.status.success(),
            String::from_utf8_lossy(&o.stdout).into_owned(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        ),
        Err(e) => (false, String::new(), e.to_string()),
    }
}

/// Run a command and turn failure into a readable error.
pub fn run_ok(cmd: &str, args: &[&str]) -> Result<String, String> {
    let (ok, out, err) = run(cmd, args);
    if ok {
        Ok(out)
    } else {
        Err(format!("{cmd} {}: {}", args.join(" "), err.trim()))
    }
}

/// A stable per-install source ID (used by Miracast over Infrastructure).
pub fn source_id() -> [u8; 16] {
    let dir = config_dir();
    let path = dir.join("source-id");
    if let Ok(b) = std::fs::read(&path) {
        if b.len() == 16 {
            let mut a = [0u8; 16];
            a.copy_from_slice(&b);
            return a;
        }
    }
    let mut id = random_bytes::<16>();
    id[6] = (id[6] & 0x0f) | 0x40;
    id[8] = (id[8] & 0x3f) | 0x80;
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(&path, id);
    id
}

pub fn config_dir() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| std::path::PathBuf::from("/tmp"));
    app_dir(base)
}

/// This program's folder inside `base`. Before it was called Outcast it used
/// "linux-wireless-display"; an existing folder of that name is moved over
/// so nothing learned earlier is lost.
pub fn app_dir(base: std::path::PathBuf) -> std::path::PathBuf {
    let new = base.join("outcast");
    let old = base.join("linux-wireless-display");
    if !new.exists() && old.is_dir() {
        let _ = std::fs::rename(&old, &new);
    }
    new
}

pub fn hostname() -> String {
    std::fs::read_to_string("/etc/hostname")
        .map(|s| s.trim().to_string())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Linux PC".into())
}

/// Where the activity log is kept (so problems can be looked at afterwards).
pub fn log_path() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| std::path::PathBuf::from("/tmp"));
    app_dir(base).join("activity.log")
}

/// Append one line to the activity log (kept below ~1 MB).
pub fn log_to_file(line: &str) {
    use std::io::Write;
    let p = log_path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if std::fs::metadata(&p).map(|m| m.len() > 1_000_000).unwrap_or(false) {
        let _ = std::fs::rename(&p, p.with_extension("log.old"));
    }
    let (_, ts, _) = run("date", &["+%Y-%m-%d %H:%M:%S"]);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
        let _ = writeln!(f, "{}  {}", ts.trim(), line);
    }
}
