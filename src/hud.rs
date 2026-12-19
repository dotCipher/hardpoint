//! Built-in zero-dependency local Web HUD (`hardpoint ui`).
//!
//! Serves "The Desk Plate" cockpit on loopback (`127.0.0.1:4731` by default):
//! - A calm, thin attention strip for active coding agents (only expanding for
//!   sessions that actually need you or finished)
//! - Tactile hardware instrument tiles built dynamically from matched cards,
//!   with live readings, safe controls, and one-click undo
//! - Human-only Keep / Approve / Decline controls for guarded and gated actions
//!
//! Security:
//! - Binds to `127.0.0.1` by default (never exposed on LAN unless explicitly asked).
//! - Every mutating POST requires a per-process random `X-Hardpoint-Token` header
//!   injected only into the served HTML page, blocking cross-site requests.
//! - Talks strictly to the running local daemon over the owner-only Unix socket.

use crate::config;
use crate::model::Request;
use crate::source::socket;
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

const HUD_HTML: &str = include_str!("hud.html");

fn generate_token() -> String {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let pid = std::process::id() as u128;
    let addr = (&nanos as *const u128) as usize as u128;
    let mut extra = [0u8; 16];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut extra);
    }
    let mut out = String::with_capacity(48);
    for b in extra {
        out.push_str(&format!("{b:02x}"));
    }
    out.push_str(&format!("{:016x}", (nanos ^ (pid << 32) ^ addr) as u64));
    out
}

pub fn serve(bind: &str, open_browser: bool) -> Result<()> {
    let listener = TcpListener::bind(bind).with_context(|| format!("binding local Web HUD on {bind}"))?;
    let addr = listener.local_addr()?;
    let url = format!("http://{addr}");
    let token = Arc::new(generate_token());
    let sock = Arc::new(config::socket_path());
    println!("Hardpoint Desk Plate listening at {url}");
    if !addr.ip().is_loopback() {
        eprintln!("warning: bound to non-loopback address {addr}; anyone who can reach it can trigger cockpit actions");
    }
    println!("Press Ctrl+C to stop.");
    if open_browser {
        open_url(&url);
    }
    for stream in listener.incoming().flatten() {
        let token = token.clone();
        let sock = sock.clone();
        std::thread::spawn(move || {
            let _ = handle_http(stream, &token, &sock);
        });
    }
    Ok(())
}

fn open_url(url: &str) {
    let cmd = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let _ = std::process::Command::new(cmd).arg(url).spawn();
}

fn handle_http(mut stream: TcpStream, token: &str, sock: &PathBuf) -> Result<()> {
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(10)));
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut first = String::new();
    if reader.read_line(&mut first)? == 0 {
        return Ok(());
    }
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_path = parts.next().unwrap_or("/");
    let path = raw_path.split('?').next().unwrap_or("/");

    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let len: usize = headers.get("content-length").and_then(|s| s.parse().ok()).unwrap_or(0).min(64 * 1024);
    let mut body = vec![0u8; len];
    if len > 0 {
        reader.read_exact(&mut body)?;
    }

    let (status, content_type, payload) = dispatch(method, path, &headers, &body, token, sock);
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
        payload.len()
    )?;
    stream.write_all(&payload)?;
    Ok(())
}

