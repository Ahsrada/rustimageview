//! AVIF 디코딩: avif-parse(컨테이너) + rav1d(dav1d의 순수 Rust 포팅, asm 없이) + YUV→RGB 변환.

use std::io::Cursor;
use std::mem::MaybeUninit;
use std::ptr::NonNull;

use rav1d::include::dav1d::data::Dav1dData;
use rav1d::include::dav1d::dav1d::{Dav1dContext, Dav1dSettings};
use rav1d::include::dav1d::headers::{
    DAV1D_MC_BT2020_NCL, DAV1D_MC_BT709, DAV1D_MC_IDENTITY, DAV1D_PIXEL_LAYOUT_I400, DAV1D_PIXEL_LAYOUT_I420,
    DAV1D_PIXEL_LAYOUT_I422,
};
use rav1d::include::dav1d::picture::Dav1dPicture;
use rav1d::src::lib::{
    dav1d_close, dav1d_data_create, dav1d_data_unref, dav1d_default_settings, dav1d_get_picture, dav1d_open,
    dav1d_picture_unref, dav1d_send_data,
};

use crate::decode::{BG, Out};

#[cfg(target_os = "macos")]
const EAGAIN: i32 = 35;
#[cfg(not(target_os = "macos"))]
const EAGAIN: i32 = 11;

pub fn decode(data: &[u8]) -> Result<Out, String> {
    let avif = avif_parse::read_avif(&mut Cursor::new(data)).map_err(|e| format!("avif: {e}"))?;
    let color = Pic::decode(&avif.primary_item)?;
    let alpha = match &avif.alpha_item {
        Some(a) => Some(Pic::decode(a)?),
        None => None,
    };
    let (w, h) = (color.w(), color.h());
    let px = to_rgb(&color, alpha.as_ref(), avif.premultiplied_alpha);
    Ok((w as u32, h as u32, px, "AVIF".into()))
}

/// 디코딩된 AV1 프레임 (drop 시 참조 해제)
struct Pic(Dav1dPicture);

impl Drop for Pic {
    fn drop(&mut self) {
        // SAFETY: dav1d_get_picture가 채운 유효한 picture
        unsafe { dav1d_picture_unref(NonNull::new(&mut self.0)) };
    }
}

impl Pic {
    fn decode(obu: &[u8]) -> Result<Pic, String> {
        // SAFETY: dav1d C API 사용 규약을 따름 (설정 초기화 → open → send/get → unref/close)
        unsafe {
            let mut s = MaybeUninit::<Dav1dSettings>::uninit();
            dav1d_default_settings(NonNull::new(s.as_mut_ptr()).unwrap());
            let mut s = s.assume_init();
            s.n_threads = 1; // 메모리 절약: 정지 이미지는 단일 스레드로 충분
            s.max_frame_delay = 1;
            s.frame_size_limit = crate::decode::MAX_PIXELS as u32;
            let mut ctx: Option<Dav1dContext> = None;
            if dav1d_open(NonNull::new(&mut ctx), NonNull::new(&mut s)).0 != 0 {
                return Err("av1: open failed".into());
            }
            let mut data = Dav1dData::default();
            let p = dav1d_data_create(NonNull::new(&mut data), obu.len());
            if p.is_null() {
                dav1d_close(NonNull::new(&mut ctx));
                return Err("av1: alloc failed".into());
            }
            std::ptr::copy_nonoverlapping(obu.as_ptr(), p, obu.len());

            let mut pic = Dav1dPicture::default();
            let mut result = Err("av1: no picture".to_string());
            for _ in 0..64 {
                if data.sz > 0 {
                    let r = dav1d_send_data(ctx, NonNull::new(&mut data)).0;
                    if r < 0 && r != -EAGAIN {
                        result = Err(format!("av1: send_data {r}"));
                        break;
                    }
                }
                let r = dav1d_get_picture(ctx, NonNull::new(&mut pic)).0;
                if r == 0 {
                    result = Ok(Pic(pic));
                    break;
                }
                if r != -EAGAIN {
                    result = Err(format!("av1: get_picture {r}"));
                    break;
                }
            }
            if data.sz > 0 {
                dav1d_data_unref(NonNull::new(&mut data));
            }
            dav1d_close(NonNull::new(&mut ctx));
            result
        }
    }

    fn w(&self) -> usize {
        self.0.p.w as usize
    }
    fn h(&self) -> usize {
        self.0.p.h as usize
    }
    fn hbd(&self) -> bool {
        self.0.p.bpc > 8
    }

