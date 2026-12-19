//! Camera IP qua RTSP (Yoosee...): giu 1 phien RTSP lien tuc moi camera khi co nguoi xem,
//! moi khung I -> giai ma Rust -> JPEG trong RAM. Khong co nguoi xem thi ngat phien.

use crate::{Frame, RTSP_BASE, RTSP_SPLIT_BASE, State, h264, h265, jpeg, now_ms, rtsp};
use std::sync::Arc;
use std::time::Duration;

const JPEG_QUALITY: u32 = 80;
/// Khong nhan duoc goi nao trong ngan nay thi bo phien va noi lai.
const STALL: Duration = Duration::from_secs(8);
/// Camera Yoosee khong tra loi neu mo lai qua som sau phien truoc (3-4s thi on).
const RETRY_MS: u64 = 4000;

/// 1 luong / camera. Khong co nguoi xem thi ngat phien (tiet kiem dien).
pub fn worker(st: Arc<State>, i: usize, offset: Duration) {
    std::thread::sleep(offset);
    let c = &st.cfg;
    let id = RTSP_BASE + i as u32;
    let url = &c.rtsp_cams[i];
    let split = c.rtsp_split[i];
    let mut last_err = String::new();
    loop {
        if !crate::dvr::watched(&st) {
            std::thread::sleep(Duration::from_millis(300));
            continue;
        }
        let st2 = st.clone();
        let r = rtsp::stream_keyframes(url, &c.rtsp_user, &c.rtsp_pass, STALL, &mut |k| {
            let img = match k.codec {
                rtsp::Codec::H264 => h264::decode(&k, true),
                rtsp::Codec::H265 => h265::decode(&k),
            };
            match img {
                Ok(img) => {
                    let at = now_ms();
                    let mut out = Vec::new();
                    if split {
                        // Camera 2 mat: nua tren / nua duoi la 2 anh doc lap
                        let mid = (img.h / 2) & !1;
                        out.push((id, img.rows(0, mid)));
                        out.push((RTSP_SPLIT_BASE + i as u32, img.rows(mid, mid * 2)));
                    } else {
                        out.push((id, img));
                    }
                    let enc: Vec<_> = out
                        .iter()
                        .map(|(c, y)| (*c, jpeg::encode(y, JPEG_QUALITY)))
                        .collect();
                    let mut w = st2.frames.write().unwrap();
                    for (c, jpeg) in enc {
                        w.insert(c, Arc::new(Frame { jpeg, at }));
                    }
                    last_err.clear();
                }
                Err(e) => {
                    if e != last_err {
                        eprintln!("camera {id}: {e}");
                        last_err = e;
                    }
                }
            }
            crate::dvr::watched(&st2)
        });
        if let Err(e) = r
            && e != last_err
        {
            eprintln!("camera {id}: {e}");
            last_err = e;
        }
        std::thread::sleep(Duration::from_millis(RETRY_MS));
    }
}
