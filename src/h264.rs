//! Bo giai ma H.264 toi thieu cho KHUNG I (IDR): Main/Baseline/High, 4:2:0, CABAC, chi frame.
//! Khong ho tro: CAVLC, PAFF/MBAFF, I_PCM, transform 8x8, scaling matrix, nhieu slice group.
//! Tham chieu: ITU-T H.264 (muc 7, 8, 9.3) va libavcodec cua FFmpeg.

use crate::cabac_tables::{ALPHA, BETA, INIT_I, RANGE_LPS, TC0, TRANS_LPS};
use crate::rtsp::KeyFrame;

/// Anh YUV 4:2:0 da cat vien; `y` co do rong `stride_y`, `u`/`v` co `stride_c`.
pub struct Yuv {
    pub w: usize,
    pub h: usize,
    pub stride_y: usize,
    pub stride_c: usize,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
}

impl Yuv {
    /// Cat cac dong luma `y0..y1` (chan, de sac do 4:2:0 khong lech) thanh anh moi.
    pub fn rows(&self, y0: usize, y1: usize) -> Yuv {
        let (y1, c0, c1) = (y1.min(self.h), y0 / 2, y1.min(self.h).div_ceil(2));
        let (y0c, c0c) = (y0 * self.stride_y, c0 * self.stride_c);
        Yuv {
            w: self.w,
            h: y1 - y0,
            stride_y: self.stride_y,
            stride_c: self.stride_c,
            y: self.y[y0c..y1 * self.stride_y].to_vec(),
            u: self.u[c0c..c1 * self.stride_c].to_vec(),
            v: self.v[c0c..c1 * self.stride_c].to_vec(),
        }
    }
}

type R<T> = Result<T, String>;

// ---------------------------------------------------------------- bit reader

/// Bo emulation prevention (00 00 03 -> 00 00) khoi NAL (bo byte header).
fn rbsp(nal: &[u8]) -> Vec<u8> {
    let mut o = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in &nal[1..] {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        o.push(b);
    }
    o
}

struct Bits<'a> {
    d: &'a [u8],
    pos: usize,
}

impl<'a> Bits<'a> {
    fn new(d: &'a [u8]) -> Self {
        Bits { d, pos: 0 }
    }
    fn bit(&mut self) -> u32 {
        let b = self
            .d
            .get(self.pos >> 3)
            .map_or(0, |v| (v >> (7 - (self.pos & 7))) & 1);
        self.pos += 1;
        b as u32
    }
    fn u(&mut self, n: u32) -> u32 {
        (0..n).fold(0, |a, _| (a << 1) | self.bit())
    }
    fn ue(&mut self) -> R<u32> {
        let mut z = 0;
        while self.bit() == 0 {
            z += 1;
            if z > 31 || self.pos > self.d.len() * 8 {
                return Err("exp-golomb sai".into());
            }
        }
        Ok(((1u64 << z) - 1 + self.u(z) as u64) as u32)
    }
    fn se(&mut self) -> R<i32> {
        let k = self.ue()? as i64;
        Ok(if k & 1 == 1 { (k + 1) / 2 } else { -(k / 2) } as i32)
    }
}

// ------------------------------------------------------------------- SPS/PPS

#[derive(Default, Clone)]
struct Sps {
    mbw: usize,
    mbh: usize,
    crop_r: usize,
    crop_b: usize,
    log2_max_frame_num: u32,
    poc_type: u32,
    log2_max_poc_lsb: u32,
    delta_pic_order_always_zero: bool,
}

#[derive(Default, Clone)]
struct Pps {
    cabac: bool,
    bottom_field_pic_order: bool,
    init_qp: i32,
    chroma_qp_offset: [i32; 2],
    deblock_ctrl: bool,
    redundant_pic_cnt: bool,
    transform8x8: bool,
}

fn parse_sps(nal: &[u8]) -> R<Sps> {
    let d = rbsp(nal);
    let mut b = Bits::new(&d);
    let profile = b.u(8);
    b.u(16); // constraint flags + level
    b.ue()?; // sps id
    let mut s = Sps::default();
    if [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135].contains(&profile) {
        if b.ue()? != 1 {
            return Err("chi ho tro 4:2:0".into());
        }
        if b.ue()? != 0 || b.ue()? != 0 {
            return Err("chi ho tro 8 bit".into());
        }
        b.bit(); // qpprime_y_zero_transform_bypass
        if b.bit() == 1 {
            return Err("scaling matrix chua ho tro".into());
        }
    }
    s.log2_max_frame_num = b.ue()? + 4;
    s.poc_type = b.ue()?;
    match s.poc_type {
        0 => s.log2_max_poc_lsb = b.ue()? + 4,
        1 => {
            s.delta_pic_order_always_zero = b.bit() == 1;
            b.se()?;
            b.se()?;
            for _ in 0..b.ue()? {
                b.se()?;
            }
        }
        _ => {}
    }
    b.ue()?; // max_num_ref_frames
    b.bit(); // gaps
    s.mbw = b.ue()? as usize + 1;
    s.mbh = b.ue()? as usize + 1;
    if b.bit() == 0 {
        return Err("interlaced chua ho tro".into());
    }
    b.bit(); // direct_8x8_inference
    if b.bit() == 1 {
        let (l, r, t, bt) = (b.ue()?, b.ue()?, b.ue()?, b.ue()?);
        if l != 0 || t != 0 {
            return Err("crop trai/tren chua ho tro".into());
        }
        s.crop_r = r as usize * 2;
        s.crop_b = bt as usize * 2;
    }
    if s.mbw > 256 || s.mbh > 256 {
        return Err("kich thuoc qua lon".into());
    }
    Ok(s)
}

fn parse_pps(nal: &[u8]) -> R<Pps> {
    let d = rbsp(nal);
    let mut b = Bits::new(&d);
    b.ue()?;
    b.ue()?;
    let mut p = Pps {
        cabac: b.bit() == 1,
        bottom_field_pic_order: b.bit() == 1,
        ..Default::default()
    };
    if b.ue()? != 0 {
        return Err("slice group chua ho tro".into());
    }
    b.ue()?;
    b.ue()?;
    b.bit();
    b.u(2);
    p.init_qp = 26 + b.se()?;
    b.se()?;
    let o = b.se()?;
    p.chroma_qp_offset = [o, o];
    p.deblock_ctrl = b.bit() == 1;
    b.bit(); // constrained_intra_pred
    p.redundant_pic_cnt = b.bit() == 1;
    // phan mo rong chi co neu con du lieu (truoc bit stop)
    let total = d.len() * 8;
    let mut last = total;
    while last > 0 && (d[(last - 1) >> 3] >> (7 - ((last - 1) & 7))) & 1 == 0 {
        last -= 1;
    }
    if b.pos + 1 < last {
        p.transform8x8 = b.bit() == 1;
        if b.bit() == 1 {
            return Err("scaling matrix chua ho tro".into());
        }
        let o2 = b.se()?;
        p.chroma_qp_offset[1] = o2;
    }
    if !p.cabac {
        return Err("chi ho tro CABAC".into());
    }
    if p.transform8x8 {
        return Err("transform 8x8 chua ho tro".into());
    }
    Ok(p)
}

