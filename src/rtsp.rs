//! Client RTSP toi thieu (RTP qua TCP interleaved) lay 1 khung I H.264 tu camera IP.
//!
//! Mo luong, doi khung IDR dau tien, roi TEARDOWN ngay (camera Yoosee chi cho vai phien).
//! Khong kiem tra header `Transport` tra ve (firmware Yoosee tra thieu `/TCP`, ffmpeg tu choi).

use crate::digest::{self, Challenge};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

const IO_TIMEOUT: Duration = Duration::from_secs(3);
const KEEPALIVE: Duration = Duration::from_secs(25);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const MAX_BUF: usize = 4 * 1024 * 1024;

#[derive(Default, Debug, Clone, Copy, PartialEq)]
pub enum Codec {
    #[default]
    H264,
    H265,
}

/// Mot khung I: (VPS) + SPS + PPS + cac NAL cua khung IDR (khong co start code).
#[derive(Default, Debug)]
pub struct KeyFrame {
    pub codec: Codec,
    pub vps: Vec<u8>, // chi H.265
    pub sps: Vec<u8>,
    pub pps: Vec<u8>,
    pub slices: Vec<Vec<u8>>,
}

impl KeyFrame {
    /// Chuoi Annex-B (00 00 00 01 + NAL), cho ffmpeg/ffprobe kiem tra.
    pub fn to_annexb(&self) -> Vec<u8> {
        let mut o = Vec::new();
        let ps = [&self.vps, &self.sps, &self.pps];
        for n in ps.into_iter().chain(self.slices.iter()) {
            if n.is_empty() {
                continue;
            }
            o.extend_from_slice(&[0, 0, 0, 1]);
            o.extend_from_slice(n);
        }
        o
    }
}

/// `rtsp://host[:port]/path` -> (host:port, path). Bo qua `user:pass@` neu co.
pub fn parse_url(url: &str) -> Option<(String, u16, String)> {
    let rest = url.strip_prefix("rtsp://")?;
    let (auth_host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let host_port = auth_host.rsplit('@').next()?;
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => (h, p.parse().ok()?),
        None => (host_port, 554),
    };
    (!host.is_empty()).then(|| (host.to_string(), port, path.to_string()))
}

pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.trim().bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[derive(Default, Debug, PartialEq)]
struct Sdp {
    control: Option<String>,
    h265: bool,
    vps: Option<Vec<u8>>,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
}

/// Lay control + sprop-parameter-sets cua muc `m=video`.
fn parse_sdp(sdp: &str) -> Sdp {
    let mut r = Sdp::default();
    let mut in_video = false;
    for line in sdp.lines().map(str::trim) {
        if let Some(m) = line.strip_prefix("m=") {
            in_video = m.starts_with("video");
        } else if in_video {
            if let Some(c) = line.strip_prefix("a=control:") {
                r.control = Some(c.trim().to_string());
            } else if let Some(m) = line.strip_prefix("a=rtpmap:") {
                r.h265 |= m.contains("H265/") || m.contains("HEVC/");
            } else if let Some(f) = line.strip_prefix("a=fmtp:") {
                for kv in f.split([';', ' ']) {
                    let kv = kv.trim();
                    if let Some(v) = kv.strip_prefix("sprop-vps=") {
                        r.vps = base64_decode(v);
                    } else if let Some(v) = kv.strip_prefix("sprop-sps=") {
                        r.sps = base64_decode(v);
                    } else if let Some(v) = kv.strip_prefix("sprop-pps=") {
                        r.pps = base64_decode(v);
                    } else if let Some(v) = kv.strip_prefix("sprop-parameter-sets=") {
                        let mut it = v.split(',');
                        r.sps = it.next().and_then(base64_decode);
                        r.pps = it.next().and_then(base64_decode);
                    }
                }
            }
        }
    }
    r
}

