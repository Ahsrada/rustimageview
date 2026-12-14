use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

const LB: u32 = 10;
const PAD: usize = 512;
const CHUNK: usize = 64 << 10;
const MARKS: usize = 1024;

#[derive(Clone)]
struct Huff {
    lut: Vec<u16>,
    skip: Vec<u16>,
    maxcode: [u32; 17],
    valoff: [i32; 17],
    vals: [u8; 256],
}

impl Huff {
    fn new(counts: &[u8], vals: &[u8]) -> Option<Huff> {
        let mut h = Huff { lut: vec![0; 1 << LB], skip: vec![0; 1 << LB], maxcode: [0; 17], valoff: [0; 17], vals: [0; 256] };
        h.vals[..vals.len()].copy_from_slice(vals);
        let (mut code, mut k) = (0u32, 0usize);
        for l in 1..=16u32 {
            h.valoff[l as usize] = k as i32 - code as i32;
            for _ in 0..counts[l as usize - 1] {
                if code >= 1 << l {
                    return None;
                }
                if l <= LB {
                    let shift = LB - l;
                    let rs = *vals.get(k)?;
                    let skip = ac_skip(l, rs).unwrap_or(0);
                    for j in 0..1u32 << shift {
                        h.lut[((code << shift) | j) as usize] = ((l << 8) | rs as u32) as u16;
                        h.skip[((code << shift) | j) as usize] = skip;
                    }
                }
                code += 1;
                k += 1;
            }
            h.maxcode[l as usize] = code;
            code <<= 1;
        }
        Some(h)
    }

    #[inline(always)]
    fn decode(&self, bits: u32) -> Option<(u32, u8)> {
        let e = self.lut[(bits >> (32 - LB)) as usize];
        if e != 0 {
            return Some(((e >> 8) as u32, e as u8));
        }
        for l in LB + 1..=16 {
            let c = bits >> (32 - l);
            if c < self.maxcode[l as usize] {
                return Some((l, self.vals[(c as i32 + self.valoff[l as usize]) as usize]));
            }
        }
        None
    }
}

fn ac_skip(len: u32, rs: u8) -> Option<u16> {
    let adv = match (rs >> 4, rs & 15) {
        (0, 0) => 128,
        (15, 0) => 16,
        (_, 0) => return None,
        (r, _) => r as u32 + 1,
    };
    Some(((adv << 8) | (len + (rs & 15) as u32)) as u16)
}

struct Comp {
    id: u8,
    h: usize,
    v: usize,
    q0: i32,
    dc: usize,
    ac: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct State {
    bit: u64,
    phase: u32,
}

impl State {
    fn key(self) -> u64 {
        self.bit << 8 | self.phase as u64
    }
}

struct Scan<'a> {
    buf: &'a [u8],
    phases: Vec<(Huff, Huff)>,
}

#[derive(Default)]
struct Run {
    diffs: Vec<i16>,
    marks: Vec<u64>,
}

impl Scan<'_> {
    fn run(&self, mut st: State, end: u64, limit: usize, out: &mut Run, stop: &[u64]) -> Result<(State, Option<usize>), State> {
        let bpm = self.phases.len() as u32;
        let (mut acc, mut avail) = (0u64, 0u32);
        let mut j = 0;
        while st.bit < end && out.diffs.len() < limit {
            let key = st.key();
            while j < stop.len() && stop[j] < key {
                j += 1;
            }
            if j < stop.len() && stop[j] == key {
                return Ok((st, Some(j)));
            }
            if out.marks.len() < MARKS {
                out.marks.push(key);
            }
            let (dc, ac) = &self.phases[st.phase as usize];
            if avail < 32 {
                (acc, avail) = self.load(st.bit);
            }
            let Some((len, s)) = dc.decode((acc >> 32) as u32) else { return Err(st) };
            let s = s as u32;
            if s > 11 {
                return Err(st);
            }
            let diff = if s == 0 {
                0
            } else {
                let v = ((acc << len) >> (64 - s)) as i32;
                if v < 1 << (s - 1) { v - (1 << s) + 1 } else { v }
            };
            let n = len + s;
            acc <<= n;
            avail -= n;
            st.bit += n as u64;
            out.diffs.push(diff as i16);
            let mut k = 1;
            loop {
                if avail < 32 {
                    (acc, avail) = self.load(st.bit);
                }
                let e = ac.skip[(acc >> (64 - LB)) as usize] as u32;
                let e = if e != 0 {
                    e
                } else {
                    let Some((len, rs)) = ac.decode((acc >> 32) as u32) else { return Err(st) };
                    let Some(e) = ac_skip(len, rs) else { return Err(st) };
                    e as u32
                };
                let n = e & 0xFF;
                acc <<= n;
                avail -= n;
                st.bit += n as u64;
                k += e >> 8;
                if k >= 64 {
                    break;
                }
            }
            if k > 64 && k < 128 {
                return Err(st);
            }
            st.phase += 1;
            if st.phase == bpm {
                st.phase = 0;
            }
        }
        Ok((st, None))
    }

    #[inline(always)]
    fn load(&self, bit: u64) -> (u64, u32) {
        let i = (bit >> 3) as usize;
        let v = u64::from_be_bytes(self.buf[i..i + 8].try_into().unwrap());
        (v << (bit & 7), 64 - (bit & 7) as u32)
    }
}

