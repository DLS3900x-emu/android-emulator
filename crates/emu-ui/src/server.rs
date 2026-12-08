//! Minimal zero-dependency HTTP server for the emulator UI.
//!
//! Serves the BlueStacks-style frontend plus a small JSON API:
//! * `GET  /api/state`        — display + engine status
//! * `GET  /api/frame`        — raw XRGB pixels (304-style skip via ?v=)
//! * `POST /api/input`        — host events -> engine -> touch events
//! * `GET/POST /api/scheme`   — the active keymapping scheme (JSON)
//! * `GET  /api/presets`      — built-in controls presets
//! * `POST /api/rotate`       — swap display orientation
//! * `GET/POST /api/settings` — volume etc.

use crate::state::{now_ms, SharedUi};
use emu_input::{HostEvent, Scheme};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};

const INDEX: &str = include_str!("../web/index.html");
const APP: &str = include_str!("../web/app.js");
const STYLE: &str = include_str!("../web/style.css");

pub struct UiServer {
    pub port: u16,
    shared: SharedUi,
}

impl UiServer {
    pub fn bind(port: u16, shared: SharedUi) -> std::io::Result<Self> {
        let listener = TcpListener::bind(("0.0.0.0", port))?;
        let actual = listener.local_addr()?.port();
        let s = UiServer {
            port: actual,
            shared,
        };
        // restore persisted scheme profiles (BlueStacks-style)
        s.shared
            .load_library(std::path::Path::new("emu-schemes.json"));
        let shared = s.shared.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                match conn {
                    Ok(stream) => {
                        let shared = shared.clone();
                        std::thread::spawn(move || {
                            let _ = handle(stream, &shared);
                        });
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(s)
    }
}

fn handle(mut stream: TcpStream, shared: &SharedUi) -> std::io::Result<()> {
    let mut buf = vec![0u8; 65536];
    let mut total = 0usize;
    // read until headers complete (and body if present)
    let (head, body) = loop {
        let n = stream.read(&mut buf[total..])?;
        if n == 0 {
            return Ok(());
        }
        total += n;
        if let Some(pos) = find_header_end(&buf[..total]) {
            let head = String::from_utf8_lossy(&buf[..pos]).to_string();
            let body_start = pos + 4;
            let clen = content_length(&head).unwrap_or(0);
            while total < body_start + clen {
                if total == buf.len() {
                    buf.resize(buf.len() * 2, 0);
                }
                let n = stream.read(&mut buf[total..])?;
                if n == 0 {
                    break;
                }
                total += n;
            }
            break (head, buf[body_start..total.min(body_start + clen)].to_vec());
        }
        if total == buf.len() {
            buf.resize(buf.len() * 2, 0);
        }
    };

    let mut lines = head.lines();
    let req_line = lines.next().unwrap_or("");
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("/").to_string();
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target, String::new()),
    };

    let resp = route(shared, &method, &path, &query, &body);
    stream.write_all(&resp)?;
    stream.flush()
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn content_length(head: &str) -> Option<usize> {
    head.lines()
        .find(|l| l.to_ascii_lowercase().starts_with("content-length:"))
        .and_then(|l| l.split(':').nth(1))
        .and_then(|v| v.trim().parse().ok())
}

fn http(status: &str, ctype: &str, body: Vec<u8>) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\nAccess-Control-Allow-Origin: *\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(&body);
    out
}

fn json(status: &str, body: String) -> Vec<u8> {
    http(status, "application/json", body.into_bytes())
}