struct Resp {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Resp {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

enum Item {
    Rtp(u8, Vec<u8>),
    Resp(Resp),
}

struct Conn<'a> {
    s: TcpStream,
    buf: Vec<u8>,
    cseq: u32,
    chal: Option<Challenge>,
    user: &'a str,
    pass: &'a str,
    session: Option<String>,
    deadline: Instant,
    /// Goi RTP den truoc khi nhan duoc phan hoi (camera gui du lieu ngay sau PLAY).
    early: Vec<(u8, Vec<u8>)>,
}

impl<'a> Conn<'a> {
    fn fill(&mut self) -> Result<(), String> {
        if Instant::now() > self.deadline {
            return Err("het thoi gian cho camera".into());
        }
        let mut tmp = [0u8; 16 * 1024];
        match self.s.read(&mut tmp) {
            Ok(0) => Err("camera dong ket noi".into()),
            Ok(n) => {
                self.buf.extend_from_slice(&tmp[..n]);
                if self.buf.len() > MAX_BUF {
                    return Err("du lieu qua lon".into());
                }
                Ok(())
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                Ok(())
            }
            Err(e) => Err(format!("doc: {e}")),
        }
    }

    fn next_item(&mut self) -> Result<Item, String> {
        loop {
            if self.buf.is_empty() {
                self.fill()?;
                continue;
            }
            if self.buf[0] == b'$' {
                if self.buf.len() < 4 {
                    self.fill()?;
                    continue;
                }
                let len = u16::from_be_bytes([self.buf[2], self.buf[3]]) as usize;
                if self.buf.len() < 4 + len {
                    self.fill()?;
                    continue;
                }
                let ch = self.buf[1];
                let data = self.buf[4..4 + len].to_vec();
                self.buf.drain(..4 + len);
                return Ok(Item::Rtp(ch, data));
            }
            if !self.buf.starts_with(b"RTSP/") {
                if b"RTSP/".starts_with(&self.buf[..self.buf.len().min(5)]) {
                    self.fill()?;
                } else {
                    self.buf.remove(0); // lech dong bo: bo 1 byte
                }
                continue;
            }
            let Some(he) = self.buf.windows(4).position(|w| w == b"\r\n\r\n") else {
                self.fill()?;
                continue;
            };
            let head = String::from_utf8_lossy(&self.buf[..he]).to_string();
            let mut lines = head.split("\r\n");
            let status = lines
                .next()
                .and_then(|l| l.split(' ').nth(1))
                .and_then(|c| c.parse().ok())
                .ok_or("dong trang thai RTSP khong hop le")?;
            let headers: Vec<(String, String)> = lines
                .filter_map(|l| l.split_once(':'))
                .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
                .collect();
            let clen = headers
                .iter()
                .find(|(k, _)| k == "content-length")
                .and_then(|(_, v)| v.parse::<usize>().ok())
                .unwrap_or(0);
            if self.buf.len() < he + 4 + clen {
                self.fill()?;
                continue;
            }
            let body = self.buf[he + 4..he + 4 + clen].to_vec();
            self.buf.drain(..he + 4 + clen);
            return Ok(Item::Resp(Resp {
                status,
                headers,
                body,
            }));
        }
    }

    fn send(&mut self, method: &str, uri: &str, extra: &str) -> Result<(), String> {
        self.cseq += 1;
        let mut req = format!("{method} {uri} RTSP/1.0\r\nCSeq: {}\r\n", self.cseq);
        if let Some(c) = &mut self.chal {
            req += &format!(
                "Authorization: {}\r\n",
                c.authorize_for(method, self.user, self.pass, uri)
            );
        }
        if let Some(s) = &self.session {
            req += &format!("Session: {s}\r\n");
        }
        req += extra;
        req += "\r\n";
        self.s
            .write_all(req.as_bytes())
            .map_err(|e| format!("ghi: {e}"))
    }

