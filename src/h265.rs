//! Giai ma khung I H.265 (HEVC) bang crate `rusty_h265` (ban sao trong `vendor/`, pure Rust).
//! Chi nhan Main / Main 10 / Main Still Picture, 4:2:0. Ket qua doi ve YUV 8 bit da cat vien.

use crate::h264::Yuv;
use crate::rtsp::KeyFrame;
use rusty_h265::Decoder;

pub fn decode(k: &KeyFrame) -> Result<Yuv, String> {
    let mut d = Decoder::new();
    for n in [&k.vps, &k.sps, &k.pps].into_iter().chain(k.slices.iter()) {
        if !n.is_empty() {
            d.push_nal(n, None).map_err(|e| format!("h265: {e}"))?;
        }
    }
    d.flush();
    let f = d.next_frame().map_err(|e| format!("h265: {e}"))?;
    let p = &f.picture;
    if p.chroma_format_idc != 1 {
        return Err("h265: chi ho tro 4:2:0".into());
    }
    let (cx, cy, cw, ch) = p.crop;
    let shift = p.bit_depth_luma.saturating_sub(8) as u32;
    let cshift = p.bit_depth_chroma.saturating_sub(8) as u32;
    let plane = |i: usize, x0: usize, y0: usize, w: usize, h: usize, sh: u32| {
        let pl = &p.planes[i];
        let mut o = Vec::with_capacity(w * h);
        for y in y0..y0 + h {
            let row = &pl.row(y)[x0..x0 + w];
            o.extend(row.iter().map(|&v| (v >> sh).min(255) as u8));
        }
        o
    };
    let (w, h) = (cw & !1, ch & !1);
    Ok(Yuv {
        w,
        h,
        stride_y: w,
        stride_c: w / 2,
        y: plane(0, cx, cy, w, h, shift),
        u: plane(1, cx / 2, cy / 2, w / 2, h / 2, cshift),
        v: plane(2, cx / 2, cy / 2, w / 2, h / 2, cshift),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Luong x265 Main 96x80 (khung I + 1 khung P); `MD5` la YUV 4:2:0 cua ffmpeg cho khung dau.
    const STREAM: &[u8] = include_bytes!("../tests/data/main_96x80.h265");
    const MD5: &str = "b4a0dedaa376e366844ea12b0658b2cd";

    fn nals(d: &[u8]) -> Vec<&[u8]> {
        let mut st = Vec::new();
        let mut i = 0;
        while i + 3 <= d.len() {
            if d[i..i + 3] == [0, 0, 1] {
                st.push(i + 3);
                i += 3;
            } else {
                i += 1;
            }
        }
        (0..st.len())
            .map(|k| {
                let e = st.get(k + 1).map_or(d.len(), |&n| n - 3);
                let mut n = &d[st[k]..e];
                while let [r @ .., 0] = n {
                    n = r;
                }
                n
            })
            .collect()
    }

    fn keyframe() -> KeyFrame {
        let mut k = KeyFrame {
            codec: crate::rtsp::Codec::H265,
            ..Default::default()
        };
        for n in nals(STREAM) {
            match (n[0] >> 1) & 0x3f {
                32 => k.vps = n.to_vec(),
                33 => k.sps = n.to_vec(),
                34 => k.pps = n.to_vec(),
                19 | 20 => k.slices.push(n.to_vec()),
                _ => {}
            }
        }
        k
    }

    #[test]
    fn matches_ffmpeg() {
        let y = decode(&keyframe()).unwrap();
        assert_eq!((y.w, y.h), (96, 80));
        let mut all = y.y.clone();
        all.extend_from_slice(&y.u);
        all.extend_from_slice(&y.v);
        assert_eq!(format!("{:x}", md5::compute(&all)), MD5);
    }

    #[test]
    fn split_halves() {
        let y = decode(&keyframe()).unwrap();
        let (a, b) = (y.rows(0, 40), y.rows(40, 80));
        assert_eq!((a.w, a.h, b.h), (96, 40, 40));
        assert_eq!(a.y, y.y[..96 * 40]);
        assert_eq!(b.y, y.y[96 * 40..]);
        assert_eq!(a.u.len(), 48 * 20);
        assert_eq!(b.v, y.v[48 * 20..]);
    }
}
