//! camsnap: lay snapshot 1s/lan tu DVR KBVision/Dahua, giu trong RAM, phuc vu qua HTTP.
//! Chi dung std + md5 de binary nho (router chi con ~9MB flash).

mod admin;
mod digest;
mod dvr;
mod web;

use std::collections::HashMap;
use std::fs;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, AtomicUsize};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

pub struct Frame {
    pub jpeg: Vec<u8>,
    pub at: u64, // unix ms
}

pub struct Config {
    pub dvr_host: String, // "ip" hoac "ip:port"
    pub dvr_user: String,
    pub dvr_pass: String,
    pub channels: Vec<u32>,
    pub idle_secs: u64,
    pub mjpeg: bool, // true: giu 1 stream MJPEG moi kenh; false: lay snapshot quay vong
    pub interval_ms: u64, // khoang cach giua 2 request toi DVR (quay vong tung kenh)
    pub listen: String,
    pub web_user: Option<String>,
    pub web_pass: Option<String>,
    pub admin_user: Option<String>,
    pub admin_pass: Option<String>,
}

pub struct State {
    pub cfg: Config,
    pub cfg_path: String,
    pub frames: RwLock<HashMap<u32, Arc<Frame>>>,
    pub last_watch: AtomicU64, // unix ms cua request anh gan nhat
    pub conns: AtomicUsize,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

/// Phan tich + kiem tra noi dung file cau hinh. Dung chung cho luc khoi dong va luc luu tu trang admin,
/// de file sai khong bao gio duoc ghi xuong (tranh service khong len lai duoc sau restart).
pub fn parse_config(text: &str) -> Result<Config, String> {
    let mut m = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let v = v.split(" #").next().unwrap_or("").trim().trim_matches('"');
            m.insert(k.trim().to_string(), v.to_string());
        }
    }
    let get = |k: &str| m.get(k).filter(|v| !v.is_empty()).cloned();
    let need = |k: &str| get(k).ok_or(format!("thieu {k}"));

    let channels: Vec<u32> = need("CHANNELS")?
        .split([' ', ','])
        .filter(|s| !s.is_empty())
        .map(|s| {
            s.parse()
                .map_err(|_| format!("CHANNELS: '{s}' khong phai so kenh"))
        })
        .collect::<Result<_, _>>()?;
    if channels.is_empty() {
        return Err("CHANNELS khong duoc rong".into());
    }
    let idle_secs = match get("IDLE") {
        Some(v) => v
            .parse()
            .map_err(|_| format!("IDLE: '{v}' khong phai so giay"))?,
        None => 10,
    };
    let interval_ms: u64 = match get("INTERVAL_MS") {
        Some(v) => v
            .parse()
            .ok()
            .filter(|n| (100..=60_000).contains(n))
            .ok_or_else(|| format!("INTERVAL_MS: '{v}' phai la so ms tu 100 den 60000"))?,
        None => 1000,
    };
    let mjpeg = match get("MODE").as_deref() {
        None | Some("snapshot") => false,
        Some("mjpeg") => true,
        Some(v) => return Err(format!("MODE: '{v}' phai la snapshot hoac mjpeg")),
    };
    let listen = get("LISTEN").unwrap_or_else(|| "0.0.0.0:8081".into());
    for a in listen.split([' ', ',']).filter(|a| !a.is_empty()) {
        a.parse::<SocketAddr>()
            .map_err(|_| format!("LISTEN: '{a}' khong phai dia chi ip:cong hop le"))?;
    }
    let pair = |u: &str, p: &str| -> Result<(Option<String>, Option<String>), String> {
        match (get(u), get(p)) {
            (Some(a), Some(b)) => Ok((Some(a), Some(b))),
            (None, None) => Ok((None, None)),
            _ => Err(format!("{u} va {p} phai di cung nhau")),
        }
    };
    let (web_user, web_pass) = pair("WEB_USER", "WEB_PASS")?;
    let (admin_user, admin_pass) = pair("ADMIN_USER", "ADMIN_PASS")?;

    Ok(Config {
        dvr_host: need("DVR_HOST")?,
        dvr_user: need("DVR_USER")?,
        dvr_pass: need("DVR_PASS")?,
        channels,
        idle_secs,
        mjpeg,
        interval_ms,
        listen,
        web_user,
        web_pass,
        admin_user,
        admin_pass,
    })
}

fn load_config(path: &str) -> Config {
    let text = fs::read_to_string(path).unwrap_or_else(|e| {
        eprintln!("khong doc duoc {path}: {e}");
        std::process::exit(1)
    });
    parse_config(&text).unwrap_or_else(|e| {
        eprintln!("cau hinh {path} sai: {e}");
        std::process::exit(1)
    })
}

fn main() {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "/etc/camsnap.conf".into());
    let cfg = load_config(&path);
    let state = Arc::new(State {
        cfg,
        cfg_path: path,
        frames: RwLock::new(HashMap::new()),
        last_watch: AtomicU64::new(0),
        conns: AtomicUsize::new(0),
    });

    if state.cfg.mjpeg {
        // Moi kenh 1 stream MJPEG giu mo, so le luc ket noi de DVR khong nhan nhieu ket noi cung luc
        let n = state.cfg.channels.len() as u64;
        for (i, &ch) in state.cfg.channels.iter().enumerate() {
            let st = state.clone();
            let offset = std::time::Duration::from_millis(400 * i as u64 % (400 * n.max(1)));
            std::thread::Builder::new()
                .stack_size(128 * 1024)
                .spawn(move || dvr::stream_worker(st, ch, offset))
                .unwrap();
        }
    } else {
        // 1 luong quay vong tung kenh, moi INTERVAL_MS chi 1 request toi DVR
        let st = state.clone();
        std::thread::Builder::new()
            .stack_size(128 * 1024)
            .spawn(move || dvr::poller(st))
            .unwrap();
    }
    web::serve(state);
}

#[cfg(test)]
mod tests {
    use super::*;

    const OK: &str = "DVR_HOST=\"1.2.3.4\"\nDVR_USER=a\nDVR_PASS=b\nCHANNELS=\"1 2 3\"\nLISTEN=\"127.0.0.1:8081 10.0.0.1:8081\"\n";

    #[test]
    fn config_ok() {
        let c = parse_config(OK).unwrap();
        assert_eq!(c.channels, vec![1, 2, 3]);
        assert_eq!(c.idle_secs, 10);
        assert_eq!(c.interval_ms, 1000);
        assert!(!c.mjpeg);
        assert!(parse_config(&format!("{OK}MODE=mjpeg\n")).unwrap().mjpeg);
        assert!(parse_config(&format!("{OK}MODE=x\n")).is_err());
    }

    #[test]
    fn config_errors() {
        assert!(parse_config(&OK.replace("CHANNELS=\"1 2 3\"", "CHANNELS=\"1 x\"")).is_err());
        assert!(parse_config(&OK.replace("DVR_PASS=b\n", "")).is_err());
        assert!(parse_config(&OK.replace("127.0.0.1:8081", "127.0.0.1")).is_err());
        assert!(parse_config(&format!("{OK}ADMIN_USER=x\n")).is_err());
        assert!(parse_config(&format!("{OK}INTERVAL_MS=5\n")).is_err());
        assert_eq!(
            parse_config(&format!("{OK}INTERVAL_MS=700\n"))
                .unwrap()
                .interval_ms,
            700
        );
    }
}
