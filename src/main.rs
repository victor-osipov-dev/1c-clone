// Headless HTTP server for the 1C clone (Rust rewrite).
// Contract mirrors the C# clone: GET /state, GET /action?op=...&text=...&path=...
// State lives in api::Session (core::Db + forms runtime); GUI lives in
// src/bin/gui.rs (egui); /shot is not implemented headless (501).
// Optional env CLONE1C_BASE=<path to 1Cv8.1CD>: load catalogs/documents from
// the real infobase via core::persist::load_from_cd1 and use that Db snapshot
// for every fresh enterprise.open; otherwise sessions use demo_configuration.
use clone1c_rust::api::{self, Session};
use clone1c_rust::core::Db;
use clone1c_rust::jesc;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::Mutex;

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                let h = (b[i + 1] as char).to_digit(16);
                let l = (b[i + 2] as char).to_digit(16);
                if let (Some(h), Some(l)) = (h, l) {
                    out.push((h * 16 + l) as u8);
                    i += 3;
                } else {
                    out.push(b[i]);
                    i += 1;
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_get(q: &str, key: &str) -> String {
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return pct_decode(v);
            }
        }
    }
    String::new()
}

fn respond(stream: &mut TcpStream, code: u16, body: &str) {
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        code,
        if code == 200 { "OK" } else { "Error" },
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body.as_bytes());
    let _ = stream.flush();
}

fn handle(mut stream: TcpStream, app: &Mutex<Option<Session>>, base: &Option<Db>) {
    let mut buf = [0u8; 8192];
    let n = match stream.read(&mut buf) {
        Ok(n) => n,
        Err(_) => return,
    };
    let req = String::from_utf8_lossy(&buf[..n]).into_owned();
    let first = req.lines().next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let _method = parts.next().unwrap_or("");
    let url = parts.next().unwrap_or("/");
    let (path, query) = match url.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (url.to_string(), String::new()),
    };
    match path.as_str() {
        "/state" => {
            let a = app.lock().unwrap();
            respond(&mut stream, 200, &api::state_json(a.as_ref()));
        }
        "/action" => {
            let op = query_get(&query, "op");
            let text = query_get(&query, "text");
            let p = query_get(&query, "path");
            let mut a = app.lock().unwrap();
            let (ok, detail) = if op == "enterprise.open" {
                // Reset to a fresh session over the same base snapshot (or demo).
                *a = Some(match base {
                    Some(db) => Session::with_db(db.clone()),
                    None => Session::new(),
                });
                (true, "enterprise-opened".to_string())
            } else {
                match a.as_mut() {
                    Some(session) => session.apply_op(&op, &text, &p),
                    None => (false, "no enterprise window".to_string()),
                }
            };
            let body = format!(
                "{{\"ok\":{},\"op\":{},\"detail\":{}}}",
                ok,
                jesc(&op),
                jesc(&detail)
            );
            respond(&mut stream, 200, &body);
        }
        "/shot" => {
            respond(
                &mut stream,
                501,
                "{\"ok\":false,\"error\":\"headless server: use the egui GUI binary for screenshots\"}",
            );
        }
        _ => respond(&mut stream, 404, "{\"ok\":false,\"error\":\"not found\"}"),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut port: u16 = 8792;
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--port" && i + 1 < args.len() {
            port = args[i + 1].parse().unwrap_or(port);
            i += 2;
        } else {
            i += 1;
        }
    }

    // Optional real base snapshot for CLONE1C_BASE; fall back to demo on error.
    let base: Option<Db> = match std::env::var("CLONE1C_BASE") {
        Ok(p) if !p.trim().is_empty() => match Session::open_base(Path::new(p.trim())) {
            Ok(session) => {
                eprintln!("loaded base {} ({} catalogs, {} documents)", p.trim(), session.db.catalogs.len(), session.db.documents.len());
                Some(session.db)
            }
            Err(e) => {
                eprintln!("warning: failed to load CLONE1C_BASE={}: {}; using demo", p, e);
                None
            }
        },
        _ => None,
    };

    let listener = TcpListener::bind(("127.0.0.1", port)).expect("bind failed");
    eprintln!("1c-clone-rust (headless) listening on 127.0.0.1:{}", port);
    let app: Mutex<Option<Session>> = Mutex::new(None);
    for stream in listener.incoming() {
        if let Ok(s) = stream {
            handle(s, &app, &base);
        }
    }
}