struct Piece {
    start: State,
    end: Result<State, State>,
    run: Run,
}

pub fn decode_eighth(d: &[u8]) -> Option<(u32, u32, Vec<u8>, bool)> {
    let mut q = [0i32; 4];
    let mut dcs: [Option<Huff>; 4] = Default::default();
    let mut acs: [Option<Huff>; 4] = Default::default();
    let (mut comps, mut w, mut h, mut ri, mut adobe) = (Vec::<Comp>::new(), 0usize, 0usize, 0usize, false);
    let mut i = 2;
    let (scan_order, data_start) = loop {
        while d.get(i..i + 2)? == [0xFF, 0xFF] {
            i += 1;
        }
        let (&0xFF, &m) = (d.get(i)?, d.get(i + 1)?) else { return None };
        let len = u16::from_be_bytes([*d.get(i + 2)?, *d.get(i + 3)?]) as usize;
        let seg = d.get(i + 4..(i + 2 + len).max(i + 4))?;
        match m {
            0xDB => {
                let mut s = seg;
                while !s.is_empty() {
                    let (p, t) = (s[0] >> 4, (s[0] & 15) as usize);
                    let n = if p == 0 { 65 } else { 129 };
                    let v = if p == 0 { *s.get(1)? as i32 } else { u16::from_be_bytes([*s.get(1)?, *s.get(2)?]) as i32 };
                    *q.get_mut(t)? = v;
                    s = s.get(n..)?;
                }
            }
            0xC4 => {
                let mut s = seg;
                while !s.is_empty() {
                    let (c, t) = (s[0] >> 4, (s[0] & 15) as usize);
                    let counts = s.get(1..17)?;
                    let n: usize = counts.iter().map(|&c| c as usize).sum();
                    if n > 256 {
                        return None;
                    }
                    let hf = Huff::new(counts, s.get(17..17 + n)?)?;
                    *(if c == 0 { dcs.get_mut(t)? } else { acs.get_mut(t)? }) = Some(hf);
                    s = &s[17 + n..];
                }
            }
            0xC0 | 0xC1 if seg.len() >= 6 && seg[0] == 8 => {
                h = u16::from_be_bytes([seg[1], seg[2]]) as usize;
                w = u16::from_be_bytes([seg[3], seg[4]]) as usize;
                for c in seg.get(6..6 + 3 * seg[5] as usize)?.chunks(3) {
                    let (hs, vs) = ((c[1] >> 4) as usize, (c[1] & 15) as usize);
                    if !(1..=4).contains(&hs) || !(1..=4).contains(&vs) || c[2] > 3 {
                        return None;
                    }
                    comps.push(Comp { id: c[0], h: hs, v: vs, q0: c[2] as i32, dc: 0, ac: 0 });
                }
            }
            0xC0..=0xCF if !matches!(m, 0xC4 | 0xC8 | 0xCC) => return None,
            0xDD => ri = u16::from_be_bytes([*seg.first()?, *seg.get(1)?]) as usize,
            0xEE if seg.starts_with(b"Adobe") => adobe = true,
            0xDA => {
                let n = *seg.first()? as usize;
                let mut order = Vec::new();
                for s in seg.get(1..1 + 2 * n)?.chunks(2) {
                    let ci = comps.iter().position(|c| c.id == s[0])?;
                    comps[ci].dc = (s[1] >> 4) as usize;
                    comps[ci].ac = (s[1] & 15) as usize;
                    order.push(ci);
                }
                if n != comps.len() || !matches!(n, 1 | 3) || w == 0 || h == 0 || (w * h) as u64 > crate::decode::MAX_PIXELS {
                    return None;
                }
                break (order, i + 2 + len);
            }
            0xD0..=0xD9 | 0x01 => return None,
            _ if len < 2 => return None,
            _ => {}
        }
        i += 2 + len;
    };
    if comps.len() == 3 {
        let ids = (comps[0].id, comps[1].id, comps[2].id);
        if ids != (1, 2, 3) && (adobe || matches!(ids, (82, 71, 66) | (114, 103, 98) | (1, 34, 35))) {
            return None;
        }
    }
    for c in &mut comps {
        c.q0 = q[c.q0 as usize];
        if c.q0 == 0 {
            return None;
        }
    }
    if comps.len() == 1 {
        comps[0].h = 1;
        comps[0].v = 1;
    }
    let hmax = comps.iter().map(|c| c.h).max()?;
    let vmax = comps.iter().map(|c| c.v).max()?;
    let (mcux, mcuy) = (w.div_ceil(8 * hmax), h.div_ceil(8 * vmax));
    let mut phase_comp = Vec::new();
    let mut phases = Vec::new();
    for &ci in &scan_order {
        let c = &comps[ci];
        for _ in 0..c.h * c.v {
            phase_comp.push(ci);
            phases.push((dcs.get(c.dc)?.clone()?, acs.get(c.ac)?.clone()?));
        }
    }
    let bpm = phases.len();
    let total = mcux * mcuy * bpm;
    let (buf, rst) = unstuff(&d[data_start..]);
    let scan = Scan { buf: &buf, phases };
    let end_bits = ((buf.len() - PAD) * 8) as u64;
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8);
    let origin = State { bit: 0, phase: 0 };
    let seg_blocks = if ri > 0 { ri * bpm } else { usize::MAX };
    let mut pieces: Vec<Mutex<Piece>>;
    if ri > 0 {
        let segs = total.div_ceil(seg_blocks);
        if rst.len() + 1 < segs {
            return None;
        }
        let per = segs.div_ceil((end_bits as usize / 8).div_ceil(CHUNK).max(1));
        pieces = (0..segs.div_ceil(per))
            .map(|_| Mutex::new(Piece { start: origin, end: Ok(origin), run: Run::default() }))
            .collect();
        let next = AtomicUsize::new(0);
        let ok = std::thread::scope(|sc| {
            let hs: Vec<_> = (0..threads)
                .map(|_| {
                    sc.spawn(|| loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(p) = pieces.get(i) else { return true };
                        let mut p = p.lock().unwrap();
                        for g in i * per..((i + 1) * per).min(segs) {
                            let start = if g == 0 { 0 } else { rst[g - 1] as u64 * 8 };
                            let lim = p.run.diffs.len() + seg_blocks.min(total - g * seg_blocks);
                            p.run.marks.clear();
                            if scan.run(State { bit: start, phase: 0 }, end_bits, lim, &mut p.run, &[]).is_err() || p.run.diffs.len() != lim {
                                return false;
                            }
                        }
                    })
                })
                .collect();
            hs.into_iter().all(|h| h.join().unwrap())
        });
        if !ok {
            return None;
        }
    } else {
        let n = (end_bits as usize / 8).div_ceil(CHUNK).max(1);
        pieces = (0..n)
            .map(|i| {
                let start = State { bit: (i * CHUNK * 8) as u64, phase: 0 };
                Mutex::new(Piece { start, end: Err(start), run: Run::default() })
            })
            .collect();
        let bound = |i: usize| if i + 1 == n { end_bits } else { (((i + 1) * CHUNK * 8) as u64).min(end_bits) };
        let mut todo: Vec<usize> = (0..n).collect();
        let mut good = 0;
        loop {
            let next = AtomicUsize::new(0);
            std::thread::scope(|sc| {
                for _ in 0..threads.min(todo.len()) {
                    sc.spawn(|| loop {
                        let Some(&i) = todo.get(next.fetch_add(1, Ordering::Relaxed)) else { break };
                        let mut p = pieces[i].lock().unwrap();
                        let old = std::mem::take(&mut p.run);
                        let mut new = Run::default();
                        let r = scan.run(p.start, bound(i), usize::MAX, &mut new, &old.marks);
                        p.end = match r {
                            Ok((_, Some(at))) => {
                                new.diffs.extend_from_slice(&old.diffs[at..]);
                                new.marks.extend_from_slice(&old.marks[at..]);
                                new.marks.truncate(MARKS);
                                p.end
                            }
                            Ok((e, None)) => Ok(e),
                            Err(e) => Err(e),
                        };
                        p.run = new;
                    });
                }
            });
            let end_of = |p: &mut Vec<Mutex<Piece>>, i: usize| if i == 0 { Ok(origin) } else { p[i - 1].get_mut().unwrap().end };
            while good < n {
                let Ok(ts) = end_of(&mut pieces, good) else { return None };
                if pieces[good].get_mut().unwrap().start != ts {
                    break;
                }
                good += 1;
            }
            if good == n {
                break;
            }
            todo.clear();
            for i in good..n {
                if let Ok(e) = end_of(&mut pieces, i) {
                    let p = pieces[i].get_mut().unwrap();
                    if p.start != e {
                        p.start = e;
                        todo.push(i);
                    }
                }
            }
        }
    }
    drop(buf);

    let (bw, bh) = (w.div_ceil(8), h.div_ceil(8));
    let mut planes: Vec<(usize, Vec<u8>)> = comps.iter().map(|c| (mcux * c.h, vec![0u8; mcux * c.h * mcuy * c.v])).collect();
    let place: Vec<(usize, usize, usize, i32)> = phase_comp
        .iter()
        .enumerate()
        .map(|(p, &ci)| {
            let c = &comps[ci];
            let j = phase_comp[..p].iter().filter(|&&x| x == ci).count();
            (ci, j % c.h + (j / c.h) * mcux * c.h, c.h, c.q0)
        })
        .collect();
    let mut all = Vec::with_capacity(total);
    for p in pieces {
        let d = p.into_inner().unwrap().run.diffs;
        all.extend_from_slice(&d[..d.len().min(total - all.len())]);
    }
    if all.len() < total {
        return None;
    }
    let mut pred = [0i16; 4];
    let mut left = 0;
    let mut base = vec![0usize; comps.len()];
    for (m, mcu) in all.chunks_exact(bpm).enumerate() {
        if m % mcux == 0 {
            for (ci, c) in comps.iter().enumerate() {
                base[ci] = (m / mcux) * mcux * c.h * c.v;
            }
        }
        if ri > 0 {
            if left == 0 {
                pred = [0; 4];
                left = ri;
            }
            left -= 1;
        }
        for (&d, &(ci, off, _, q0)) in mcu.iter().zip(&place) {
            pred[ci] = pred[ci].wrapping_add(d);
            planes[ci].1[base[ci] + off] = ((pred[ci] as i32 * q0 + 1024) / 8).clamp(0, 255) as u8;
        }
        for (ci, c) in comps.iter().enumerate() {
            base[ci] += c.h;
        }
    }
    drop(all);
    if comps.len() == 1 {
        let (pw, plane) = &planes[0];
        let out = (0..bh).flat_map(|y| plane[y * pw..y * pw + bw].iter().copied()).collect();
        return Some((bw as u32, bh as u32, out, false));
    }
    let xmap: Vec<Vec<usize>> = comps.iter().map(|c| (0..bw).map(|x| x * c.h / hmax).collect()).collect();
    let mut out = vec![0u8; bw * bh * 3];
    let band = bh.div_ceil(threads) * bw * 3;
    std::thread::scope(|sc| {
        for (t, chunk) in out.chunks_mut(band).enumerate() {
            let (planes, comps, xmap) = (&planes, &comps, &xmap);
            sc.spawn(move || {
                for (dy, orow) in chunk.chunks_exact_mut(bw * 3).enumerate() {
                    let y = t * (band / (bw * 3)) + dy;
                    let row = |k: usize| {
                        let (pw, ref plane) = planes[k];
                        let r = y * comps[k].v / vmax;
                        &plane[r * pw..(r + 1) * pw]
                    };
                    let (r0, r1, r2) = (row(0), row(1), row(2));
                    for (x, o) in orow.chunks_exact_mut(3).enumerate() {
                        let yy = r0[xmap[0][x]] as i32 * 4096 + 2048;
                        let (cb, cr) = (r1[xmap[1][x]] as i32 - 128, r2[xmap[2][x]] as i32 - 128);
                        let f = |v: i32| (v >> 12).clamp(0, 255) as u8;
                        o[0] = f(yy + 5743 * cr);
                        o[1] = f(yy - 1410 * cb - 2925 * cr);
                        o[2] = f(yy + 7258 * cb);
                    }
                }
            });
        }
    });
    Some((bw as u32, bh as u32, out, true))
}