    /// Gui yeu cau, doi phan hoi (RTP den som duoc giu lai). Tu thu lai 1 lan khi 401.
    fn request(&mut self, method: &str, uri: &str, extra: &str) -> Result<Resp, String> {
        for attempt in 0..2 {
            self.send(method, uri, extra)?;
            let r = loop {
                match self.next_item()? {
                    Item::Rtp(ch, d) => self.early.push((ch, d)),
                    Item::Resp(r) => break r,
                }
            };
            if r.status == 401 && attempt == 0 {
                let ch = r
                    .header("www-authenticate")
                    .and_then(digest::parse_challenge)
                    .ok_or("camera yeu cau xac thuc khong ho tro (chi Digest)")?;
                self.chal = Some(ch);
                continue;
            }
            return Ok(r);
        }
        Err("xac thuc that bai".into())
    }
}

/// Gom cac goi RTP H.264 (RFC 6184: NAL don, STAP-A, FU-A) hoac H.265 (RFC 7798: NAL don, AP, FU)
/// thanh khung truy cap.
#[derive(Default)]
struct Depack {
    codec: Codec,
    vps: Option<Vec<u8>>,
    fu: Vec<u8>,
    ts: Option<u32>,
    au: Vec<Vec<u8>>,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
}

impl Depack {
    /// Nhan 1 goi RTP; tra ve khung I hoan chinh khi gap.
    fn push(&mut self, pk: &[u8]) -> Option<KeyFrame> {
        if pk.len() < 12 || pk[0] >> 6 != 2 {
            return None;
        }
        let marker = pk[1] & 0x80 != 0;
        let ts = u32::from_be_bytes([pk[4], pk[5], pk[6], pk[7]]);
        let mut off = 12 + 4 * (pk[0] & 0x0f) as usize;
        if pk[0] & 0x10 != 0 {
            let w = pk.get(off + 2..off + 4)?;
            off += 4 + 4 * u16::from_be_bytes([w[0], w[1]]) as usize;
        }
        let mut end = pk.len();
        if pk[0] & 0x20 != 0 {
            end = end.checked_sub(*pk.last()? as usize)?;
        }
        let pl = pk.get(off..end)?;
        if pl.is_empty() {
            return None;
        }

        // Doi timestamp = khung moi: bo khung dang do (mat goi)
        let mut done = None;
        if self.ts.is_some_and(|t| t != ts) {
            done = self.finish();
        }
        self.ts = Some(ts);

        if self.codec == Codec::H265 {
            self.push_h265(pl);
            if done.is_some() {
                return done;
            }
            return if marker { self.finish() } else { None };
        }

        match pl[0] & 31 {
            1..=23 => self.nal(pl.to_vec()),
            24 => {
                let mut p = &pl[1..];
                while p.len() > 2 {
                    let n = u16::from_be_bytes([p[0], p[1]]) as usize;
                    let Some(nal) = p.get(2..2 + n) else { break };
                    self.nal(nal.to_vec());
                    p = &p[2 + n..];
                }
            }
            28 if pl.len() > 2 => {
                if pl[1] & 0x80 != 0 {
                    self.fu = vec![(pl[0] & 0xe0) | (pl[1] & 0x1f)];
                }
                if !self.fu.is_empty() {
                    self.fu.extend_from_slice(&pl[2..]);
                    if pl[1] & 0x40 != 0 {
                        let n = std::mem::take(&mut self.fu);
                        self.nal(n);
                    }
                }
            }
            _ => {}
        }
        if done.is_some() {
            return done;
        }
        if marker { self.finish() } else { None }
    }

    /// Payload RTP H.265: NAL don (0-47), AP (48), FU (49).
    fn push_h265(&mut self, pl: &[u8]) {
        if pl.len() < 3 {
            return;
        }
        match (pl[0] >> 1) & 0x3f {
            0..=47 => self.nal(pl.to_vec()),
            48 => {
                let mut p = &pl[2..];
                while p.len() > 2 {
                    let n = u16::from_be_bytes([p[0], p[1]]) as usize;
                    let Some(nal) = p.get(2..2 + n) else { break };
                    self.nal(nal.to_vec());
                    p = &p[2 + n..];
                }
            }
            49 if pl.len() > 3 => {
                if pl[2] & 0x80 != 0 {
                    self.fu = vec![(pl[0] & 0x81) | ((pl[2] & 0x3f) << 1), pl[1]];
                }
                if !self.fu.is_empty() {
                    self.fu.extend_from_slice(&pl[3..]);
                    if pl[2] & 0x40 != 0 {
                        let n = std::mem::take(&mut self.fu);
                        self.nal(n);
                    }
                }
            }
            _ => {}
        }
    }