fn route(shared: &SharedUi, method: &str, path: &str, query: &str, body: &[u8]) -> Vec<u8> {
    match (method, path) {
        ("GET", "/") | ("GET", "/index.html") => http("200 OK", "text/html; charset=utf-8", INDEX.into()),
        ("GET", "/app.js") => http("200 OK", "text/javascript; charset=utf-8", APP.into()),
        ("GET", "/style.css") => http("200 OK", "text/css; charset=utf-8", STYLE.into()),

        ("GET", "/api/state") => {
            let s = shared.screen.lock().unwrap();
            let touches = shared.touches.lock().unwrap().len();
            let scheme = shared.engine.lock().unwrap().scheme().clone();
            json(
                "200 OK",
                format!(
                    "{{\"w\":{},\"h\":{},\"version\":{},\"rotation\":{},\"volume\":{},\"touches\":{},\"now\":{},\"scheme\":{}}}",
                    s.w,
                    s.h,
                    s.version,
                    s.rotation,
                    *shared.volume.lock().unwrap(),
                    touches,
                    now_ms().wrapping_sub(shared.started_ms),
                    scheme.to_string()
                ),
            )
        }

        ("GET", "/api/frame") => {
            let v: u64 = query
                .split('&')
                .find_map(|kv| kv.strip_prefix("v="))
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let s = shared.screen.lock().unwrap();
            if v == s.version {
                json("200 OK", "{\"changed\":false}".into())
            } else {
                // raw pixels as binary with dims/version in the X-Frame header
                let mut out = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nX-Frame: {} {} {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\nAccess-Control-Allow-Origin: *\r\n\r\n",
                    s.w,
                    s.h,
                    s.version,
                    s.pixels.len()
                )
                .into_bytes();
                out.extend_from_slice(&s.pixels);
                out
            }
        }

        ("POST", "/api/input") => {
            let text = String::from_utf8_lossy(body);
            match parse_input_events(&text) {
                Ok(evs) => {
                    let touches = shared.input(&evs);
                    let arr: Vec<String> = touches
                        .iter()
                        .map(|t| match t {
                            emu_input::TouchEvent::Down { id, x, y } => {
                                format!("{{\"t\":\"down\",\"id\":{},\"x\":{},\"y\":{}}}", id, x, y)
                            }
                            emu_input::TouchEvent::Move { id, x, y } => {
                                format!("{{\"t\":\"move\",\"id\":{},\"x\":{},\"y\":{}}}", id, x, y)
                            }
                            emu_input::TouchEvent::Up { id } => {
                                format!("{{\"t\":\"up\",\"id\":{}}}", id)
                            }
                        })
                        .collect();
                    json("200 OK", format!("{{\"touches\":[{}]}}", arr.join(",")))
                }
                Err(e) => json("400 Bad Request", format!("{{\"error\":\"{}\"}}", e.replace('"', "'"))),
            }
        }

        ("GET", "/api/scheme") => {
            let scheme = shared.engine.lock().unwrap().scheme().clone();
            json("200 OK", scheme.to_string())
        }

        ("POST", "/api/scheme") => {
            let text = String::from_utf8_lossy(body);
            match Scheme::parse(&text) {
                Ok(s) => {
                    let name = shared.save_scheme(s);
                    json("200 OK", format!("{{\"ok\":true,\"name\":\"{}\"}}", name))
                }
                Err(e) => json("400 Bad Request", format!("{{\"error\":\"{}\"}}", e.replace('"', "'"))),
            }
        }

        // ---- scheme profiles ("Control scheme" dropdown) ----
        ("GET", "/api/schemes") => {
            let (active, names) = shared.scheme_names();
            let arr: Vec<String> = names
                .iter()
                .map(|n| format!("\"{}\"", n.replace('\\', "\\\\").replace('"', "\\\"")))
                .collect();
            json(
                "200 OK",
                format!(
                    "{{\"active\":\"{}\",\"names\":[{}]}}",
                    active.replace('\\', "\\\\").replace('"', "\\\""),
                    arr.join(",")
                ),
            )
        }

        ("POST", "/api/scheme/activate") => {
            let text = String::from_utf8_lossy(body);
            match emu_input::json::parse(&text) {
                Ok(v) => {
                    let name = v.get_str("name", "");
                    if shared.activate_scheme(&name) {
                        json("200 OK", format!("{{\"ok\":true,\"name\":\"{}\"}}", name))
                    } else {
                        json(
                            "404 Not Found",
                            format!(
                                "{{\"error\":\"no such control scheme '{}' \"}}",
                                name.replace('"', "'")
                            ),
                        )
                    }
                }
                Err(e) => json("400 Bad Request", format!("{{\"error\":\"{}\"}}", e.replace('"', "'"))),
            }
        }

        // Ctrl+Shift+Q in-game scheme switch
        ("POST", "/api/scheme/cycle") => {
            let name = shared.cycle_scheme();
            json("200 OK", format!("{{\"ok\":true,\"name\":\"{}\"}}", name))
        }

        ("GET", "/api/presets") => {
            let arr: Vec<String> = emu_input::presets::all()
                .iter()
                .map(|s| s.to_string())
                .collect();
            json("200 OK", format!("[{}]", arr.join(",")))
        }

        ("POST", "/api/rotate") => {
            shared.screen.lock().unwrap().rotate();
            json("200 OK", "{\"ok\":true}".into())
        }

        ("GET", "/api/settings") => json(
            "200 OK",
            format!("{{\"volume\":{}}}", *shared.volume.lock().unwrap()),
        ),

        ("POST", "/api/settings") => {
            let text = String::from_utf8_lossy(body);
            if let Ok(v) = emu_input::json::parse(&text) {
                if let Some(vol) = v.get("volume").and_then(|j| j.as_num()) {
                    *shared.volume.lock().unwrap() = vol.clamp(0.0, 100.0) as u32;
                }
                json("200 OK", "{\"ok\":true}".into())
            } else {
                json("400 Bad Request", "{\"error\":\"bad json\"}".into())
            }
        }

        ("GET", "/api/log") => {
            let log = shared.log.lock().unwrap();
            let arr: Vec<String> = log.iter().rev().take(64).map(|l| format!("\"{}\"", l.replace('"', "'"))).collect();
            json("200 OK", format!("[{}]", arr.join(",")))
        }

        _ => http("404 Not Found", "text/plain", b"not found".to_vec()),
    }
}

/// Parse `{"events":[{"type":"key","key":"W","down":true}, ...]}`.
fn parse_input_events(text: &str) -> Result<Vec<HostEvent>, String> {
    let v = emu_input::json::parse(text)?;
    let arr = v.get("events").and_then(|e| e.as_arr()).unwrap_or(&[]);
    let mut out = Vec::new();
    for e in arr {
        let ty = e.get_str("type", "");
        match ty.as_str() {
            "key" => out.push(HostEvent::Key {
                key: e.get_str("key", ""),
                down: e.get_bool("down", false),
            }),
            "pointer" => out.push(HostEvent::Pointer {
                x: e.get_num("x", 0.5) as f32,
                y: e.get_num("y", 0.5) as f32,
            }),
            "scroll" => out.push(HostEvent::Scroll {
                dy: e.get_num("dy", 0.0) as i32,
            }),
            "look" => out.push(HostEvent::Look {
                dx: e.get_num("dx", 0.0) as f32,
                dy: e.get_num("dy", 0.0) as f32,
            }),
            other => return Err(format!("unknown event type '{}'", other)),
        }
    }
    Ok(out)
}
