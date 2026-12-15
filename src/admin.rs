//! Trang quan ly: sua camsnap.conf, sao luu, restart service. Luon yeu cau ADMIN_USER/ADMIN_PASS.

use crate::web::{Req, b64, respond};
use crate::{State, now_ms, parse_config};
use std::fs;
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const PAGE: &str = include_str!("../web/admin.html");
const KEEP_BACKUPS: usize = 20;
const INIT_SCRIPT: &str = "/etc/init.d/camsnap";

const TEXT: &str = "text/plain; charset=utf-8";

/// Cac khoa chua mat khau: khong bao gio gui gia tri that ra trinh duyet.
const PASS_KEYS: [&str; 4] = ["DVR_PASS", "RTSP_PASS", "WEB_PASS", "ADMIN_PASS"];
const MASK: &str = "********";

/// (khoa, gia tri) cua 1 dong `KEY="value"  # ghi chu`, cung quy tac voi `parse_config`.
fn split_kv(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let (k, v) = line.split_once('=')?;
    Some((
        k.trim(),
        v.split(" #").next().unwrap_or("").trim().trim_matches('"'),
    ))
}

/// Phan ghi chu cuoi dong (" # ...") neu co.
fn comment_of(line: &str) -> &str {
    let rest = line.split_once('=').map_or("", |(_, r)| r);
    rest.find(" #")
        .map_or("", |i| &rest[rest[..i].trim_end().len()..])
}

/// Thay gia tri mat khau bang `********`.
fn mask_text(text: &str) -> String {
    let mut out: Vec<String> = text
        .lines()
        .map(|l| match split_kv(l) {
            Some((k, _)) if PASS_KEYS.contains(&k) => {
                format!("{k}=\"{MASK}\"{}", comment_of(l))
            }
            _ => l.to_string(),
        })
        .collect();
    out.push(String::new());
    out.join("\n")
}

/// Dong nao con `********` thi lay lai mat khau that tu file cau hinh hien tai.
fn unmask(posted: &str, current: &str) -> Result<String, String> {
    let mut out: Vec<String> = Vec::new();
    for l in posted.lines() {
        match split_kv(l) {
            Some((k, v)) if PASS_KEYS.contains(&k) && v == MASK => {
                let real = current
                    .lines()
                    .filter_map(split_kv)
                    .find(|(ck, cv)| *ck == k && *cv != MASK && !cv.is_empty())
                    .map(|(_, cv)| cv)
                    .ok_or(format!("{k}: chua co mat khau cu, hay nhap mat khau moi"))?;
                out.push(format!("{k}=\"{real}\"{}", comment_of(l)));
            }
            _ => out.push(l.to_string()),
        }
    }
    out.push(String::new());
    Ok(out.join("\n"))
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

fn backup_dir(st: &State) -> PathBuf {
    PathBuf::from(format!("{}.bak", st.cfg_path))
}

/// Ten backup hop le: chi so + ".conf" (chan path traversal).
fn valid_backup_name(n: &str) -> bool {
    n.strip_suffix(".conf")
        .is_some_and(|d| !d.is_empty() && d.bytes().all(|c| c.is_ascii_digit()))
}

fn set_private(p: &Path) {
    let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o600));
}

/// Moi nhat truoc.
fn list_backups(st: &State) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(backup_dir(st))
        .map(|d| {
            d.flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|n| valid_backup_name(n))
                .collect()
        })
        .unwrap_or_default();
    v.sort_by_key(|n| std::cmp::Reverse(n.trim_end_matches(".conf").parse::<u64>().unwrap_or(0)));
    v
}

fn make_backup(st: &State) -> Result<String, String> {
    let data = fs::read(&st.cfg_path).map_err(|e| format!("khong doc duoc cau hinh: {e}"))?;
    let dir = backup_dir(st);
    fs::create_dir_all(&dir).map_err(|e| format!("khong tao duoc thu muc backup: {e}"))?;
    let name = format!("{}.conf", now_ms());
    let path = dir.join(&name);
    fs::write(&path, data).map_err(|e| format!("khong ghi duoc backup: {e}"))?;
    set_private(&path);
    for old in list_backups(st).into_iter().skip(KEEP_BACKUPS) {
        let _ = fs::remove_file(dir.join(old));
    }
    Ok(name)
}

/// Kiem tra, backup ban cu, ghi nguyen tu (tmp + rename). Tra ve ten backup.
fn write_config(st: &State, text: &str) -> Result<String, String> {
    parse_config(text)?; // sai thi khong ghi gi ca
    let backup = make_backup(st)?;
    let tmp = format!("{}.tmp", st.cfg_path);
    fs::write(&tmp, text).map_err(|e| format!("khong ghi duoc: {e}"))?;
    set_private(Path::new(&tmp));
    fs::rename(&tmp, &st.cfg_path).map_err(|e| format!("khong thay duoc file cau hinh: {e}"))?;
    Ok(backup)
}

fn save_config(st: &State, body: &[u8]) -> Result<String, String> {
    let text = std::str::from_utf8(body).map_err(|_| "noi dung khong phai UTF-8".to_string())?;
    let current = fs::read_to_string(&st.cfg_path).unwrap_or_default();
    write_config(st, &unmask(&text.replace("\r\n", "\n"), &current)?)
}

/// Khoi phuc nguyen ban backup (ke ca mat khau cu); ban hien tai duoc backup truoc.
fn restore_backup(st: &State, name: &str) -> Result<String, String> {
    if !valid_backup_name(name) {
        return Err("ten backup khong hop le".into());
    }
    let text = fs::read_to_string(backup_dir(st).join(name))
        .map_err(|e| format!("khong doc duoc backup: {e}"))?;
    write_config(st, &text)
}