    /// Loai NAL (H.264: 5 bit, H.265: 6 bit).
    fn nal_type(&self, n: &[u8]) -> usize {
        match self.codec {
            Codec::H264 => (n[0] & 31) as usize,
            Codec::H265 => ((n[0] >> 1) & 0x3f) as usize,
        }
    }

    /// Them 1 NAL. Firmware Yoosee nhet ca SPS+PPS+IDR vao mot goi FU-A voi cac start code
    /// nam ben trong, nen tach theo start code (emulation prevention bao dam khong trung).
    fn nal(&mut self, n: Vec<u8>) {
        let mut starts = Vec::new();
        let mut i = 0;
        while i + 3 <= n.len() {
            if n[i] == 0 && n[i + 1] == 0 && n[i + 2] == 1 {
                starts.push(i);
                i += 3;
            } else {
                i += 1;
            }
        }
        if starts.is_empty() {
            return self.add_nal(&n);
        }
        self.add_nal(&n[..starts[0]]);
        for (k, &s) in starts.iter().enumerate() {
            let e = starts.get(k + 1).copied().unwrap_or(n.len());
            self.add_nal(&n[s + 3..e]);
        }
    }

    fn add_nal(&mut self, n: &[u8]) {
        let mut n = n;
        while let [rest @ .., 0] = n {
            n = rest; // 00 thua truoc start code 4 byte
        }
        if n.is_empty() {
            return;
        }
        if self.codec == Codec::H265 && n.len() < 2 {
            return;
        }
        let t = self.nal_type(n);
        match (self.codec, t) {
            (Codec::H265, 32) => self.vps = Some(n.to_vec()),
            (Codec::H264, 7) | (Codec::H265, 33) => self.sps = Some(n.to_vec()),
            (Codec::H264, 8) | (Codec::H265, 34) => self.pps = Some(n.to_vec()),
            _ => self.au.push(n.to_vec()),
        }
    }

    fn finish(&mut self) -> Option<KeyFrame> {
        let au = std::mem::take(&mut self.au);
        self.fu.clear();
        let idr = match self.codec {
            Codec::H264 => |t| t == 5,
            Codec::H265 => |t| (19..=21).contains(&t),
        };
        if !au.iter().any(|n| idr(self.nal_type(n))) {
            return None;
        }
        if self.codec == Codec::H265 && self.vps.is_none() {
            return None;
        }
        Some(KeyFrame {
            codec: self.codec,
            vps: self.vps.clone().unwrap_or_default(),
            sps: self.sps.clone()?,
            pps: self.pps.clone()?,
            slices: au,
        })
    }
}

/// Lay 1 khung I tu `url`. Gioi han tong thoi gian `timeout`.
pub fn stream_keyframes(
    url: &str,
    user: &str,
    pass: &str,
    timeout: Duration,
    on_key: &mut dyn FnMut(KeyFrame) -> bool,
) -> Result<(), String> {
    let (host, port, path) = parse_url(url).ok_or("URL RTSP khong hop le")?;
    let addr = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|e| format!("phan giai {host}: {e}"))?
        .next()
        .ok_or("khong phan giai duoc host")?;
    let s = TcpStream::connect_timeout(&addr, IO_TIMEOUT).map_err(|e| format!("ket noi: {e}"))?;
    s.set_read_timeout(Some(Duration::from_millis(500))).ok();
    s.set_write_timeout(Some(IO_TIMEOUT)).ok();
    let mut c = Conn {
        s,
        buf: Vec::new(),
        cseq: 0,
        chal: None,
        user,
        pass,
        session: None,
        deadline: Instant::now() + timeout,
        early: Vec::new(),
    };
    let base = format!("rtsp://{host}:{port}{path}");

