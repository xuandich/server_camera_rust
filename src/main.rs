//! camsnap: lay snapshot 1s/lan tu DVR KBVision/Dahua, giu trong RAM, phuc vu qua HTTP.
//! Chi dung std + md5 de binary nho (router chi con ~9MB flash).

mod digest;
mod dvr;
mod web;

use std::collections::HashMap;
use std::fs;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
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
    pub listen: String,
    pub web_user: Option<String>,
    pub web_pass: Option<String>,
}

pub struct State {
    pub cfg: Config,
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

fn load_config(path: &str) -> Config {
    let text = fs::read_to_string(path).unwrap_or_else(|e| {
        eprintln!("khong doc duoc {path}: {e}");
        std::process::exit(1)
    });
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
    let need = |k: &str| {
        get(k).unwrap_or_else(|| {
            eprintln!("thieu {k} trong {path}");
            std::process::exit(1)
        })
    };
    Config {
        dvr_host: need("DVR_HOST"),
        dvr_user: need("DVR_USER"),
        dvr_pass: need("DVR_PASS"),
        channels: need("CHANNELS")
            .split([' ', ','])
            .filter_map(|s| s.parse().ok())
            .collect(),
        idle_secs: get("IDLE").and_then(|v| v.parse().ok()).unwrap_or(10),
        listen: get("LISTEN").unwrap_or_else(|| "0.0.0.0:8081".into()),
        web_user: get("WEB_USER"),
        web_pass: get("WEB_PASS"),
    }
}

fn main() {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "/etc/camsnap.conf".into());
    let cfg = load_config(&path);
    let state = Arc::new(State {
        cfg,
        frames: RwLock::new(HashMap::new()),
        last_watch: AtomicU64::new(0),
        conns: AtomicUsize::new(0),
    });

    for &ch in &state.cfg.channels {
        let st = state.clone();
        std::thread::Builder::new()
            .stack_size(128 * 1024)
            .spawn(move || dvr::worker(st, ch))
            .unwrap();
    }
    web::serve(state);
    let _ = Ordering::Relaxed; // keep import used on all cfgs
}
