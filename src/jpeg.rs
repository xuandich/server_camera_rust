//! Bo ma hoa JPEG baseline toi thieu (4:2:0, Huffman chuan) tu anh YUV 4:2:0 cua `h264`.
//! Chi dung `std`. Dau vao la YCbCr gioi han (16-235) cua H.264, duoc gian ra toan thang cho JFIF.

use crate::h264::Yuv;
use crate::jpeg_tables::*;

const ZZ: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

fn scaled(base: &[u8; 64], q: u32) -> [u8; 64] {
    let q = q.clamp(1, 100);
    let s = if q < 50 { 5000 / q } else { 200 - 2 * q };
    let mut o = [0u8; 64];
    for i in 0..64 {
        o[i] = ((base[i] as u32 * s + 50) / 100).clamp(1, 255) as u8;
    }
    o
}

struct Huff {
    code: [u16; 256],
    len: [u8; 256],
}

fn huff(bits: &[u8; 16], vals: &[u8]) -> Huff {
    let mut h = Huff {
        code: [0; 256],
        len: [0; 256],
    };
    let (mut code, mut k) = (0u16, 0);
    for (l, &n) in bits.iter().enumerate() {
        for _ in 0..n {
            h.code[vals[k] as usize] = code;
            h.len[vals[k] as usize] = l as u8 + 1;
            code += 1;
            k += 1;
        }
        code <<= 1;
    }
    h
}

struct BitW {
    out: Vec<u8>,
    acc: u32,
    n: u32,
}

impl BitW {
    fn put(&mut self, v: u32, len: u32) {
        self.acc = (self.acc << len) | (v & ((1 << len) - 1));
        self.n += len;
        while self.n >= 8 {
            let b = (self.acc >> (self.n - 8)) as u8;
            self.out.push(b);
            if b == 0xff {
                self.out.push(0);
            }
            self.n -= 8;
        }
        self.acc &= (1 << self.n) - 1;
    }
    fn flush(&mut self) {
        if self.n > 0 {
            self.put(0x7f, 8 - self.n);
        }
    }
}

/// Bang co so DCT 8x8: B[u][x] = c(u)/2 * cos((2x+1)u pi/16).
fn basis() -> [[f32; 8]; 8] {
    let mut b = [[0f32; 8]; 8];
    for (u, row) in b.iter_mut().enumerate() {
        let c = if u == 0 { 0.5 / 2f32.sqrt() } else { 0.5 };
        for (x, v) in row.iter_mut().enumerate() {
            *v = c * ((2 * x + 1) as f32 * u as f32 * std::f32::consts::PI / 16.0).cos();
        }
    }
    b
}

fn fdct(b: &[[f32; 8]; 8], px: &[f32; 64]) -> [f32; 64] {
    let mut t = [0f32; 64];
    for y in 0..8 {
        for u in 0..8 {
            t[y * 8 + u] = (0..8).map(|x| b[u][x] * px[y * 8 + x]).sum();
        }
    }
    let mut o = [0f32; 64];
    for u in 0..8 {
        for v in 0..8 {
            o[v * 8 + u] = (0..8).map(|y| b[v][y] * t[y * 8 + u]).sum();
        }
    }
    o
}

fn cat(v: i32) -> u32 {
    32 - v.unsigned_abs().leading_zeros()
}

#[allow(clippy::too_many_arguments)]
fn block(
    w: &mut BitW,
    dct: &[[f32; 8]; 8],
    px: &[f32; 64],
    q: &[u8; 64],
    pred: &mut i32,
    dc: &Huff,
    ac: &Huff,
) {
    let f = fdct(dct, px);
    let mut c = [0i32; 64];
    for i in 0..64 {
        c[i] = (f[ZZ[i]] / q[ZZ[i]] as f32).round() as i32;
    }
    let d = c[0] - *pred;
    *pred = c[0];
    let s = cat(d);
    w.put(dc.code[s as usize] as u32, dc.len[s as usize] as u32);
    if s > 0 {
        w.put((if d < 0 { d - 1 } else { d }) as u32, s);
    }
    let mut run = 0;
    for &v in &c[1..] {
        if v == 0 {
            run += 1;
            continue;
        }
        while run > 15 {
            w.put(ac.code[0xf0] as u32, ac.len[0xf0] as u32);
            run -= 16;
        }
        let s = cat(v);
        let sym = (run << 4 | s) as usize;
        w.put(ac.code[sym] as u32, ac.len[sym] as u32);
        w.put((if v < 0 { v - 1 } else { v }) as u32, s);
        run = 0;
    }
    if run > 0 {
        w.put(ac.code[0] as u32, ac.len[0] as u32);
    }
}