    /// plane(0=Y,1=U,2=V)의 한 행 (len: 그 plane의 실제 폭)
    fn row(&self, plane: usize, y: usize, len: usize) -> Row<'_> {
        let stride = self.0.stride[(plane > 0) as usize];
        let base = self.0.data[plane].map(|p| p.as_ptr() as *const u8).unwrap_or(std::ptr::null());
        // SAFETY: dav1d가 보장하는 plane 크기 범위 내 접근 (호출부에서 y/x 범위 제한)
        unsafe {
            let p = base.offset(stride * y as isize);
            if self.hbd() {
                Row::U16(std::slice::from_raw_parts(p as *const u16, len))
            } else {
                Row::U8(std::slice::from_raw_parts(p, len))
            }
        }
    }
}

enum Row<'a> {
    U8(&'a [u8]),
    U16(&'a [u16]),
}

impl Row<'_> {
    #[inline]
    fn get(&self, x: usize) -> f32 {
        match self {
            Row::U8(r) => r[x] as f32,
            Row::U16(r) => r[x] as f32,
        }
    }
}

fn to_rgb(c: &Pic, alpha: Option<&Pic>, premul: bool) -> Vec<u32> {
    let (w, h) = (c.w(), c.h());
    let max = ((1u32 << c.0.p.bpc) - 1) as f32;
    // SAFETY: seq_hdr는 picture가 살아있는 동안 유효
    let (mtrx, full) = c
        .0
        .seq_hdr
        .map(|s| unsafe { (s.as_ref().mtrx, s.as_ref().color_range != 0) })
        .unwrap_or((2, true));
    let layout = c.0.p.layout;
    let (sx, sy) = match layout {
        l if l == DAV1D_PIXEL_LAYOUT_I420 => (1, 1),
        l if l == DAV1D_PIXEL_LAYOUT_I422 => (1, 0),
        _ => (0, 0),
    };
    let mono = layout == DAV1D_PIXEL_LAYOUT_I400;
    let cw = (w + sx) >> sx;
    let (kr, kb) = match mtrx {
        m if m == DAV1D_MC_BT709 => (0.2126, 0.0722),
        m if m == DAV1D_MC_BT2020_NCL => (0.2627, 0.0593),
        _ => (0.299, 0.114), // BT.601 (미지정 포함)
    };
    let identity = mtrx == DAV1D_MC_IDENTITY;
    let kg = 1.0 - kr - kb;
    // 정규화 (limited range: Y 16~235, C 16~240 @8bit)
    let (yoff, yscale, cscale) = if full {
        (0.0, 1.0 / max, 1.0 / max)
    } else {
        let s = max / 255.0;
        (16.0 * s, 1.0 / (219.0 * s), 1.0 / (224.0 * s))
    };
    let half = (max + 1.0) / 2.0;
    let amax = alpha.map(|a| ((1u32 << a.0.p.bpc) - 1) as f32).unwrap_or(1.0);
    let afull = alpha
        .and_then(|a| a.0.seq_hdr.map(|s| unsafe { s.as_ref().color_range != 0 }))
        .unwrap_or(true);

    let mut out = Vec::with_capacity(w * h);
    for y in 0..h {
        let yr = c.row(0, y, w);
        let (ur, vr) = if mono {
            (None, None)
        } else {
            (Some(c.row(1, y >> sy, cw)), Some(c.row(2, y >> sy, cw)))
        };
        let ar = alpha.filter(|a| y < a.h()).map(|a| a.row(0, y, a.w()));
        for x in 0..w {
            let yv = ((yr.get(x) - yoff) * yscale).clamp(0.0, 1.0);
            let (r, g, b) = match (&ur, &vr) {
                (Some(u), Some(v)) => {
                    let (cu, cv) = (u.get(x >> sx), v.get(x >> sx));
                    if identity {
                        // GBR: Y=G, U=B, V=R
                        (cv / max, yv, cu / max)
                    } else {
                        let pb = (cu - half) * cscale;
                        let pr = (cv - half) * cscale;
                        let r = yv + 2.0 * (1.0 - kr) * pr;
                        let b = yv + 2.0 * (1.0 - kb) * pb;
                        let g = (yv - kr * r - kb * b) / kg;
                        (r, g, b)
                    }
                }
                _ => (yv, yv, yv),
            };
            let mut a = match &ar {
                Some(row) if x < alpha.unwrap().w() => {
                    let v = row.get(x);
                    if afull { v / amax } else { ((v - 16.0 * amax / 255.0) / (219.0 * amax / 255.0)).clamp(0.0, 1.0) }
                }
                _ => 1.0,
            };
            a = a.clamp(0.0, 1.0);
            let ch = |v: f32, sh: u32| {
                let v = v.clamp(0.0, 1.0);
                let bg = ((BG >> sh) & 0xFF) as f32 / 255.0;
                let c = if premul { v + bg * (1.0 - a) } else { v * a + bg * (1.0 - a) };
                ((c * 255.0 + 0.5) as u32).min(255) << sh
            };
            out.push(ch(r, 16) | ch(g, 8) | ch(b, 0));
        }
    }
    out
}
