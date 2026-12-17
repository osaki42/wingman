//! Live smoke test for the hands layer:
//! `cargo run -p wingman-hands --example hands_smoke`
//! Prints status, apps, a `see` snapshot (and optional screenshot size), starts the
//! loopback server and round-trips one status request over HTTP.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;

use wingman_hands::Hands;
use wingman_hands::server::HandsServer;

#[cfg(target_os = "macos")]
fn make_hands() -> Arc<dyn Hands> {
    Arc::new(wingman_hands::mac::MacHands::new())
}

#[cfg(target_os = "linux")]
fn make_hands() -> Arc<dyn Hands> {
    Arc::new(wingman_hands::linux::LinuxHands::new())
}

#[cfg(target_os = "windows")]
fn make_hands() -> Arc<dyn Hands> {
    Arc::new(wingman_hands::windows::WindowsHands::new())
}

fn main() {
    let hands = make_hands();
    match hands.status() {
        Ok(s) => println!("status: {}", serde_json::to_string(&s).unwrap()),
        Err(e) => println!("status error: {e}"),
    }
    match hands.apps() {
        Ok(apps) => {
            let names: Vec<_> = apps.iter().take(8).map(|a| a.name.clone()).collect();
            println!("apps: {} running, first: {:?}", apps.len(), names);
        }
        Err(e) => println!("apps error: {e}"),
    }
    let want_shot = std::env::args().any(|a| a == "--screenshot");
    match hands.see(None, want_shot) {
        Ok(r) => {
            println!(
                "see: app={:?} window={:?} screen={}x{} elements={} truncated={} image={}",
                r.app,
                r.window,
                r.screen.w,
                r.screen.h,
                r.elements.len(),
                r.truncated,
                r.image
                    .as_ref()
                    .map(|i| format!("{}x{} {}", i.w, i.h, i.mime_type))
                    .unwrap_or_else(|| "none".into())
            );
            for e in r.elements.iter().take(5) {
                println!(
                    "  {} {} “{}” at {},{} {}x{}",
                    e.ref_, e.role, e.label, e.x, e.y, e.w, e.h
                );
            }
        }
        Err(e) => println!("see: {e}"),
    }

    let srv = HandsServer::start(make_hands()).unwrap();
    println!(
        "server: {} (token {} chars)",
        srv.cmd_url(),
        srv.token().len()
    );
    let body = r#"{"id":"smoke","cmd":"status","args":{}}"#;
    let req = format!(
        "POST /cmd HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        srv.addr(),
        srv.token(),
        body.len()
    );
    let mut s = TcpStream::connect(srv.addr()).unwrap();
    s.write_all(req.as_bytes()).unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    println!("http: {}", out.lines().last().unwrap_or("(no body)"));
    println!("stop: injecting={}", hands.injecting());
}