// --------------------------------------------------------------------- CABAC

struct Cabac<'a> {
    d: &'a [u8],
    pos: usize, // vi tri bit
    range: u32,
    off: u32,
    st: [u8; 460],
}

impl<'a> Cabac<'a> {
    fn new(d: &'a [u8], start_byte: usize, qp: i32) -> Self {
        let mut c = Cabac {
            d,
            pos: start_byte * 8,
            range: 510,
            off: 0,
            st: [0; 460],
        };
        c.off = (0..9).fold(0, |a, _| (a << 1) | c.bit());
        let q = qp.clamp(0, 51);
        for (i, s) in c.st.iter_mut().enumerate() {
            let [m, n] = INIT_I[i];
            let pre = (((m as i32 * q) >> 4) + n as i32).clamp(1, 126);
            *s = if pre <= 63 {
                ((63 - pre) << 1) as u8
            } else {
                (((pre - 64) << 1) | 1) as u8
            };
        }
        c
    }
    fn bit(&mut self) -> u32 {
        let b = self
            .d
            .get(self.pos >> 3)
            .map_or(0, |v| (v >> (7 - (self.pos & 7))) & 1);
        self.pos += 1;
        b as u32
    }
    fn dec(&mut self, ctx: usize) -> u32 {
        let s = self.st[ctx];
        let mut state = (s >> 1) as usize;
        let mut mps = (s & 1) as u32;
        let rlps = RANGE_LPS[state][((self.range >> 6) & 3) as usize] as u32;
        self.range -= rlps;
        let bin;
        if self.off >= self.range {
            bin = 1 - mps;
            self.off -= self.range;
            self.range = rlps;
            if state == 0 {
                mps = 1 - mps;
            }
            state = TRANS_LPS[state] as usize;
        } else {
            bin = mps;
            if state < 62 {
                state += 1;
            }
        }
        self.st[ctx] = ((state << 1) as u32 | mps) as u8;
        while self.range < 256 {
            self.range <<= 1;
            self.off = (self.off << 1) | self.bit();
        }
        bin
    }
    fn bypass(&mut self) -> u32 {
        self.off = (self.off << 1) | self.bit();
        if self.off >= self.range {
            self.off -= self.range;
            1
        } else {
            0
        }
    }
    fn terminate(&mut self) -> u32 {
        self.range -= 2;
        if self.off >= self.range {
            1
        } else {
            while self.range < 256 {
                self.range <<= 1;
                self.off = (self.off << 1) | self.bit();
            }
            0
        }
    }
}

// ------------------------------------------------------------------- tables

const ZZ: [usize; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];
const DC_SCAN: [usize; 4] = [0, 1, 2, 3];
const NORM: [[i32; 3]; 6] = [
    [10, 16, 13],
    [11, 18, 14],
    [13, 20, 16],
    [14, 23, 18],
    [16, 25, 20],
    [18, 29, 23],
];
const QPC: [i32; 22] = [
    29, 30, 31, 32, 32, 33, 34, 34, 35, 35, 36, 36, 37, 37, 37, 38, 38, 38, 39, 39, 39, 39,
];
// (cbf, sig, last, abs) goc ctx theo ctxBlockCat 0..4
const CBF: [usize; 5] = [85, 89, 93, 97, 101];
const SIG: [usize; 5] = [105, 120, 134, 149, 152];
const LAST: [usize; 5] = [166, 181, 195, 210, 213];
const ABS: [usize; 5] = [227, 237, 247, 257, 266];
const ABS1_CTX: [usize; 8] = [1, 2, 3, 4, 0, 0, 0, 0];
const ABSGT1_CTX: [usize; 8] = [5, 5, 5, 5, 6, 7, 8, 9];
const TRANS_EQ1: [usize; 8] = [1, 2, 3, 3, 4, 5, 6, 7];
const TRANS_GT1: [usize; 8] = [4, 4, 4, 4, 5, 6, 7, 7];

fn qp_chroma(qp: i32, off: i32) -> i32 {
    let q = (qp + off).clamp(0, 51);
    if q < 30 { q } else { QPC[(q - 30) as usize] }
}

fn pos_class(p: usize) -> usize {
    let (i, j) = (p >> 2, p & 3);
    if i & 1 == 0 && j & 1 == 0 {
        0
    } else if i & 1 == 1 && j & 1 == 1 {
        1
    } else {
        2
    }
}

fn idct4(c: &[i32; 16]) -> [i32; 16] {
    let mut t = [0i32; 16];
    for i in 0..4 {
        let (d0, d1, d2, d3) = (c[i * 4], c[i * 4 + 1], c[i * 4 + 2], c[i * 4 + 3]);
        let (e0, e1, e2, e3) = (d0 + d2, d0 - d2, (d1 >> 1) - d3, d1 + (d3 >> 1));
        t[i * 4] = e0 + e3;
        t[i * 4 + 1] = e1 + e2;
        t[i * 4 + 2] = e1 - e2;
        t[i * 4 + 3] = e0 - e3;
    }
    let mut r = [0i32; 16];
    for j in 0..4 {
        let (d0, d1, d2, d3) = (t[j], t[4 + j], t[8 + j], t[12 + j]);
        let (e0, e1, e2, e3) = (d0 + d2, d0 - d2, (d1 >> 1) - d3, d1 + (d3 >> 1));
        r[j] = (e0 + e3 + 32) >> 6;
        r[4 + j] = (e1 + e2 + 32) >> 6;
        r[8 + j] = (e1 - e2 + 32) >> 6;
        r[12 + j] = (e0 - e3 + 32) >> 6;
    }
    r
}

