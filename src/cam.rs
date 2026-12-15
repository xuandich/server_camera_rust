//! Camera IP qua RTSP (Yoosee...): giu 1 phien RTSP lien tuc moi camera khi co nguoi xem,
//! moi khung I -> giai ma Rust -> JPEG trong RAM. Khong co nguoi xem thi ngat phien.

use crate::{Frame, RTSP_BASE, State, h264, jpeg, now_ms, rtsp};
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
    let mut last_err = String::new();
    loop {
        if !crate::dvr::watched(&st) {
            std::thread::sleep(Duration::from_millis(300));
            continue;
        }
        let st2 = st.clone();
        let r = rtsp::stream_keyframes(url, &c.rtsp_user, &c.rtsp_pass, STALL, &mut |k| {
            match h264::decode(&k, true) {
                Ok(img) => {
                    let jpeg = jpeg::encode(&img, JPEG_QUALITY);
                    st2.frames
                        .write()
                        .unwrap()
                        .insert(id, Arc::new(Frame { jpeg, at: now_ms() }));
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
