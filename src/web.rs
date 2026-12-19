//! Web server toi thieu tren std: trang chu, danh sach kenh, anh JPEG tu RAM.

use crate::{State, admin, now_ms};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

const INDEX: &str = include_str!("../web/index.html");
const MAX_CONNS: usize = 32;
const MAX_HEAD: usize = 16 * 1024;
const MAX_BODY: usize = 64 * 1024;
const MAX_AGE_MS: u64 = 5000; // anh cu hon nay coi nhu chua co
const RTSP_MAX_AGE_MS: u64 = 15000; // camera RTSP quay vong tuan tu nen anh cham hon

fn is_rtsp(st: &State, ch: u32) -> bool {
    let n = st.cfg.rtsp_cams.len();
    let top = ch >= crate::RTSP_BASE && ((ch - crate::RTSP_BASE) as usize) < n;
    let bottom = ch >= crate::RTSP_SPLIT_BASE
        && st
            .cfg
            .rtsp_split
            .get((ch - crate::RTSP_SPLIT_BASE) as usize)
            .copied()
            .unwrap_or(false);
    top || bottom
}

pub fn b64(input: &[u8]) -> String {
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

pub fn respond(s: &mut TcpStream, status: &str, ctype: &str, extra: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n{extra}\r\n",
        body.len()
    );
    let _ = s.write_all(head.as_bytes());
    let _ = s.write_all(body);
}

pub struct Req {
    pub method: String,
    pub path: String,
    pub query: String,
    headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Req {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Doc 1 request HTTP (dong dau, header, body theo Content-Length). None neu loi/qua lon.
fn read_req(s: &mut TcpStream) -> Option<Req> {
    let mut buf: Vec<u8> = Vec::new();
    let mut tmp = [0u8; 4096];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > MAX_HEAD {
            return None;
        }
        match s.read(&mut tmp) {
            Ok(0) | Err(_) => return None,
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.lines();
    let mut parts = lines.next()?.split_whitespace();
    let (method, target) = (parts.next()?.to_string(), parts.next()?.to_string());
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    let mut req = Req {
        method,
        path: path.to_string(),
        query: query.to_string(),
        headers,
        body: Vec::new(),
    };
    let len: usize = req
        .header("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if len > MAX_BODY {
        return None;
    }
    let mut body = buf[head_end + 4..].to_vec();
    while body.len() < len {
        match s.read(&mut tmp) {
            Ok(0) | Err(_) => return None,
            Ok(n) => body.extend_from_slice(&tmp[..n]),
        }
    }
    body.truncate(len);
    req.body = body;
    Some(req)
}

fn handle(mut s: TcpStream, st: Arc<State>, expect_auth: Option<String>) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(10)));
    let Some(req) = read_req(&mut s) else {
        return;
    };
    if req.path == "/admin" || req.path.starts_with("/api/admin/") {
        return admin::handle(&mut s, &st, &req);
    }
    if req.method != "GET" {
        return respond(&mut s, "405 Method Not Allowed", "text/plain", "", b"405");
    }
    if let Some(want) = expect_auth
        && req.header("authorization") != Some(want.as_str())
    {
        return respond(
            &mut s,
            "401 Unauthorized",
            "text/plain",
            "WWW-Authenticate: Basic realm=\"camera\"\r\n",
            b"401",
        );
    }
    let path = req.path.as_str();
    match path {
        "/" | "/index.html" => respond(
            &mut s,
            "200 OK",
            "text/html; charset=utf-8",
            "",
            INDEX.as_bytes(),
        ),
        "/api/channels" => {
            let list: Vec<String> = st
                .cfg
                .channels
                .iter()
                .copied()
                .chain((0..st.cfg.rtsp_cams.len() as u32).map(|i| crate::RTSP_BASE + i))
                .chain(
                    (0..st.cfg.rtsp_split.len() as u32)
                        .filter(|&i| st.cfg.rtsp_split[i as usize])
                        .map(|i| crate::RTSP_SPLIT_BASE + i),
                )
                .map(|c| c.to_string())
                .collect();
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
            let max_age = |st: &State, c: Option<u32>| match c {
                Some(c) if is_rtsp(st, c) => RTSP_MAX_AGE_MS,
                _ => MAX_AGE_MS,
            };
            match frame {
                Some(f) if now_ms().saturating_sub(f.at) <= max_age(&st, ch) => {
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
        p if p.starts_with("/hd/ch") && p.ends_with(".jpg") => {
            st.last_watch.store(now_ms(), Ordering::Relaxed);
            let ch: Option<u32> = p["/hd/ch".len()..p.len() - 4]
                .parse()
                .ok()
                .filter(|c| st.cfg.channels.contains(c) || is_rtsp(&st, *c));
            // Camera RTSP khong co luong HD rieng: dung lai anh moi nhat
            let hd = |c: u32| {
                if is_rtsp(&st, c) {
                    st.frames
                        .read()
                        .unwrap()
                        .get(&c)
                        .cloned()
                        .ok_or(String::new())
                } else {
                    crate::dvr::hd_snapshot(&st, c)
                }
            };
            match ch.map(hd) {
                Some(Ok(f)) => respond(&mut s, "200 OK", "image/jpeg", "", &f.jpeg),
                Some(Err(_)) => respond(
                    &mut s,
                    "503 Service Unavailable",
                    "text/plain",
                    "Retry-After: 1\r\n",
                    b"busy",
                ),
                None => respond(&mut s, "404 Not Found", "text/plain", "", b"404"),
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