fn clip(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

// ------------------------------------------------------------------- decoder

#[derive(Clone, Default)]
struct Mb {
    i16: bool,
    cbp: u16, // bit0-3 luma, 4-5 chroma, 6/7 chroma DC cbf (cb/cr), 8 luma DC cbf
    cmode: u8,
    nnz_y: [u8; 16],
    nnz_c: [[u8; 4]; 2],
    ipm: [u8; 16],
}

struct Dec {
    sps: Sps,
    pps: Pps,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
    sy: usize,
    sc: usize,
    mbs: Vec<Mb>,
    mb_slice: Vec<i32>,
    blk_slice: Vec<i32>, // theo 4x4 luma, danh dau da giai ma (trong slice nao)
    mb_qp: Vec<i32>,
    last_dqp: i32,
    /// (disable_deblocking_filter_idc, alpha_offset, beta_offset) theo id slice
    slice_dbk: Vec<(u32, i32, i32)>,
}

/// Giai ma khung I cua `k` thanh YUV. `deblock`: bat loc deblocking trong vong lap.
pub fn decode(k: &KeyFrame, deblock: bool) -> R<Yuv> {
    let sps = parse_sps(&k.sps)?;
    let pps = parse_pps(&k.pps)?;
    let (mbw, mbh) = (sps.mbw, sps.mbh);
    let mut d = Dec {
        sy: mbw * 16,
        sc: mbw * 8,
        y: vec![0; mbw * mbh * 256],
        u: vec![0; mbw * mbh * 64],
        v: vec![0; mbw * mbh * 64],
        mbs: vec![Mb::default(); mbw * mbh],
        mb_slice: vec![-1; mbw * mbh],
        blk_slice: vec![-1; mbw * mbh * 16],
        mb_qp: vec![0; mbw * mbh],
        last_dqp: 0,
        slice_dbk: Vec::new(),
        sps,
        pps,
    };
    let mut slices = Vec::new();
    for (si, nal) in k.slices.iter().enumerate() {
        if nal.is_empty() || nal[0] & 31 != 5 {
            continue;
        }
        let data = rbsp(nal);
        let sl = d.slice_header(&data, si as i32)?;
        slices.push(sl.id);
        d.slice_dbk
            .push((sl.deblock_idc, sl.alpha_off, sl.beta_off));
        d.slice_data(&data, &sl)?;
    }
    let done = d.mb_slice.iter().filter(|s| **s >= 0).count();
    if done != mbw * mbh {
        return Err(format!("thieu macroblock: {done}/{}", mbw * mbh));
    }
    if deblock {
        d.deblock_all();
    }
    Ok(Yuv {
        w: mbw * 16 - d.sps.crop_r,
        h: mbh * 16 - d.sps.crop_b,
        stride_y: d.sy,
        stride_c: d.sc,
        y: d.y,
        u: d.u,
        v: d.v,
    })
}

struct SliceInfo {
    id: i32,
    first_mb: usize,
    qp: i32,
    deblock_idc: u32,
    alpha_off: i32,
    beta_off: i32,
    data_byte: usize,
}

impl Dec {
    fn slice_header(&mut self, data: &[u8], id: i32) -> R<SliceInfo> {
        let mut b = Bits::new(data);
        let first_mb = b.ue()? as usize;
        let st = b.ue()?;
        if st != 2 && st != 7 {
            return Err(format!("slice type {st} khong phai I"));
        }
        b.ue()?; // pps id
        b.u(self.sps.log2_max_frame_num);
        b.ue()?; // idr_pic_id
        match self.sps.poc_type {
            0 => {
                b.u(self.sps.log2_max_poc_lsb);
                if self.pps.bottom_field_pic_order {
                    b.se()?;
                }
            }
            1 if !self.sps.delta_pic_order_always_zero => {
                b.se()?;
                if self.pps.bottom_field_pic_order {
                    b.se()?;
                }
            }
            _ => {}
        }
        if self.pps.redundant_pic_cnt {
            b.ue()?;
        }
        b.u(2); // no_output_of_prior_pics, long_term_reference
        let qp = self.pps.init_qp + b.se()?;
        let (mut idc, mut ao, mut bo) = (0, 0, 0);
        if self.pps.deblock_ctrl {
            idc = b.ue()?;
            if idc != 1 {
                ao = b.se()? * 2;
                bo = b.se()? * 2;
            }
        }
        // cabac_alignment_one_bit
        let data_byte = b.pos.div_ceil(8);
        Ok(SliceInfo {
            id,
            first_mb,
            qp,
            deblock_idc: idc,
            alpha_off: ao,
            beta_off: bo,
            data_byte,
        })
    }

    fn slice_data(&mut self, data: &[u8], sl: &SliceInfo) -> R<()> {
        let mut c = Cabac::new(data, sl.data_byte, sl.qp);
        let total = self.sps.mbw * self.sps.mbh;
        let mut qp = sl.qp;
        self.last_dqp = 0;
        let mut n = sl.first_mb;
        loop {
            if n >= total {
                return Err("slice vuot qua so macroblock".into());
            }
            self.decode_mb(&mut c, n, sl, &mut qp)?;
            n += 1;
            if c.terminate() == 1 {
                return Ok(());
            }
            if c.pos > data.len() * 8 + 64 {
                return Err("het du lieu slice".into());
            }
        }
    }

    // ---- lang gieng
    fn left(&self, n: usize, sid: i32) -> Option<usize> {
        (!n.is_multiple_of(self.sps.mbw) && self.mb_slice[n - 1] == sid).then(|| n - 1)
    }
    fn top(&self, n: usize, sid: i32) -> Option<usize> {
        (n >= self.sps.mbw && self.mb_slice[n - self.sps.mbw] == sid).then(|| n - self.sps.mbw)
    }

    fn decode_mb(&mut self, c: &mut Cabac, n: usize, sl: &SliceInfo, qp: &mut i32) -> R<()> {
        let mbw = self.sps.mbw;
        let (mx, my) = (n % mbw, n / mbw);
        let sid = sl.id;
        let la = self.left(n, sid);
        let tp = self.top(n, sid);

        // mb_type (lat I)
        let mut inc = 0;
        if la.is_some_and(|i| self.mbs[i].i16) {
            inc += 1;
        }
        if tp.is_some_and(|i| self.mbs[i].i16) {
            inc += 1;
        }
        let mut mb = Mb::default();
        let (mut i16mode, mut cbp_c, mut cbp_l) = (0usize, 0u16, 0u16);
        if c.dec(3 + inc) == 1 {
            if c.terminate() == 1 {
                return Err("I_PCM chua ho tro".into());
            }
            mb.i16 = true;
            cbp_l = if c.dec(3 + 3) == 1 { 15 } else { 0 };
            if c.dec(3 + 4) == 1 {
                cbp_c = 1 + c.dec(3 + 5) as u16;
            }
            i16mode = (2 * c.dec(3 + 6) + c.dec(3 + 7)) as usize;
        }

        // che do du doan 4x4
        if !mb.i16 {
            for blk in 0..16 {
                let (bx, by) = blk_xy(blk);
                let a = if bx > 0 {
                    Some(mb.ipm[by * 4 + bx - 1])
                } else {
                    la.map(|i| self.mbs[i].ipm[by * 4 + 3])
                };
                let b = if by > 0 {
                    Some(mb.ipm[(by - 1) * 4 + bx])
                } else {
                    tp.map(|i| self.mbs[i].ipm[12 + bx])
                };
                let pred = match (a, b) {
                    (Some(a), Some(b)) => a.min(b),
                    _ => 2,
                };
                let mode = if c.dec(68) == 1 {
                    pred
                } else {
                    let rem = c.dec(69) + 2 * c.dec(69) + 4 * c.dec(69);
                    (rem + (rem >= pred as u32) as u32) as u8
                };
                mb.ipm[by * 4 + bx] = mode;
            }
        } else {
            mb.ipm = [2; 16];
        }

        // intra_chroma_pred_mode
        {
            let mut inc = 0;
            if la.is_some_and(|i| self.mbs[i].cmode != 0) {
                inc += 1;
            }
            if tp.is_some_and(|i| self.mbs[i].cmode != 0) {
                inc += 1;
            }
            mb.cmode = if c.dec(64 + inc) == 0 {
                0
            } else if c.dec(67) == 0 {
                1
            } else if c.dec(67) == 0 {
                2
            } else {
                3
            };
        }

        // coded_block_pattern
        if !mb.i16 {
            let lcbp = la.map_or(15, |i| self.mbs[i].cbp & 15);
            let tcbp = tp.map_or(15, |i| self.mbs[i].cbp & 15);
            let mut cbp = 0u16;
            for b8 in 0..4usize {
                let (bx, by) = (b8 & 1, b8 >> 1);
                let a = if bx > 0 {
                    (cbp >> (b8 - 1)) & 1
                } else {
                    (lcbp >> (b8 + 1)) & 1
                };
                let b = if by > 0 {
                    (cbp >> (b8 - 2)) & 1
                } else {
                    (tcbp >> (b8 + 2)) & 1
                };
                let ctx = 73 + (a == 0) as usize + 2 * (b == 0) as usize;
                cbp |= (c.dec(ctx) as u16) << b8;
            }
            cbp_l = cbp;
            let lc = la.map_or(0, |i| (self.mbs[i].cbp >> 4) & 3);
            let tc = tp.map_or(0, |i| (self.mbs[i].cbp >> 4) & 3);
            let mut inc = (lc > 0) as usize + 2 * (tc > 0) as usize;
            if c.dec(77 + inc) == 1 {
                inc = 4 + (lc == 2) as usize + 2 * (tc == 2) as usize;
                cbp_c = 1 + c.dec(77 + inc) as u16;
            }
        }
        mb.cbp = cbp_l | (cbp_c << 4);

        // mb_qp_delta
        let mut coeffs_present = mb.cbp != 0 || mb.i16;
        if coeffs_present {
            if c.dec(60 + (self.last_dqp != 0) as usize) == 1 {
                let mut val = 1;
                let mut ctx = 2;
                while c.dec(60 + ctx) == 1 {
                    ctx = 3;
                    val += 1;
                    if val > 104 {
                        return Err("mb_qp_delta sai".into());
                    }
                }
                let d = if val & 1 == 1 {
                    (val + 1) >> 1
                } else {
                    -((val + 1) >> 1)
                };
                self.last_dqp = d;
                *qp = (*qp + d + 52) % 52;
            } else {
                self.last_dqp = 0;
            }
        } else {
            self.last_dqp = 0;
            coeffs_present = false;
        }
        let _ = coeffs_present;
        let qpy = *qp;
        let qpc = [
            qp_chroma(qpy, self.pps.chroma_qp_offset[0]),
            qp_chroma(qpy, self.pps.chroma_qp_offset[1]),
        ];

        // ---- residual
        let mut luma = [[0i32; 16]; 16]; // theo blkIdx, he so tho theo vi tri raster 4x4
        let mut ydc = [0i32; 16];
        let mut cdc = [[0i32; 4]; 2];
        let mut cac = [[[0i32; 16]; 4]; 2];

        if mb.i16 {
            let inc = self.cbf_dc_inc(&mb, la, tp, 8);
            if self.residual(c, 0, inc, 16, &ZZ, 0, &mut ydc) > 0 {
                mb.cbp |= 1 << 8;
            }
        }
        for (blk, lb) in luma.iter_mut().enumerate() {
            let (bx, by) = blk_xy(blk);
            if (cbp_l >> (blk >> 2)) & 1 == 0 {
                continue;
            }
            let (cat, max, off) = if mb.i16 { (1, 15, 1) } else { (2, 16, 0) };
            let inc = self.cbf_blk_inc(&mb, la, tp, bx, by);
            let cnt = self.residual(c, cat, inc, max, &ZZ, off, lb);
            mb.nnz_y[by * 4 + bx] = cnt as u8;
        }
        if cbp_c > 0 {
            for (ch, dcs) in cdc.iter_mut().enumerate() {
                let inc = self.cbf_dc_inc(&mb, la, tp, 6 + ch);
                if self.residual(c, 3, inc, 4, &DC_SCAN, 0, dcs) > 0 {
                    mb.cbp |= 1 << (6 + ch);
                }
            }
        }
        if cbp_c == 2 {
            for ch in 0..2usize {
                for blk in 0..4usize {
                    let (bx, by) = (blk & 1, blk >> 1);
                    let inc = self.cbf_chroma_inc(&mb, la, tp, ch, bx, by);
                    let cnt = self.residual(c, 4, inc, 15, &ZZ, 1, &mut cac[ch][blk]);
                    mb.nnz_c[ch][blk] = cnt as u8;
                }
            }
        }

        // ---- tai tao
        self.mb_slice[n] = sid;
        self.mb_qp[n] = qpy;
        let (px, py) = (mx * 16, my * 16);
        let (b4x, b4y) = (mx * 4, my * 4);
        let w4 = mbw * 4;
        if mb.i16 {
            // DC: Hadamard nguoc + dequant
            let v0 = NORM[(qpy % 6) as usize][0] * 16;
            let f = hadamard4(&ydc);
            let mut dcy = [0i32; 16];
            for i in 0..16 {
                dcy[i] = if qpy >= 36 {
                    (f[i] * v0) << (qpy / 6 - 6)
                } else {
                    (f[i] * v0 + (1 << (5 - qpy / 6))) >> (6 - qpy / 6)
                };
            }
            let tl = self.blk_ok(b4x as isize - 1, b4y as isize - 1, sid, w4);
            self.pred16(px, py, la.is_some(), tp.is_some(), tl, i16mode)?;
            for (blk, lb) in luma.iter().enumerate() {
                let (bx, by) = blk_xy(blk);
                let mut co = [0i32; 16];
                for p in 1..16 {
                    co[p] = dequant(lb[p], qpy, p);
                }
                co[0] = dcy[by * 4 + bx];
                self.add_residual(0, px + bx * 4, py + by * 4, &co);
                self.blk_slice[(b4y + by) * w4 + b4x + bx] = sid;
            }
        } else {
            for (blk, lb) in luma.iter().enumerate() {
                let (bx, by) = blk_xy(blk);
                let (gx, gy) = (b4x + bx, b4y + by);
                let avail_l = bx > 0 || la.is_some();
                let avail_t = by > 0 || tp.is_some();
                let tl_ok = self.blk_ok(gx as isize - 1, gy as isize - 1, sid, w4);
                let tr_ok = self.blk_ok(gx as isize + 1, gy as isize - 1, sid, w4);
                self.pred4(
                    px + bx * 4,
                    py + by * 4,
                    mb.ipm[by * 4 + bx],
                    avail_l,
                    avail_t,
                    tl_ok,
                    tr_ok,
                )?;
                let mut co = [0i32; 16];
                for p in 0..16 {
                    co[p] = dequant(lb[p], qpy, p);
                }
                self.add_residual(0, px + bx * 4, py + by * 4, &co);
                self.blk_slice[gy * w4 + gx] = sid;
            }
        }

        // sac do
        let (cx, cy) = (mx * 8, my * 8);
        for ch in 0..2usize {
            let tl = self.blk_ok(b4x as isize - 1, b4y as isize - 1, sid, w4);
            self.pred_chroma(ch, cx, cy, la.is_some(), tp.is_some(), tl, mb.cmode)?;
            let qc = qpc[ch];
            let f = [
                cdc[ch][0] + cdc[ch][1] + cdc[ch][2] + cdc[ch][3],
                cdc[ch][0] - cdc[ch][1] + cdc[ch][2] - cdc[ch][3],
                cdc[ch][0] + cdc[ch][1] - cdc[ch][2] - cdc[ch][3],
                cdc[ch][0] - cdc[ch][1] - cdc[ch][2] + cdc[ch][3],
            ];
            let v0 = NORM[(qc % 6) as usize][0] * 16;
            for blk in 0..4usize {
                let mut co = [0i32; 16];
                for p in 1..16 {
                    co[p] = dequant(cac[ch][blk][p], qc, p);
                }
                co[0] = ((f[blk] * v0) << (qc / 6)) >> 5;
                self.add_residual(1 + ch, cx + (blk & 1) * 4, cy + (blk >> 1) * 4, &co);
            }
        }
        self.mbs[n] = mb;
        Ok(())
    }

    fn blk_ok(&self, gx: isize, gy: isize, sid: i32, w4: usize) -> bool {
        gx >= 0
            && gy >= 0
            && (gx as usize) < w4
            && self.blk_slice[gy as usize * w4 + gx as usize] == sid
    }

    // ---- ctx coded_block_flag
    fn cbf_dc_inc(&self, _mb: &Mb, la: Option<usize>, tp: Option<usize>, bit: usize) -> usize {
        let f = |o: Option<usize>| o.map_or(1, |i| ((self.mbs[i].cbp >> bit) & 1) as usize);
        f(la) + 2 * f(tp)
    }
    fn cbf_blk_inc(
        &self,
        mb: &Mb,
        la: Option<usize>,
        tp: Option<usize>,
        bx: usize,
        by: usize,
    ) -> usize {
        let a = if bx > 0 {
            (mb.nnz_y[by * 4 + bx - 1] > 0) as usize
        } else {
            la.map_or(1, |i| (self.mbs[i].nnz_y[by * 4 + 3] > 0) as usize)
        };
        let b = if by > 0 {
            (mb.nnz_y[(by - 1) * 4 + bx] > 0) as usize
        } else {
            tp.map_or(1, |i| (self.mbs[i].nnz_y[12 + bx] > 0) as usize)
        };
        a + 2 * b
    }
    fn cbf_chroma_inc(
        &self,
        mb: &Mb,
        la: Option<usize>,
        tp: Option<usize>,
        ch: usize,
        bx: usize,
        by: usize,
    ) -> usize {
        let a = if bx > 0 {
            (mb.nnz_c[ch][by * 2] > 0) as usize
        } else {
            la.map_or(1, |i| (self.mbs[i].nnz_c[ch][by * 2 + 1] > 0) as usize)
        };
        let b = if by > 0 {
            (mb.nnz_c[ch][bx] > 0) as usize
        } else {
            tp.map_or(1, |i| (self.mbs[i].nnz_c[ch][2 + bx] > 0) as usize)
        };
        a + 2 * b
    }

    #[allow(clippy::too_many_arguments)]
    /// Doc 1 khoi he so. Tra ve so he so khac 0 (0 neu coded_block_flag = 0).
    /// `out[scan[i + off]] = muc` (muc tho, chua dequant).
    fn residual(
        &mut self,
        c: &mut Cabac,
        cat: usize,
        cbf_inc: usize,
        max: usize,
        scan: &[usize],
        off: usize,
        out: &mut [i32],
    ) -> usize {
        if c.dec(CBF[cat] + cbf_inc) == 0 {
            return 0;
        }
        let mut idx = [0usize; 16];
        let mut cnt = 0;
        let mut ended = false;
        for i in 0..max - 1 {
            if c.dec(SIG[cat] + i) == 1 {
                idx[cnt] = i;
                cnt += 1;
                if c.dec(LAST[cat] + i) == 1 {
                    ended = true;
                    break;
                }
            }
        }
        if !ended {
            idx[cnt] = max - 1;
            cnt += 1;
        }
        let total = cnt;
        let mut node = 0usize;
        while cnt > 0 {
            cnt -= 1;
            let j = scan[idx[cnt] + off];
            let mut ctx = ABS[cat] + ABS1_CTX[node];
            let level;
            if c.dec(ctx) == 0 {
                node = TRANS_EQ1[node];
                level = 1i32;
            } else {
                ctx = ABS[cat] + ABSGT1_CTX[node];
                node = TRANS_GT1[node];
                let mut a = 2i32;
                while a < 15 && c.dec(ctx) == 1 {
                    a += 1;
                }
                if a >= 15 {
                    let mut k = 0;
                    while c.bypass() == 1 && k < 23 {
                        k += 1;
                    }
                    a = 1;
                    while k > 0 {
                        k -= 1;
                        a = 2 * a + c.bypass() as i32;
                    }
                    a += 14;
                }
                level = a;
            }
            out[j] = if c.bypass() == 1 { -level } else { level };
        }
        total
    }
}

fn blk_xy(blk: usize) -> (usize, usize) {
    (
        (blk & 1) + 2 * ((blk >> 2) & 1),
        ((blk >> 1) & 1) + 2 * (blk >> 3),
    )
}

fn dequant(c: i32, qp: i32, pos: usize) -> i32 {
    if c == 0 {
        0
    } else {
        (c * NORM[(qp % 6) as usize][pos_class(pos)]) << (qp / 6)
    }
}

fn hadamard4(c: &[i32; 16]) -> [i32; 16] {
    let mut t = [0i32; 16];
    for i in 0..4 {
        let r = &c[i * 4..i * 4 + 4];
        t[i * 4] = r[0] + r[1] + r[2] + r[3];
        t[i * 4 + 1] = r[0] + r[1] - r[2] - r[3];
        t[i * 4 + 2] = r[0] - r[1] - r[2] + r[3];
        t[i * 4 + 3] = r[0] - r[1] + r[2] - r[3];
    }
    let mut o = [0i32; 16];
    for j in 0..4 {
        let (a, b, cc, d) = (t[j], t[4 + j], t[8 + j], t[12 + j]);
        o[j] = a + b + cc + d;
        o[4 + j] = a + b - cc - d;
        o[8 + j] = a - b - cc + d;
        o[12 + j] = a - b + cc - d;
    }
    o
}

impl Dec {
    /// Cong phan du (IDCT 4x4) vao khoi 4x4 da du doan. `pl`: 0 = Y, 1 = U, 2 = V.
    fn add_residual(&mut self, pl: usize, x: usize, y: usize, co: &[i32; 16]) {
        let r = idct4(co);
        let (buf, stride) = self.plane(pl);
        for j in 0..4 {
            for i in 0..4 {
                let p = &mut buf[(y + j) * stride + x + i];
                *p = clip(*p as i32 + r[j * 4 + i]);
            }
        }
    }

    fn plane(&mut self, pl: usize) -> (&mut Vec<u8>, usize) {
        match pl {
            0 => (&mut self.y, self.sy),
            1 => (&mut self.u, self.sc),
            _ => (&mut self.v, self.sc),
        }
    }
}

// ------------------------------------------------------------ du doan noi khung

impl Dec {
    /// Du doan 4x4 luma theo 9 che do (muc 8.3.1.2).
    #[allow(clippy::too_many_arguments)]
    fn pred4(
        &mut self,
        x: usize,
        y: usize,
        mode: u8,
        al: bool,
        at: bool,
        atl: bool,
        atr: bool,
    ) -> R<()> {
        let s = self.sy;
        let mut t = [0i32; 8];
        let mut l = [0i32; 4];
        let mut tl = 0i32;
        if at {
            for (i, v) in t.iter_mut().enumerate().take(4) {
                *v = self.y[(y - 1) * s + x + i] as i32;
            }
            for i in 4..8 {
                t[i] = if atr {
                    self.y[(y - 1) * s + x + i] as i32
                } else {
                    t[3]
                };
            }
        }
        if al {
            for (j, v) in l.iter_mut().enumerate() {
                *v = self.y[(y + j) * s + x - 1] as i32;
            }
        }
        if atl {
            tl = self.y[(y - 1) * s + x - 1] as i32;
        }
        let need = match mode {
            0 | 3 | 7 => at,
            1 | 8 => al,
            2 => true,
            4..=6 => at && al && atl,
            _ => false,
        };
        if !need {
            return Err(format!("che do 4x4 {mode} thieu lang gieng"));
        }
        let tt = |i: isize| if i < 0 { tl } else { t[i as usize] };
        let ll = |j: isize| if j < 0 { tl } else { l[j as usize] };
        let mut p = [0i32; 16];
        for yy in 0..4usize {
            for xx in 0..4usize {
                let (xi, yi) = (xx as isize, yy as isize);
                p[yy * 4 + xx] = match mode {
                    0 => t[xx],
                    1 => l[yy],
                    2 => match (al, at) {
                        (true, true) => {
                            (t[..4].iter().sum::<i32>() + l.iter().sum::<i32>() + 4) >> 3
                        }
                        (true, false) => (l.iter().sum::<i32>() + 2) >> 2,
                        (false, true) => (t[..4].iter().sum::<i32>() + 2) >> 2,
                        _ => 128,
                    },
                    3 => {
                        if xx == 3 && yy == 3 {
                            (t[6] + 3 * t[7] + 2) >> 2
                        } else {
                            let k = xx + yy;
                            (t[k] + 2 * t[k + 1] + t[k + 2] + 2) >> 2
                        }
                    }
                    4 => {
                        if xx > yy {
                            let d = (xx - yy) as isize;
                            (tt(d - 2) + 2 * tt(d - 1) + tt(d) + 2) >> 2
                        } else if xx < yy {
                            let d = (yy - xx) as isize;
                            (ll(d - 2) + 2 * ll(d - 1) + ll(d) + 2) >> 2
                        } else {
                            (t[0] + 2 * tl + l[0] + 2) >> 2
                        }
                    }
                    5 => {
                        let z = 2 * xi - yi;
                        if z >= 0 && z & 1 == 0 {
                            (tt(xi - (yi >> 1) - 1) + tt(xi - (yi >> 1)) + 1) >> 1
                        } else if z >= 0 {
                            (tt(xi - (yi >> 1) - 2)
                                + 2 * tt(xi - (yi >> 1) - 1)
                                + tt(xi - (yi >> 1))
                                + 2)
                                >> 2
                        } else if z == -1 {
                            (l[0] + 2 * tl + t[0] + 2) >> 2
                        } else {
                            (ll(yi - 1) + 2 * ll(yi - 2) + ll(yi - 3) + 2) >> 2
                        }
                    }
                    6 => {
                        let z = 2 * yi - xi;
                        if z >= 0 && z & 1 == 0 {
                            (ll(yi - (xi >> 1) - 1) + ll(yi - (xi >> 1)) + 1) >> 1
                        } else if z >= 0 {
                            (ll(yi - (xi >> 1) - 2)
                                + 2 * ll(yi - (xi >> 1) - 1)
                                + ll(yi - (xi >> 1))
                                + 2)
                                >> 2
                        } else if z == -1 {
                            (l[0] + 2 * tl + t[0] + 2) >> 2
                        } else {
                            (tt(xi - 1) + 2 * tt(xi - 2) + tt(xi - 3) + 2) >> 2
                        }
                    }
                    7 => {
                        let k = xx + (yy >> 1);
                        if yy & 1 == 0 {
                            (t[k] + t[k + 1] + 1) >> 1
                        } else {
                            (t[k] + 2 * t[k + 1] + t[k + 2] + 2) >> 2
                        }
                    }
                    _ => {
                        let z = xx + 2 * yy;
                        let k = yy + (xx >> 1);
                        if z > 5 {
                            l[3]
                        } else if z == 5 {
                            (l[2] + 3 * l[3] + 2) >> 2
                        } else if z & 1 == 0 {
                            (l[k] + l[k + 1] + 1) >> 1
                        } else {
                            (l[k] + 2 * l[k + 1] + l[k + 2] + 2) >> 2
                        }
                    }
                };
            }
        }
        for yy in 0..4 {
            for xx in 0..4 {
                self.y[(y + yy) * s + x + xx] = clip(p[yy * 4 + xx]);
            }
        }
        Ok(())
    }

    /// Du doan Intra16x16: 0 doc, 1 ngang, 2 DC, 3 plane.
    fn pred16(&mut self, x: usize, y: usize, al: bool, at: bool, atl: bool, mode: usize) -> R<()> {
        let s = self.sy;
        let px = |dx: isize, dy: isize, y_: &Vec<u8>| -> i32 {
            y_[((y as isize + dy) as usize) * s + (x as isize + dx) as usize] as i32
        };
        match mode {
            0 if at => {
                for j in 0..16 {
                    for i in 0..16 {
                        self.y[(y + j) * s + x + i] = self.y[(y - 1) * s + x + i];
                    }
                }
            }
            1 if al => {
                for j in 0..16 {
                    let v = self.y[(y + j) * s + x - 1];
                    for i in 0..16 {
                        self.y[(y + j) * s + x + i] = v;
                    }
                }
            }
            2 => {
                let st: i32 = if at {
                    (0..16).map(|i| px(i, -1, &self.y)).sum()
                } else {
                    0
                };
                let sl: i32 = if al {
                    (0..16).map(|j| px(-1, j, &self.y)).sum()
                } else {
                    0
                };
                let dc = match (al, at) {
                    (true, true) => (st + sl + 16) >> 5,
                    (true, false) => (sl + 8) >> 4,
                    (false, true) => (st + 8) >> 4,
                    _ => 128,
                };
                for j in 0..16 {
                    for i in 0..16 {
                        self.y[(y + j) * s + x + i] = dc as u8;
                    }
                }
            }
            3 if at && al && atl => {
                let (mut h, mut v) = (0, 0);
                for k in 0..8isize {
                    h += (k as i32 + 1) * (px(8 + k, -1, &self.y) - px(6 - k, -1, &self.y));
                    v += (k as i32 + 1) * (px(-1, 8 + k, &self.y) - px(-1, 6 - k, &self.y));
                }
                let a = 16 * (px(-1, 15, &self.y) + px(15, -1, &self.y));
                let b = (5 * h + 32) >> 6;
                let c = (5 * v + 32) >> 6;
                for j in 0..16isize {
                    for i in 0..16isize {
                        let val = (a + b * (i as i32 - 7) + c * (j as i32 - 7) + 16) >> 5;
                        self.y[(y + j as usize) * s + x + i as usize] = clip(val);
                    }
                }
            }
            _ => return Err(format!("che do 16x16 {mode} thieu lang gieng")),
        }
        Ok(())
    }

    /// Du doan sac do 8x8: 0 DC, 1 ngang, 2 doc, 3 plane.
    #[allow(clippy::too_many_arguments)]
    fn pred_chroma(
        &mut self,
        ch: usize,
        x: usize,
        y: usize,
        al: bool,
        at: bool,
        atl: bool,
        mode: u8,
    ) -> R<()> {
        let s = self.sc;
        let (buf, _) = self.plane(1 + ch);
        let g = |b: &Vec<u8>, dx: isize, dy: isize| -> i32 {
            b[((y as isize + dy) as usize) * s + (x as isize + dx) as usize] as i32
        };
        match mode {
            0 => {
                for by in 0..2usize {
                    for bx in 0..2usize {
                        let st: i32 = if at {
                            (0..4).map(|i| g(buf, (bx * 4 + i) as isize, -1)).sum()
                        } else {
                            0
                        };
                        let sl: i32 = if al {
                            (0..4).map(|j| g(buf, -1, (by * 4 + j) as isize)).sum()
                        } else {
                            0
                        };
                        let dc = if (bx == 0 && by == 0) || (bx > 0 && by > 0) {
                            match (al, at) {
                                (true, true) => (st + sl + 4) >> 3,
                                (true, false) => (sl + 2) >> 2,
                                (false, true) => (st + 2) >> 2,
                                _ => 128,
                            }
                        } else if bx > 0 {
                            if at {
                                (st + 2) >> 2
                            } else if al {
                                (sl + 2) >> 2
                            } else {
                                128
                            }
                        } else if al {
                            (sl + 2) >> 2
                        } else if at {
                            (st + 2) >> 2
                        } else {
                            128
                        };
                        for j in 0..4 {
                            for i in 0..4 {
                                buf[(y + by * 4 + j) * s + x + bx * 4 + i] = dc as u8;
                            }
                        }
                    }
                }
            }
            1 if al => {
                for j in 0..8 {
                    let v = buf[(y + j) * s + x - 1];
                    for i in 0..8 {
                        buf[(y + j) * s + x + i] = v;
                    }
                }
            }
            2 if at => {
                for j in 0..8 {
                    for i in 0..8 {
                        buf[(y + j) * s + x + i] = buf[(y - 1) * s + x + i];
                    }
                }
            }
            3 if at && al && atl => {
                let (mut h, mut v) = (0, 0);
                for k in 0..4isize {
                    h += (k as i32 + 1) * (g(buf, 4 + k, -1) - g(buf, 2 - k, -1));
                    v += (k as i32 + 1) * (g(buf, -1, 4 + k) - g(buf, -1, 2 - k));
                }
                let a = 16 * (g(buf, -1, 7) + g(buf, 7, -1));
                let b = (34 * h + 32) >> 6;
                let c = (34 * v + 32) >> 6;
                for j in 0..8isize {
                    for i in 0..8isize {
                        let val = (a + b * (i as i32 - 3) + c * (j as i32 - 3) + 16) >> 5;
                        buf[(y + j as usize) * s + x + i as usize] = clip(val);
                    }
                }
            }
            _ => return Err(format!("che do sac do {mode} thieu lang gieng")),
        }
        Ok(())
    }

    /// Loc deblocking cho khung I (bS = 4 o bien macroblock, 3 o bien trong), theo thu tu macroblock.
    fn deblock_all(&mut self) {
        let mbw = self.sps.mbw;
        for n in 0..mbw * self.sps.mbh {
            let (mx, my) = (n % mbw, n / mbw);
            let sid = self.mb_slice[n];
            let (idc, ao, bo) = self.slice_dbk[sid as usize];
            if idc == 1 {
                continue;
            }
            let left = (mx > 0 && (idc != 2 || self.mb_slice[n - 1] == sid)).then(|| n - 1);
            let top = (my > 0 && (idc != 2 || self.mb_slice[n - mbw] == sid)).then(|| n - mbw);
            let qq = self.mb_qp[n];
            for vertical in [true, false] {
                let nb = if vertical { left } else { top };
                for e in 0..4usize {
                    let qp_p = if e == 0 {
                        match nb {
                            Some(p) => self.mb_qp[p],
                            None => continue,
                        }
                    } else {
                        qq
                    };
                    let bs = if e == 0 { 4 } else { 3 };
                    let (px, py) = (mx * 16, my * 16);
                    let (pos, along, across) = if vertical {
                        (py * self.sy + px + 4 * e, self.sy, 1)
                    } else {
                        ((py + 4 * e) * self.sy + px, 1, self.sy)
                    };
                    let (a, b) = ((qp_p + qq + 1) >> 1, ao);
                    self.edge(0, pos, along, across, 16, bs, a, b, bo);
                }
                for ch in 0..2usize {
                    for e in 0..2usize {
                        let o = self.pps.chroma_qp_offset[ch];
                        let qp_p = if e == 0 {
                            match nb {
                                Some(p) => qp_chroma(self.mb_qp[p], o),
                                None => continue,
                            }
                        } else {
                            qp_chroma(qq, o)
                        };
                        let bs = if e == 0 { 4 } else { 3 };
                        let (cx, cy) = (mx * 8, my * 8);
                        let (pos, along, across) = if vertical {
                            (cy * self.sc + cx + 4 * e, self.sc, 1)
                        } else {
                            ((cy + 4 * e) * self.sc + cx, 1, self.sc)
                        };
                        let a = (qp_p + qp_chroma(qq, o) + 1) >> 1;
                        self.edge(1 + ch, pos, along, across, 8, bs, a, ao, bo);
                    }
                }
            }
        }
    }

    /// Loc 1 bien dai `count` diem: p_i = buf[pos - (i+1)*across], q_i = buf[pos + i*across].
    #[allow(clippy::too_many_arguments)]
    fn edge(
        &mut self,
        pl: usize,
        pos: usize,
        along: usize,
        across: usize,
        count: usize,
        bs: i32,
        qpav: i32,
        ao: i32,
        bo: i32,
    ) {
        let ia = (qpav + ao).clamp(0, 51) as usize;
        let ib = (qpav + bo).clamp(0, 51) as usize;
        let (alpha, beta) = (ALPHA[ia] as i32, BETA[ib] as i32);
        if alpha == 0 || beta == 0 {
            return;
        }
        let chroma = pl != 0;
        let tc0 = if bs < 4 {
            TC0[ia][(bs - 1) as usize] as i32
        } else {
            0
        };
        let (buf, _) = self.plane(pl);
        for k in 0..count {
            let q = pos + k * along;
            let g = |b: &Vec<u8>, i: isize| b[(q as isize + i * across as isize) as usize] as i32;
            let (p0, p1, q0, q1) = (g(buf, -1), g(buf, -2), g(buf, 0), g(buf, 1));
            if (p0 - q0).abs() >= alpha || (p1 - p0).abs() >= beta || (q1 - q0).abs() >= beta {
                continue;
            }
            let set = |b: &mut Vec<u8>, i: isize, v: i32| {
                b[(q as isize + i * across as isize) as usize] = clip(v)
            };
            if bs < 4 {
                let (mut tc, mut ap, mut aq) = (tc0 + 1, 0, 0);
                if !chroma {
                    let (p2, q2) = (g(buf, -3), g(buf, 2));
                    ap = ((p2 - p0).abs() < beta) as i32;
                    aq = ((q2 - q0).abs() < beta) as i32;
                    tc = tc0 + ap + aq;
                    if ap == 1 {
                        set(
                            buf,
                            -2,
                            p1 + ((p2 + ((p0 + q0 + 1) >> 1) - (p1 << 1)) >> 1).clamp(-tc0, tc0),
                        );
                    }
                    if aq == 1 {
                        set(
                            buf,
                            1,
                            q1 + ((q2 + ((p0 + q0 + 1) >> 1) - (q1 << 1)) >> 1).clamp(-tc0, tc0),
                        );
                    }
                }
                let _ = (ap, aq);
                let d = ((((q0 - p0) << 2) + (p1 - q1) + 4) >> 3).clamp(-tc, tc);
                set(buf, -1, p0 + d);
                set(buf, 0, q0 - d);
            } else if chroma {
                set(buf, -1, (2 * p1 + p0 + q1 + 2) >> 2);
                set(buf, 0, (2 * q1 + q0 + p1 + 2) >> 2);
            } else {
                let (p2, q2, p3, q3) = (g(buf, -3), g(buf, 2), g(buf, -4), g(buf, 3));
                let small = (p0 - q0).abs() < (alpha >> 2) + 2;
                if small && (p2 - p0).abs() < beta {
                    set(buf, -1, (p2 + 2 * p1 + 2 * p0 + 2 * q0 + q1 + 4) >> 3);
                    set(buf, -2, (p2 + p1 + p0 + q0 + 2) >> 2);
                    set(buf, -3, (2 * p3 + 3 * p2 + p1 + p0 + q0 + 4) >> 3);
                } else {
                    set(buf, -1, (2 * p1 + p0 + q1 + 2) >> 2);
                }
                if small && (q2 - q0).abs() < beta {
                    set(buf, 0, (p1 + 2 * p0 + 2 * q0 + 2 * q1 + q2 + 4) >> 3);
                    set(buf, 1, (p0 + q0 + q1 + q2 + 2) >> 2);
                    set(buf, 2, (2 * q3 + 3 * q2 + q1 + q0 + p0 + 4) >> 3);
                } else {
                    set(buf, 0, (2 * q1 + q0 + p1 + 2) >> 2);
                }
            }
        }
    }
}
