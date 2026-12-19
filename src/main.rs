//! camsnap: lay snapshot 1s/lan tu DVR KBVision/Dahua, giu trong RAM, phuc vu qua HTTP.
//! Chi dung std + md5 de binary nho (router chi con ~9MB flash).

mod admin;
mod cabac_tables;
mod cam;
mod digest;
mod dvr;
mod h264;
mod h265;
mod jpeg;
mod jpeg_tables;
mod rtsp;
mod web;

use std::collections::HashMap;
use std::fs;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, AtomicUsize};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

/// Kenh web cua camera RTSP thu i la RTSP_BASE + i (kenh DVR dung so 1, 2, 3...).
pub const RTSP_BASE: u32 = 101;
/// Camera RTSP co 2 mat trong 1 khung (URL co duoi `#split`): nua tren = RTSP_BASE + i,
/// nua duoi = RTSP_SPLIT_BASE + i.
pub const RTSP_SPLIT_BASE: u32 = 201;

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
    pub rtsp_cams: Vec<String>, // URL rtsp://host[:cong]/duong-dan
    pub rtsp_split: Vec<bool>, // song song voi rtsp_cams: tach khung thanh 2 anh tren/duoi
    pub rtsp_user: String,
    pub rtsp_pass: String,
    pub rtsp_interval_ms: u64, // nghi giua 2 lan lay anh (quay vong tung camera)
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
    let mut rtsp_cams: Vec<String> = Vec::new();
    let mut rtsp_split: Vec<bool> = Vec::new();
    for u in get("RTSP_CAMS")
        .unwrap_or_default()
        .split([' ', ','])
        .filter(|s| !s.is_empty())
    {
        let (url, split) = match u.strip_suffix("#split") {
            Some(x) => (x, true),
            None => (u, false),
        };
        if rtsp::parse_url(url).is_none() {
            return Err(format!(
                "RTSP_CAMS: '{u}' khong phai rtsp://host[:cong]/duong-dan[#split]"
            ));
        }
        rtsp_cams.push(url.to_string());
        rtsp_split.push(split);
    }
    let (rtsp_user, rtsp_pass) = pair("RTSP_USER", "RTSP_PASS")?;
    if !rtsp_cams.is_empty() && rtsp_user.is_none() {
        return Err("RTSP_CAMS can RTSP_USER va RTSP_PASS".into());
    }
    let rtsp_interval_ms: u64 = match get("RTSP_INTERVAL_MS") {
        Some(v) => v
            .parse()
            .ok()
            .filter(|n| (200..=60_000).contains(n))
            .ok_or_else(|| format!("RTSP_INTERVAL_MS: '{v}' phai la so ms tu 200 den 60000"))?,
        None => 1000,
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
        rtsp_cams,
        rtsp_split,
        rtsp_user: rtsp_user.unwrap_or_default(),
        rtsp_pass: rtsp_pass.unwrap_or_default(),
        rtsp_interval_ms,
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

/// `camsnap rtsp-grab URL USER PASS OUT.h264`: lay 1 khung I, ghi Annex-B (de thu/go loi).
fn rtsp_grab(a: &[String]) {
    let [url, user, pass, out] = a else {
        eprintln!("dung: camsnap rtsp-grab URL USER PASS OUT.h264");
        std::process::exit(2);
    };
    match rtsp::grab_keyframe(url, user, pass, std::time::Duration::from_secs(12)) {
        Ok(k) => {
            let b = k.to_annexb();
            fs::write(out, &b).expect("ghi file");
            println!("ok: {} NAL, {} byte", k.slices.len(), b.len());
        }
        Err(e) => {
            eprintln!("loi: {e}");
            std::process::exit(1);
        }
    }
}

/// `camsnap h264-decode IN.h264 OUT.yuv [deblock]`: giai ma khung I Annex-B ra YUV 4:2:0 (go loi).
fn h264_decode(a: &[String]) {
    let [inp, out, rest @ ..] = a else {
        eprintln!("dung: camsnap h264-decode IN.h264 OUT.yuv [deblock]");
        std::process::exit(2);
    };
    let data = fs::read(inp).expect("doc file");
    let h265 = inp.ends_with(".h265");
    let mut k = rtsp::KeyFrame::default();
    if h265 {
        k.codec = rtsp::Codec::H265;
    }
    for part in data.split(|_| false).flat_map(|d| split_annexb(d)) {
        match (h265, part[0] & 31, (part[0] >> 1) & 0x3f) {
            (false, 7, _) | (true, _, 33) => k.sps = part.to_vec(),
            (false, 8, _) | (true, _, 34) => k.pps = part.to_vec(),
            (true, _, 32) => k.vps = part.to_vec(),
            _ => k.slices.push(part.to_vec()),
        }
    }
    let t0 = std::time::Instant::now();
    let res = if h265 {
        h265::decode(&k)
    } else {
        h264::decode(&k, !rest.is_empty())
    };
    match res {
        Ok(y) if h265 && out.ends_with(".jpg") && rest.first().is_some_and(|r| r == "split") => {
            // Camera 2 mat: ghi OUT_top.jpg + OUT_bottom.jpg
            let mid = (y.h / 2) & !1;
            let base = out.trim_end_matches(".jpg");
            for (name, img) in [("top", y.rows(0, mid)), ("bottom", y.rows(mid, mid * 2))] {
                fs::write(format!("{base}_{name}.jpg"), jpeg::encode(&img, 80)).expect("ghi file");
            }
            println!(
                "ok {}x{} -> 2 anh {}x{}, {:?}",
                y.w,
                y.h,
                y.w,
                mid,
                t0.elapsed()
            );
        }
        Ok(y) if out.ends_with(".jpg") => {
            let j = jpeg::encode(&y, 80);
            fs::write(out, &j).expect("ghi file");
            println!(
                "ok {}x{} jpeg {} byte, {:?}",
                y.w,
                y.h,
                j.len(),
                t0.elapsed()
            );
        }
        Ok(y) => {
            let mut o = Vec::new();
            for r in 0..y.h {
                o.extend_from_slice(&y.y[r * y.stride_y..r * y.stride_y + y.w]);
            }
            for p in [&y.u, &y.v] {
                for r in 0..y.h / 2 {
                    o.extend_from_slice(&p[r * y.stride_c..r * y.stride_c + y.w / 2]);
                }
            }
            fs::write(out, o).expect("ghi file");
            println!("ok {}x{} {:?}", y.w, y.h, t0.elapsed());
        }
        Err(e) => {
            eprintln!("loi: {e}");
            std::process::exit(1);
        }
    }
}

fn split_annexb(d: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= d.len() {
        if d[i] == 0 && d[i + 1] == 0 && d[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    starts
        .iter()
        .enumerate()
        .map(|(k, &s)| {
            let mut e = starts.get(k + 1).map_or(d.len(), |n| n - 3);
            while e > s && d[e - 1] == 0 {
                e -= 1;
            }
            &d[s..e]
        })
        .collect()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("h264-decode") {
        return h264_decode(&args[2..]);
    }
    if args.get(1).map(String::as_str) == Some("rtsp-grab") {
        return rtsp_grab(&args[2..]);
    }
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
    if !state.cfg.rtsp_cams.is_empty() {
        // Giai ma H.264 can nhieu stack hon cac luong con lai
        for i in 0..state.cfg.rtsp_cams.len() {
            let st = state.clone();
            std::thread::Builder::new()
                .stack_size(512 * 1024)
                .spawn(move || {
                    cam::worker(st, i, std::time::Duration::from_millis(1500 * i as u64))
                })
                .unwrap();
        }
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
    fn config_rtsp() {
        let ok = format!(
            "{OK}RTSP_CAMS=\"rtsp://10.0.0.5:554/a rtsp://10.0.0.6/b\"\nRTSP_USER=u\nRTSP_PASS=p\n"
        );
        let c = parse_config(&ok).unwrap();
        assert_eq!(c.rtsp_cams.len(), 2);
        assert_eq!(c.rtsp_interval_ms, 1000);
        assert!(parse_config(&format!("{OK}RTSP_CAMS=\"rtsp://x/a\"\n")).is_err());
        assert!(parse_config(&ok.replace("rtsp://10.0.0.6/b", "http://x")).is_err());
        assert!(parse_config(&format!("{ok}RTSP_INTERVAL_MS=10\n")).is_err());
        assert!(parse_config(OK).unwrap().rtsp_cams.is_empty());
        let sp = ok.replace("10.0.0.6/b", "10.0.0.6/b#split");
        let c = parse_config(&sp).unwrap();
        assert_eq!(c.rtsp_cams[1], "rtsp://10.0.0.6/b");
        assert_eq!(c.rtsp_split, vec![false, true]);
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