fn dispatch(
    method: &str,
    path: &str,
    headers: &BTreeMap<String, String>,
    body: &[u8],
    token: &str,
    sock: &PathBuf,
) -> (&'static str, &'static str, Vec<u8>) {
    if method == "GET" && (path == "/" || path == "/index.html") {
        let html = HUD_HTML.replace("__HARDPOINT_TOKEN__", token);
        return ("200 OK", "text/html; charset=utf-8", html.into_bytes());
    }
    if method == "GET" && path == "/api/state" {
        let status = socket::request(sock, &Request::Status).ok().and_then(|r| r.get("status").cloned()).unwrap_or(Value::Null);
        let devices = socket::request(sock, &Request::Devices).ok().and_then(|r| r.get("result").cloned()).unwrap_or(Value::Null);
        let changes = socket::request(sock, &Request::Changes).ok().and_then(|r| r.get("result").cloned()).unwrap_or(json!([]));
        let out = json!({ "status": status, "devices": devices, "changes": changes });
        return ("200 OK", "application/json", out.to_string().into_bytes());
    }
    if method == "POST" {
        if headers.get("x-hardpoint-token").map(String::as_str) != Some(token) {
            return ("403 Forbidden", "application/json", json!({ "ok": false, "error": "missing or invalid cockpit token" }).to_string().into_bytes());
        }
        let parsed: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let req = match path {
            "/api/read" => {
                let device = parsed["device"].as_str().unwrap_or("").to_string();
                let capability = parsed["capability"].as_str().unwrap_or("").to_string();
                if device.is_empty() || capability.is_empty() {
                    return ("400 Bad Request", "application/json", json!({ "ok": false, "error": "device and capability are required" }).to_string().into_bytes());
                }
                Request::Read { device, capability }
            }
            "/api/propose" => {
                let device = parsed["device"].as_str().unwrap_or("").to_string();
                let capability = parsed["capability"].as_str().unwrap_or("").to_string();
                if device.is_empty() || capability.is_empty() {
                    return ("400 Bad Request", "application/json", json!({ "ok": false, "error": "device and capability are required" }).to_string().into_bytes());
                }
                Request::Propose { device, capability, value: parsed["value"].clone() }
            }
            "/api/focus" => {
                let source = parsed["source"].as_str().unwrap_or("").to_string();
                let session = parsed["session"].as_str().unwrap_or("").to_string();
                if source.is_empty() || session.is_empty() {
                    return ("400 Bad Request", "application/json", json!({ "ok": false, "error": "source and session are required" }).to_string().into_bytes());
                }
                Request::Focus { source, session }
            }
            "/api/gate" => {
                let id = parsed["change"].as_u64().unwrap_or(0);
                match parsed["action"].as_str().unwrap_or("") {
                    "keep" => Request::Keep { change: id },
                    "approve" => Request::Approve { change: id },
                    "decline" => Request::Decline { change: id },
                    "undo" => Request::Undo { change: id },
                    _ => {
                        return ("400 Bad Request", "application/json", json!({ "ok": false, "error": "unknown gate action" }).to_string().into_bytes());
                    }
                }
            }
            "/api/reload" => Request::Reload,
            _ => return ("404 Not Found", "application/json", json!({ "ok": false, "error": "not found" }).to_string().into_bytes()),
        };
        let reply = socket::request(sock, &req).unwrap_or_else(|e| json!({ "ok": false, "error": format!("{e:#}") }));
        return ("200 OK", "application/json", reply.to_string().into_bytes());
    }
    ("404 Not Found", "application/json", json!({ "ok": false, "error": "not found" }).to_string().into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hud_requires_csrf_token_for_post_and_serves_embedded_cockpit() {
        let sock = PathBuf::from("/nonexistent-hardpoint-test.sock");
        let empty = BTreeMap::new();
        let (status, ct, body) = dispatch("GET", "/", &empty, &[], "tok123", &sock);
        assert_eq!(status, "200 OK");
        assert!(ct.starts_with("text/html"));
        let html = String::from_utf8(body).unwrap();
        assert!(html.contains("Hardpoint"));
        assert!(html.contains("tok123"));

        let (status, _, _) = dispatch("POST", "/api/reload", &empty, b"{}", "tok123", &sock);
        assert_eq!(status, "403 Forbidden", "POST without token must be rejected");

        let mut good = BTreeMap::new();
        good.insert("x-hardpoint-token".into(), "tok123".into());
        let (status, _, _) = dispatch("POST", "/api/gate", &good, br#"{"action":"bogus","change":1}"#, "tok123", &sock);
        assert_eq!(status, "400 Bad Request");
        let (status, _, _) = dispatch("POST", "/api/propose", &good, br#"{"device":"","capability":""}"#, "tok123", &sock);
        assert_eq!(status, "400 Bad Request");
    }
}
