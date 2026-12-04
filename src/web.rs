//! Web server toi thieu tren std: trang chu, danh sach kenh, anh JPEG tu RAM.

use crate::{State, now_ms};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

const INDEX: &str = include_str!("../web/index.html");
const MAX_CONNS: usize = 32;
const MAX_AGE_MS: u64 = 5000; // anh cu hon nay coi nhu chua co

fn b64(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut o = String::new();
    for c in input.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                o.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                o.push('=');
            }
        }
    }
    o
}

fn respond(s: &mut TcpStream, status: &str, ctype: &str, extra: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n{extra}\r\n",
        body.len()
    );
    let _ = s.write_all(head.as_bytes());
    let _ = s.write_all(body);
}

fn handle(mut s: TcpStream, st: Arc<State>, expect_auth: Option<String>) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(10)));
    let mut buf = vec![0u8; 8192];
    let mut len = 0;
    while len < buf.len() {
        match s.read(&mut buf[len..]) {
            Ok(0) | Err(_) => return,
            Ok(n) => len += n,
        }
        if buf[..len].windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    let req = String::from_utf8_lossy(&buf[..len]).to_string();
    let mut lines = req.lines();
    let mut parts = lines.next().unwrap_or("").split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    if method != "GET" {
        return respond(&mut s, "405 Method Not Allowed", "text/plain", "", b"405");
    }
    if let Some(want) = expect_auth {
        let ok = lines.any(|l| {
            l.split_once(':')
                .map(|(k, v)| k.eq_ignore_ascii_case("authorization") && v.trim() == want)
                .unwrap_or(false)
        });
        if !ok {
            return respond(
                &mut s,
                "401 Unauthorized",
                "text/plain",
                "WWW-Authenticate: Basic realm=\"camera\"\r\n",
                b"401",
            );
        }
    }
    let path = target.split('?').next().unwrap_or("");
    match path {
        "/" | "/index.html" => respond(
            &mut s,
            "200 OK",
            "text/html; charset=utf-8",
            "",
            INDEX.as_bytes(),
        ),
        "/api/channels" => {
            let list: Vec<String> = st.cfg.channels.iter().map(|c| c.to_string()).collect();
            respond(
                &mut s,
                "200 OK",
                "text/plain",
                "",
                list.join("\n").as_bytes(),
            )
        }
        p if p.starts_with("/snap/ch") && p.ends_with(".jpg") => {
            // Moi request anh = "dang co nguoi xem" -> worker se lay anh tu DVR
            st.last_watch.store(now_ms(), Ordering::Relaxed);
            let ch: Option<u32> = p["/snap/ch".len()..p.len() - 4].parse().ok();
            let frame = ch.and_then(|c| st.frames.read().unwrap().get(&c).cloned());
            match frame {
                Some(f) if now_ms().saturating_sub(f.at) <= MAX_AGE_MS => {
                    respond(&mut s, "200 OK", "image/jpeg", "", &f.jpeg)
                }
                _ => respond(
                    &mut s,
                    "503 Service Unavailable",
                    "text/plain",
                    "Retry-After: 1\r\n",
                    b"waiting",
                ),
            }
        }
        _ => respond(&mut s, "404 Not Found", "text/plain", "", b"404"),
    }
}

/// `LISTEN` co the la nhieu dia chi cach nhau bang dau cach/phay. Moi dia chi 1 thread;
/// neu chua bind duoc (vd: interface ZeroTier chua len) thi thu lai moi 2 giay.
pub fn serve(st: Arc<State>) {
    let auth = match (&st.cfg.web_user, &st.cfg.web_pass) {
        (Some(u), Some(p)) => Some(format!("Basic {}", b64(format!("{u}:{p}").as_bytes()))),
        _ => None,
    };
    let addrs: Vec<String> = st
        .cfg
        .listen
        .split([' ', ','])
        .filter(|a| !a.is_empty())
        .map(String::from)
        .collect();
    let handles: Vec<_> = addrs
        .into_iter()
        .map(|addr| {
            let (st, auth) = (st.clone(), auth.clone());
            std::thread::spawn(move || listen(addr, st, auth))
        })
        .collect();
    for h in handles {
        let _ = h.join();
    }
}

fn listen(addr: String, st: Arc<State>, auth: Option<String>) {
    let l = loop {
        match TcpListener::bind(&addr) {
            Ok(l) => break l,
            Err(e) => {
                eprintln!("chua bind duoc {addr}: {e}, thu lai sau 2s");
                std::thread::sleep(Duration::from_secs(2));
            }
        }
    };
    eprintln!("camsnap nghe tai http://{addr}");
    for conn in l.incoming().flatten() {
        if st.conns.load(Ordering::Relaxed) >= MAX_CONNS {
            continue; // qua tai: bo ket noi
        }
        st.conns.fetch_add(1, Ordering::Relaxed);
        let (st2, a) = (st.clone(), auth.clone());
        let r = std::thread::Builder::new()
            .stack_size(128 * 1024)
            .spawn(move || {
                handle(conn, st2.clone(), a);
                st2.conns.fetch_sub(1, Ordering::Relaxed);
            });
        if r.is_err() {
            st.conns.fetch_sub(1, Ordering::Relaxed);
        }
    }
}