fn seg(o: &mut Vec<u8>, marker: u8, body: &[u8]) {
    o.extend_from_slice(&[0xff, marker]);
    o.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
    o.extend_from_slice(body);
}

/// Ma hoa `img` thanh JPEG baseline 4:2:0, chat luong 1-100.
pub fn encode(img: &Yuv, quality: u32) -> Vec<u8> {
    let (w, h) = (img.w, img.h);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let (ql, qc) = (scaled(&QUANT_L, quality), scaled(&QUANT_C, quality));
    let mut o = vec![0xff, 0xd8];
    seg(&mut o, 0xe0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
    for (id, q) in [(0u8, &ql), (1, &qc)] {
        let mut b = vec![id];
        b.extend(ZZ.iter().map(|&z| q[z]));
        seg(&mut o, 0xdb, &b);
    }
    let mut sof = vec![8];
    sof.extend_from_slice(&(h as u16).to_be_bytes());
    sof.extend_from_slice(&(w as u16).to_be_bytes());
    sof.extend_from_slice(&[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
    seg(&mut o, 0xc0, &sof);
    for (class_id, bits, vals) in [
        (0x00u8, &DC_BITS_L, &DC_VALS[..]),
        (0x10, &AC_BITS_L, &AC_VALS_L[..]),
        (0x01, &DC_BITS_C, &DC_VALS[..]),
        (0x11, &AC_BITS_C, &AC_VALS_C[..]),
    ] {
        let mut b = vec![class_id];
        b.extend_from_slice(bits);
        b.extend_from_slice(vals);
        seg(&mut o, 0xc4, &b);
    }
    seg(&mut o, 0xda, &[3, 1, 0x00, 2, 0x11, 3, 0x11, 0, 63, 0]);

    let (dcl, acl) = (huff(&DC_BITS_L, &DC_VALS), huff(&AC_BITS_L, &AC_VALS_L));
    let (dcc, acc) = (huff(&DC_BITS_C, &DC_VALS), huff(&AC_BITS_C, &AC_VALS_C));
    let dct = basis();
    // gian H.264 gioi han (Y 16-235, C 16-240) ra toan thang
    let ly: Vec<f32> = (0..256)
        .map(|v| ((v as f32 - 16.0) * 255.0 / 219.0).clamp(0.0, 255.0) - 128.0)
        .collect();
    let lc: Vec<f32> = (0..256)
        .map(|v| ((v as f32 - 128.0) * 255.0 / 224.0).clamp(-128.0, 127.0))
        .collect();
    let py = |x: usize, y: usize| ly[img.y[y.min(h - 1) * img.stride_y + x.min(w - 1)] as usize];
    let pc =
        |p: &[u8], x: usize, y: usize| lc[p[y.min(ch - 1) * img.stride_c + x.min(cw - 1)] as usize];

    let mut bw = BitW {
        out: Vec::new(),
        acc: 0,
        n: 0,
    };
    let (mut pyd, mut pcb, mut pcr) = (0, 0, 0);
    for my in 0..h.div_ceil(16) {
        for mx in 0..w.div_ceil(16) {
            for b in 0..4 {
                let (bx, by) = (mx * 16 + (b & 1) * 8, my * 16 + (b >> 1) * 8);
                let mut px = [0f32; 64];
                for j in 0..8 {
                    for i in 0..8 {
                        px[j * 8 + i] = py(bx + i, by + j);
                    }
                }
                block(&mut bw, &dct, &px, &ql, &mut pyd, &dcl, &acl);
            }
            for (pl, pred) in [(&img.u, &mut pcb), (&img.v, &mut pcr)] {
                let mut px = [0f32; 64];
                for j in 0..8 {
                    for i in 0..8 {
                        px[j * 8 + i] = pc(pl, mx * 8 + i, my * 8 + j);
                    }
                }
                block(&mut bw, &dct, &px, &qc, pred, &dcc, &acc);
            }
        }
    }
    bw.flush();
    o.extend_from_slice(&bw.out);
    o.extend_from_slice(&[0xff, 0xd9]);
    o
}
