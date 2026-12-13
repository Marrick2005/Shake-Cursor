#![cfg_attr(not(test), windows_subsystem = "windows")]

mod app;
mod art;
mod config;
#[cfg(test)]
mod diagnostics;
mod engine;
mod graphics;
mod guard;
mod input;
mod media;
mod motion;
mod overlay;
mod platform;
mod policy;
mod programs;
mod tray;
mod ui;

#[allow(warnings, clippy::all)]
mod com {
    include!(concat!(env!("OUT_DIR"), "/bindings.rs"));
}

fn main() {
    if !std::env::args_os().any(|s| s == "--compat") {
        let _ = platform::isolate_legacy_extensions();
    }
    let mut args = std::env::args().skip(1);
    let mode = args.next();
    if mode.as_deref() == Some("--quit") {
        let pid = args.next().map(|s| s.parse().unwrap_or(0));
        if !app::quit_existing(pid) {
            std::process::exit(1);
        }
        return;
    }
    if mode.as_deref() == Some("--cursor-guard") {
        if let (Some(pid), Some(nonce)) = (
            args.next().and_then(|v| v.parse().ok()),
            args.next().and_then(|v| v.parse().ok()),
        ) {
            let _ = guard::run(pid, nonce);
        }
        return;
    }
    if let Err(err) = app::run(std::env::args_os().any(|s| s == "--tray")) {
        platform::alert(
            std::ptr::null_mut(),
            &format!("无法启动 ShakeCursor。\n{err}"),
        );
    }
}
