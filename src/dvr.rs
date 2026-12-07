//! Client HTTP toi thieu lay snapshot tu DVR (Dahua/KBVision) + worker moi kenh.

use crate::digest::{self, Challenge};
use crate::{Frame, State, now_ms};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

/// Nonce digest dung chung giua cac kenh (DVR huy nonce cu khi cap nonce moi).
/// Chi khoa trong luc tinh header, khong khoa luc cho DVR tra anh -> cac kenh lay song song.
static CHAL: std::sync::Mutex<Option<Challenge>> = std::sync::Mutex::new(None);

const MAX_BODY: usize = 4 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(3);

struct Resp {
    status: u16,
    www_auth: Option<String>,
    body: Vec<u8>,
}

fn find(h: &[u8], n: &[u8]) -> Option<usize> {
    h.windows(n.len()).position(|w| w == n)
}

fn dechunk(mut b: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let e = find(b, b"\r\n")?;
        let size = usize::from_str_radix(
            std::str::from_utf8(&b[..e]).ok()?.split(';').next()?.trim(),
            16,
        )
        .ok()?;
        b = &b[e + 2..];
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(b.get(..size)?);
        b = b.get(size + 2..)?;
    }
}

fn get(host: &str, uri: &str, auth: Option<&str>) -> std::io::Result<Resp> {
    let addr_str = if host.contains(':') {
        host.to_string()
    } else {
        format!("{host}:80")
    };
    let addr = addr_str
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| std::io::Error::other("khong phan giai duoc DVR_HOST"))?;
    let mut s = TcpStream::connect_timeout(&addr, TIMEOUT)?;
    s.set_read_timeout(Some(TIMEOUT))?;
    s.set_write_timeout(Some(TIMEOUT))?;
    let mut req = format!(
        "GET {uri} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nAccept: image/jpeg\r\n"
    );
    if let Some(a) = auth {
        req += &format!("Authorization: {a}\r\n");
    }
    req += "\r\n";
    s.write_all(req.as_bytes())?;

    let mut raw = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let n = match s.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if !raw.is_empty() && e.kind() == std::io::ErrorKind::ConnectionReset => break,
            Err(e) => return Err(e),
        };
        raw.extend_from_slice(&buf[..n]);
        if raw.len() > MAX_BODY {
            return Err(std::io::Error::other("phan hoi qua lon"));
        }
    }
    let he = find(&raw, b"\r\n\r\n")
        .ok_or_else(|| std::io::Error::other(format!("phan hoi sai ({} bytes)", raw.len())))?;
    let head = String::from_utf8_lossy(&raw[..he]).to_string();
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let (mut www_auth, mut chunked) = (None, false);
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            match k.trim().to_ascii_lowercase().as_str() {
                "www-authenticate" if v.trim().to_ascii_lowercase().starts_with("digest") => {
                    www_auth = Some(v.trim().to_string())
                }
                "transfer-encoding" => chunked = v.to_ascii_lowercase().contains("chunked"),
                _ => {}
            }
        }
    }
    let body = &raw[he + 4..];
    let body = if chunked {
        dechunk(body).ok_or_else(|| std::io::Error::other("chunked loi"))?
    } else {
        body.to_vec()
    };
    Ok(Resp {
        status,
        www_auth,
        body,
    })
}

/// Lay 1 anh. Dung lai nonce digest da luu, neu bi 401 thi xin nonce moi va thu lai.
fn snapshot(st: &State, ch: u32) -> Result<Vec<u8>, String> {
    let uri = format!("/cgi-bin/snapshot.cgi?channel={ch}");
    let c = &st.cfg;
    let mut retried = false;
    for _ in 0..4 {
        let auth = CHAL
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
            .map(|x| x.authorize(&c.dvr_user, &c.dvr_pass, &uri));
        let r = match get(&c.dvr_host, &uri, auth.as_deref()) {
            Ok(r) => r,
            // DVR hay dong ket noi ngay (0 bytes): thu lai 1 lan sau 400ms thay vi nghi lau
            Err(_) if !retried => {
                retried = true;
                std::thread::sleep(Duration::from_millis(400));
                continue;
            }
            Err(e) => return Err(e.to_string()),
        };
        match r.status {
            200 if r.body.starts_with(&[0xFF, 0xD8]) => return Ok(r.body),
            200 => return Err("phan hoi khong phai JPEG".into()),
            401 => match r.www_auth.as_deref().and_then(digest::parse_challenge) {
                Some(new) => {
                    let mut g = CHAL.lock().unwrap_or_else(|e| e.into_inner());
                    // Chi coi la sai mat khau khi vua gui nonce moi nhat ma van bi tu choi
                    let fresh =
                        auth.is_some() && g.as_ref().map(|o| o.nonce == new.nonce).unwrap_or(false);
                    if fresh {
                        return Err("sai user/mat khau DVR (401)".into());
                    }
                    *g = Some(new);
                }
                None => return Err("401 khong co digest challenge".into()),
            },
            s => return Err(format!("HTTP {s}")),
        }
    }
    Err("xac thuc that bai".into())
}

pub fn worker(st: Arc<State>, ch: u32, offset: Duration) {
    std::thread::sleep(offset);
    let mut last_err = String::new();
    let mut errs = false;
    loop {
        let t0 = now_ms();
        let watched = t0.saturating_sub(st.last_watch.load(std::sync::atomic::Ordering::Relaxed))
            <= st.cfg.idle_secs * 1000;
        if watched {
            match snapshot(&st, ch) {
                Ok(jpeg) => {
                    last_err.clear();
                    st.frames
                        .write()
                        .unwrap()
                        .insert(ch, Arc::new(Frame { jpeg, at: now_ms() }));
                }
                Err(e) => {
                    errs = true;
                    if e != last_err {
                        eprintln!("kenh {ch}: {e}");
                        last_err = e;
                    }
                }
            }
        }
        if errs {
            // DVR dang qua tai/tu choi: nghi lau hon de khong don dap them
            errs = false;
            std::thread::sleep(Duration::from_millis(1500));
        }
        let spent = now_ms() - t0;
        std::thread::sleep(Duration::from_millis(1000u64.saturating_sub(spent).max(50)));
    }
}