    // Camera hay im lang neu moi mo lai qua som sau phien truoc: bao loi som o buoc ket noi
    let full_deadline = c.deadline;
    c.deadline = Instant::now() + timeout.min(CONNECT_TIMEOUT);
    let r = c.request("DESCRIBE", &base, "Accept: application/sdp\r\n")?;
    if r.status != 200 {
        return Err(format!("DESCRIBE: {}", r.status));
    }
    c.deadline = full_deadline;
    let sdp = parse_sdp(&String::from_utf8_lossy(&r.body));
    let content_base = r.header("content-base").map(str::to_string);
    let setup_uri = match sdp.control.as_deref() {
        Some(c) if c.starts_with("rtsp://") => c.to_string(),
        Some(c) if c != "*" => {
            let b = content_base.unwrap_or_else(|| base.clone());
            format!("{}/{c}", b.trim_end_matches('/'))
        }
        _ => base.clone(),
    };

    let r = c.request(
        "SETUP",
        &setup_uri,
        "Transport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n",
    )?;
    if r.status != 200 {
        return Err(format!("SETUP: {}", r.status));
    }
    let ch = r
        .header("transport")
        .and_then(|t| t.split("interleaved=").nth(1))
        .and_then(|v| v.split(['-', ';']).next())
        .and_then(|v| v.parse::<u8>().ok())
        .unwrap_or(0);
    c.session = r
        .header("session")
        .map(|v| v.split(';').next().unwrap_or(v).trim().to_string());

    let r = c.request("PLAY", &base, "Range: npt=0.000-\r\n")?;
    if r.status != 200 {
        return Err(format!("PLAY: {}", r.status));
    }

    let mut dp = Depack {
        codec: if sdp.h265 { Codec::H265 } else { Codec::H264 },
        vps: sdp.vps,
        sps: sdp.sps,
        pps: sdp.pps,
        ..Default::default()
    };
    let early = std::mem::take(&mut c.early);
    let mut result: Result<(), String> = Ok(());
    let mut go = true;
    for (rch, d) in early {
        if go
            && rch == ch
            && let Some(k) = dp.push(&d)
        {
            go = on_key(k);
        }
    }
    let mut ka = Instant::now();
    while go {
        // Im lang qua `timeout` (khong co goi nao) thi coi nhu mat ket noi
        c.deadline = Instant::now() + timeout;
        if ka.elapsed() >= KEEPALIVE && c.send("OPTIONS", &base, "").is_err() {
            result = Err("khong gui duoc keepalive".into());
            break;
        }
        if ka.elapsed() >= KEEPALIVE {
            ka = Instant::now();
        }
        match c.next_item() {
            Ok(Item::Rtp(rch, d)) if rch == ch => {
                if let Some(k) = dp.push(&d) {
                    go = on_key(k);
                }
            }
            Ok(_) => {}
            Err(e) => {
                result = Err(e);
                break;
            }
        }
    }
    // Dong phien that nhanh de nha cho cho camera; loi o day khong quan trong.
    c.deadline = Instant::now() + Duration::from_millis(800);
    let _ = c.request("TEARDOWN", &base, "");
    result
}