fn unstuff(s: &[u8]) -> (Vec<u8>, Vec<u32>) {
    let mut out = Vec::with_capacity(s.len() + PAD);
    let mut rst = Vec::new();
    let mut i = 0;
    loop {
        let mut j = i;
        while j + 8 <= s.len() {
            let w = !u64::from_ne_bytes(s[j..j + 8].try_into().unwrap());
            if w.wrapping_sub(0x0101_0101_0101_0101) & !w & 0x8080_8080_8080_8080 != 0 {
                break;
            }
            j += 8;
        }
        let Some(p) = s[j..].iter().position(|&b| b == 0xFF) else {
            out.extend_from_slice(&s[i..]);
            break;
        };
        out.extend_from_slice(&s[i..j + p]);
        i = j + p;
        match s.get(i + 1) {
            Some(0) => {
                out.push(0xFF);
                i += 2;
            }
            Some(0xD0..=0xD7) => {
                rst.push(out.len() as u32);
                i += 2;
            }
            Some(0xFF) => i += 1,
            _ => break,
        }
    }
    out.resize(out.len() + PAD, 0);
    (out, rst)
}

#[cfg(test)]
mod tests {
    use image::{ExtendedColorType, ImageEncoder, codecs::jpeg::JpegEncoder};

    fn encode(w: u32, h: u32, color: ExtendedColorType) -> Vec<u8> {
        let ch = if color == ExtendedColorType::L8 { 1 } else { 3 };
        let raw: Vec<u8> = (0..w * h * ch)
            .map(|i| {
                let (p, c) = (i / ch, i % ch);
                let (x, y) = (p % w, p / w);
                ((x * 7 + y * 3 + c * 50) ^ (x * y).wrapping_mul(2654435761) >> 27) as u8
            })
            .collect();
        let mut out = Vec::new();
        JpegEncoder::new_with_quality(&mut out, 92).write_image(&raw, w, h, color).unwrap();
        out
    }

