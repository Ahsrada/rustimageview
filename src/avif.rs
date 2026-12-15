use std::io::Cursor;
use std::mem::MaybeUninit;
use std::ptr::NonNull;
use std::thread;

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

const EAGAIN: i32 = 11;

pub fn decode(data: &[u8]) -> Result<Out, String> {
    let avif = avif_parse::read_avif(&mut Cursor::new(data)).map_err(|e| format!("avif: {e}"))?;
    let threads = thread::available_parallelism().map_or(1, |n| n.get().min(4));
    let color = Pic::decode(&avif.primary_item, threads)?;
    let alpha = match &avif.alpha_item {
        Some(a) => Some(Pic::decode(a, threads)?),
        None => None,
    };
    let (w, h) = (color.w(), color.h());
    let px = to_rgb(&color, alpha.as_ref(), avif.premultiplied_alpha, threads);
    Ok((w as u32, h as u32, px, "AVIF".into()))
}

struct Pic(Dav1dPicture);

impl Drop for Pic {
    fn drop(&mut self) {
        // SAFETY: dav1d_get_picture가 채운 유효한 picture
        unsafe { dav1d_picture_unref(NonNull::new(&mut self.0)) };
    }
}

impl Pic {
    fn decode(obu: &[u8], threads: usize) -> Result<Pic, String> {
        // SAFETY: dav1d C API 사용 규약을 따름 (설정 초기화 → open → send/get → unref/close)
        unsafe {
            let mut s = MaybeUninit::<Dav1dSettings>::uninit();
            dav1d_default_settings(NonNull::new(s.as_mut_ptr()).unwrap());
            let mut s = s.assume_init();
            s.n_threads = threads as i32;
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

    fn row(&self, plane: usize, y: usize, len: usize) -> Samples<'_> {
        let stride = self.0.stride[(plane > 0) as usize];
        let base = self.0.data[plane].map(|p| p.as_ptr() as *const u8).unwrap_or(std::ptr::null());
        // SAFETY: dav1d가 보장하는 plane 크기 범위 내 접근 (호출부에서 y/x 범위 제한)
        unsafe {
            let p = base.offset(stride * y as isize);
            if self.hbd() {
                Samples::U16(std::slice::from_raw_parts(p as *const u16, len))
            } else {
                Samples::U8(std::slice::from_raw_parts(p, len))
            }
        }
    }

    fn planes420(&self) -> [Samples<'_>; 3] {
        let (w, h) = (self.w(), self.h());
        std::array::from_fn(|plane| {
            let (width, height) = if plane == 0 { (w, h) } else { (w.div_ceil(2), h.div_ceil(2)) };
            let stride = self.0.stride[usize::from(plane > 0)] as usize;
            let base = self.0.data[plane].unwrap();
            // SAFETY: The default rav1d allocator provides positive strides and
            // initialized padding. The borrowed span ends at the final visible
            // sample, and the picture stays alive until the workers finish.
            unsafe {
                if self.hbd() {
                    let len = (height - 1) * (stride / 2) + width;
                    Samples::U16(std::slice::from_raw_parts(base.as_ptr().cast(), len))
                } else {
                    let len = (height - 1) * stride + width;
                    Samples::U8(std::slice::from_raw_parts(base.as_ptr().cast(), len))
                }
            }
        })
    }
}

enum Samples<'a> {
    U8(&'a [u8]),
    U16(&'a [u16]),
}

impl Samples<'_> {
    #[inline]
    fn get(&self, x: usize) -> f32 {
        match self {
            Samples::U8(r) => r[x] as f32,
            Samples::U16(r) => r[x] as f32,
        }
    }
}

fn to_rgb(c: &Pic, alpha: Option<&Pic>, premul: bool, threads: usize) -> Vec<u32> {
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
        _ => (0.299, 0.114),
    };
    let identity = mtrx == DAV1D_MC_IDENTITY;
    let kg = 1.0 - kr - kb;
    let (yoff, yscale, cscale) = if full {
        (0.0, 1.0 / max, 1.0 / max)
    } else {
        let s = max / 255.0;
        (16.0 * s, 1.0 / (219.0 * s), 1.0 / (224.0 * s))
    };
    let half = (max + 1.0) / 2.0;
    if layout == DAV1D_PIXEL_LAYOUT_I420 && !identity && alpha.is_none() {
        let chroma = |u: f32, v: f32| {
            let pb = (u - half) * cscale;
            let pr = (v - half) * cscale;
            (2.0 * (1.0 - kr) * pr, 2.0 * (1.0 - kb) * pb)
        };
        let pack = |luma: f32, (dr, db): (f32, f32)| {
            let yv = ((luma - yoff) * yscale).clamp(0.0, 1.0);
            let r = yv + dr;
            let b = yv + db;
            let g = (yv - kr * r - kb * b) / kg;
            let ch = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
            ch(r) << 16 | ch(g) << 8 | ch(b)
        };
        return match c.planes420() {
            [Samples::U8(y), Samples::U8(u), Samples::U8(v)] => rgb420(c, [y, u, v], threads, chroma, pack),
            [Samples::U16(y), Samples::U16(u), Samples::U16(v)] => rgb420(c, [y, u, v], threads, chroma, pack),
            _ => unreachable!("rav1d uses the same sample type for every plane"),
        };
    }
    let amax = alpha.map(|a| ((1u32 << a.0.p.bpc) - 1) as f32).unwrap_or(1.0);
    let afull = alpha
        .and_then(|a| {
            // SAFETY: seq_hdr는 alpha picture가 살아있는 동안 유효
            a.0.seq_hdr.map(|s| unsafe { s.as_ref().color_range != 0 })
        })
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

fn rgb420<P: Copy + Into<f32> + Sync>(
    c: &Pic,
    [ys, us, vs]: [&[P]; 3],
    threads: usize,
    chroma: impl Fn(f32, f32) -> (f32, f32) + Sync,
    pack: impl Fn(f32, (f32, f32)) -> u32 + Sync,
) -> Vec<u32> {
    let (w, h) = (c.w(), c.h());
    let cw = w.div_ceil(2);
    let [y_stride, uv_stride] = c.0.stride.map(|s| s as usize / std::mem::size_of::<P>());
    let render = |first_y: usize, output: &mut [u32]| {
        for (pair, out) in output.chunks_mut(2 * w).enumerate() {
            let y = first_y + pair * 2;
            let (out0, out1) = out.split_at_mut(w);
            let in0 = &ys[y * y_stride..][..w];
            let in1 = if out1.is_empty() { &[] } else { &ys[(y + 1) * y_stride..][..w] };
            let uv = (y / 2) * uv_stride;
            let u = &us[uv..][..cw];
            let v = &vs[uv..][..cw];
            let mut row1 = out1.chunks_mut(2).zip(in1.chunks(2));
            for ((out, luma), (&u, &v)) in out0.chunks_mut(2).zip(in0.chunks(2)).zip(u.iter().zip(v)) {
                let delta = chroma(u.into(), v.into());
                for (pixel, &luma) in out.iter_mut().zip(luma) {
                    *pixel = pack(luma.into(), delta);
                }
                if let Some((out, luma)) = row1.next() {
                    for (pixel, &luma) in out.iter_mut().zip(luma) {
                        *pixel = pack(luma.into(), delta);
                    }
                }
            }
        }
    };
    let mut output = vec![0; w * h];
    if threads > 1 && output.len() >= 1_048_576 && h > 2 {
        let band = h.div_ceil(4) * 2;
        let (first, second) = output.split_at_mut(w * band);
        thread::scope(|scope| {
            scope.spawn(|| render(band, second));
            render(0, first);
        });
    } else {
        render(0, &mut output);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUAD_420: &[u8] = include_bytes!("../tests/fixtures/quad-420.avif");
    const ALPHA_STEPS: &[u8] = include_bytes!("../tests/fixtures/alpha-steps.avif");

    #[test]
    fn decodes_420_fast_path_and_matches_single_thread() {
        let avif = avif_parse::read_avif(&mut Cursor::new(QUAD_420)).unwrap();
        let pic = Pic::decode(&avif.primary_item, 2).unwrap();
        assert_eq!((pic.w(), pic.h()), (1024, 1024));
        let single = to_rgb(&pic, None, false, 1);
        let multi = to_rgb(&pic, None, false, 2);
        assert_eq!(single, multi);

        let (w, h, px, fmt) = decode(QUAD_420).unwrap();
        assert_eq!((w, h, fmt.as_str()), (1024, 1024, "AVIF"));
        assert_eq!(px, multi);

        let expected = [(256, 256, [220u8, 30, 30]), (768, 256, [30, 200, 40]), (256, 768, [40, 60, 210]), (768, 768, [230, 220, 50])];
        for (x, y, want) in expected {
            let p = px[y * 1024 + x];
            let got = [((p >> 16) & 0xFF) as u8, ((p >> 8) & 0xFF) as u8, (p & 0xFF) as u8];
            assert!(got.iter().zip(&want).all(|(a, b)| a.abs_diff(*b) <= 15), "at ({x},{y}): {got:?} vs {want:?}");
        }
    }

    #[test]
    fn decodes_alpha_and_rejects_truncated_avif() {
        let (w, h, px, fmt) = decode(ALPHA_STEPS).unwrap();
        assert_eq!((w, h, fmt.as_str()), (16, 16, "AVIF"));
        assert_eq!(px[2 * 16 + 2], BG);
        let mid = px[2 * 16 + 12];
        assert_ne!(mid, BG);
        assert!(((mid >> 16) & 0xFF) > 80 && ((mid >> 16) & 0xFF) < 150);
        let solid = px[12 * 16 + 8];
        assert!(((solid >> 8) & 0xFF) > 170);
        assert!(decode(&ALPHA_STEPS[..16]).is_err());
    }
}