fn restart_service() -> Result<(), String> {
    if !Path::new(INIT_SCRIPT).exists() {
        return Err(format!("khong tim thay {INIT_SCRIPT}"));
    }
    // setsid de lenh restart song sot khi procd dung tien trinh nay
    Command::new("setsid")
        .args(["sh", "-c", &format!("sleep 1; {INIT_SCRIPT} restart")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("khong chay duoc restart: {e}"))
}

pub fn handle(s: &mut TcpStream, st: &State, req: &Req) {
    let (Some(u), Some(p)) = (&st.cfg.admin_user, &st.cfg.admin_pass) else {
        return respond(
            s,
            "403 Forbidden",
            TEXT,
            "",
            "Trang quan ly chua bat: dat ADMIN_USER va ADMIN_PASS trong camsnap.conf".as_bytes(),
        );
    };
    let want = format!("Basic {}", b64(format!("{u}:{p}").as_bytes()));
    let got = req.header("authorization").unwrap_or("");
    if !ct_eq(got.as_bytes(), want.as_bytes()) {
        std::thread::sleep(Duration::from_secs(1)); // lam cham do mat khau
        return respond(
            s,
            "401 Unauthorized",
            TEXT,
            "WWW-Authenticate: Basic realm=\"camsnap admin\"\r\n",
            b"401",
        );
    }
    // Chong CSRF: form/anh cua trang khac khong the dat header tuy y.
    if req.method == "POST" && req.header("x-camsnap") != Some("1") {
        return respond(s, "403 Forbidden", TEXT, "", b"thieu header X-Camsnap");
    }

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/admin") => respond(s, "200 OK", "text/html; charset=utf-8", "", PAGE.as_bytes()),
        ("GET", "/api/admin/config") => match fs::read_to_string(&st.cfg_path) {
            Ok(d) => respond(s, "200 OK", TEXT, "", mask_text(&d).as_bytes()),
            Err(e) => respond(
                s,
                "500 Internal Server Error",
                TEXT,
                "",
                e.to_string().as_bytes(),
            ),
        },
        ("POST", "/api/admin/config") => match save_config(st, &req.body) {
            Ok(b) => respond(
                s,
                "200 OK",
                TEXT,
                "",
                format!("Da luu (backup truoc do: {b}). Restart de ap dung.").as_bytes(),
            ),
            Err(e) => respond(s, "400 Bad Request", TEXT, "", e.as_bytes()),
        },
        ("GET", "/api/admin/backups") => respond(
            s,
            "200 OK",
            TEXT,
            "",
            list_backups(st).join("\n").as_bytes(),
        ),
        ("POST", "/api/admin/backup") => match make_backup(st) {
            Ok(n) => respond(s, "200 OK", TEXT, "", format!("Da backup: {n}").as_bytes()),
            Err(e) => respond(s, "500 Internal Server Error", TEXT, "", e.as_bytes()),
        },
        ("GET", "/api/admin/backup") => {
            let name = req
                .query
                .strip_prefix("name=")
                .filter(|n| valid_backup_name(n));
            match name.map(|n| fs::read_to_string(backup_dir(st).join(n))) {
                Some(Ok(d)) => respond(s, "200 OK", TEXT, "", mask_text(&d).as_bytes()),
                _ => respond(s, "404 Not Found", TEXT, "", b"khong co backup nay"),
            }
        }
        ("POST", "/api/admin/restore") => {
            match restore_backup(st, req.query.strip_prefix("name=").unwrap_or("")) {
                Ok(b) => respond(
                    s,
                    "200 OK",
                    TEXT,
                    "",
                    format!("Da khoi phuc (ban hien tai da backup: {b}). Restart de ap dung.")
                        .as_bytes(),
                ),
                Err(e) => respond(s, "400 Bad Request", TEXT, "", e.as_bytes()),
            }
        }
        ("POST", "/api/admin/restart") => match restart_service() {
            Ok(()) => respond(s, "200 OK", TEXT, "", b"Dang restart..."),
            Err(e) => respond(s, "500 Internal Server Error", TEXT, "", e.as_bytes()),
        },
        _ => respond(s, "404 Not Found", TEXT, "", b"404"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_names() {
        assert!(valid_backup_name("1733300000123.conf"));
        assert!(!valid_backup_name("../etc/passwd"));
        assert!(!valid_backup_name("12.conf/../x"));
        assert!(!valid_backup_name(".conf"));
    }

    const CUR: &str = "DVR_PASS=\"that1\"  # ghi chu\nCHANNELS=\"1 2\"\nADMIN_PASS=\"that2\"\n";

    #[test]
    fn mask_hides_passwords() {
        let m = mask_text(CUR);
        assert!(!m.contains("that1") && !m.contains("that2"));
        assert!(m.contains("DVR_PASS=\"********\"  # ghi chu"));
        assert!(m.contains("CHANNELS=\"1 2\""));
    }

    #[test]
    fn unmask_roundtrip_and_new_password() {
        assert_eq!(unmask(&mask_text(CUR), CUR).unwrap(), CUR);
        let posted = mask_text(CUR).replace("ADMIN_PASS=\"********\"", "ADMIN_PASS=\"moi\"");
        let out = unmask(&posted, CUR).unwrap();
        assert!(out.contains("ADMIN_PASS=\"moi\"") && out.contains("DVR_PASS=\"that1\""));
        // khong co mat khau cu de giu lai -> loi, khong luu "********" lam mat khau
        assert!(unmask("WEB_PASS=\"********\"\n", CUR).is_err());
    }

    #[test]
    fn const_time_eq() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"ab"));
    }
}