    fn reference(data: &[u8]) -> (u16, u16, Vec<u8>) {
        let mut d = jpeg_decoder::Decoder::new(data);
        d.read_info().unwrap();
        let i = d.info().unwrap();
        let s = d.scale(i.width.div_ceil(8), i.height.div_ceil(8)).unwrap();
        (s.0, s.1, d.decode().unwrap())
    }

    #[test]
    fn eighth_matches_reference_across_pieces_and_survives_corruption() {
        for (color, tol) in [(ExtendedColorType::L8, 0), (ExtendedColorType::Rgb8, 12)] {
            let jpeg = encode(2501, 1203, color);
            assert!(jpeg.len() > 4 * super::CHUNK);
            let (w, h, want) = reference(&jpeg);
            let (fw, fh, got, rgb) = super::decode_eighth(&jpeg).unwrap();
            assert_eq!((fw, fh, rgb), (w as u32, h as u32, color != ExtendedColorType::L8));
            assert_eq!(got.len(), want.len());
            let worst = got.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            assert!(worst <= tol, "{color:?} differs by {worst}");
            for n in (0..jpeg.len()).step_by(jpeg.len() / 97) {
                let _ = super::decode_eighth(&jpeg[..n]);
                let mut bad = jpeg.clone();
                bad[n] ^= 0x5A;
                let _ = super::decode_eighth(&bad);
            }
        }
    }
}