/// Lay 1 khung I roi dong phien (dung cho thu nghiem / CLI).
pub fn grab_keyframe(
    url: &str,
    user: &str,
    pass: &str,
    timeout: Duration,
) -> Result<KeyFrame, String> {
    let mut out = None;
    stream_keyframes(url, user, pass, timeout, &mut |k| {
        out = Some(k);
        false
    })?;
    out.ok_or_else(|| "khong thay khung IDR".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rtp(seq: u16, ts: u32, marker: bool, payload: &[u8]) -> Vec<u8> {
        let mut p = vec![0x80, if marker { 0xe0 } else { 0x60 }];
        p.extend_from_slice(&seq.to_be_bytes());
        p.extend_from_slice(&ts.to_be_bytes());
        p.extend_from_slice(&[0, 0, 0, 1]);
        p.extend_from_slice(payload);
        p
    }

    #[test]
    fn url() {
        assert_eq!(
            parse_url("rtsp://admin:pw@192.168.1.197:554/onvif2"),
            Some(("192.168.1.197".into(), 554, "/onvif2".into()))
        );
        assert_eq!(
            parse_url("rtsp://cam/x?a=1"),
            Some(("cam".into(), 554, "/x?a=1".into()))
        );
        assert_eq!(parse_url("http://x/"), None);
    }

    #[test]
    fn b64() {
        assert_eq!(
            base64_decode("Z0IAH5WoFAFuQA==").unwrap(),
            [0x67, 0x42, 0x00, 0x1f, 0x95, 0xa8, 0x14, 0x01, 0x6e, 0x40]
        );
        assert_eq!(base64_decode("aM48gA==").unwrap(), [0x68, 0xce, 0x3c, 0x80]);
    }

    #[test]
    fn sdp() {
        let s = parse_sdp(
            "v=0\r\na=control:*\r\nm=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\n\
             a=fmtp:96 packetization-mode=1;profile-level-id=42001F;sprop-parameter-sets=Z0IAH5WoFAFuQA==,aM48gA==\r\n\
             a=control:track1\r\nm=audio 0 RTP/AVP 8\r\na=control:track2\r\n",
        );
        assert_eq!(s.control.as_deref(), Some("track1"));
        assert_eq!(s.sps.unwrap()[0], 0x67);
        assert_eq!(s.pps.unwrap(), [0x68, 0xce, 0x3c, 0x80]);
    }

    #[test]
    fn fu_a_idr() {
        let mut d = Depack {
            sps: Some(vec![0x67, 1]),
            pps: Some(vec![0x68, 2]),
            ..Default::default()
        };
        // IDR chia 3 manh FU-A (indicator 0x7c = nri 3, type 28; header S/E + type 5)
        assert!(d.push(&rtp(1, 100, false, &[0x7c, 0x85, 0xaa])).is_none());
        assert!(d.push(&rtp(2, 100, false, &[0x7c, 0x05, 0xbb])).is_none());
        let k = d.push(&rtp(3, 100, true, &[0x7c, 0x45, 0xcc])).unwrap();
        assert_eq!(k.slices, vec![vec![0x65, 0xaa, 0xbb, 0xcc]]);
        assert_eq!(
            k.to_annexb(),
            [
                0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2, 0, 0, 0, 1, 0x65, 0xaa, 0xbb, 0xcc
            ]
        );
    }

    #[test]
    fn aggregate_with_start_codes() {
        // Yoosee: FU-A type 7 chua SPS + PPS + IDR noi nhau bang start code
        let mut d = Depack::default();
        let mut pl = vec![0x3c, 0x87, 0x4d];
        pl.extend_from_slice(&[0, 0, 0, 1, 0x28, 0xee, 0, 0, 0, 1, 0x25, 0xb8, 0x00]);
        // 0x87 = S + type 7 -> chi la khoi dau; E o goi cuoi cung
        let k = {
            let mut p1 = pl.clone();
            p1[1] = 0x87;
            assert!(d.push(&rtp(1, 5, false, &p1)).is_none());
            d.push(&rtp(2, 5, true, &[0x3c, 0x47, 0x11, 0x22])).unwrap()
        };
        assert_eq!(k.sps, vec![0x27, 0x4d]);
        assert_eq!(k.pps, vec![0x28, 0xee]);
        assert_eq!(k.slices, vec![vec![0x25, 0xb8, 0x00, 0x11, 0x22]]);
    }

    #[test]
    fn p_frame_ignored_and_ts_change_flushes() {
        let mut d = Depack {
            sps: Some(vec![0x67]),
            pps: Some(vec![0x68]),
            ..Default::default()
        };
        assert!(d.push(&rtp(1, 100, true, &[0x41, 0x01])).is_none());
        // IDR khong co marker, khung ke tiep (ts khac) day no ra
        assert!(d.push(&rtp(2, 200, false, &[0x65, 0x09])).is_none());
        let k = d.push(&rtp(3, 300, false, &[0x41, 0x02])).unwrap();
        assert_eq!(k.slices, vec![vec![0x65, 0x09]]);
    }
}
