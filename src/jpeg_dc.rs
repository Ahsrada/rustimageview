use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

const LB: u32 = 10;
const PAD: usize = 512;
const OVERLAP: usize = 512;
const CHUNK: usize = 64 << 10;
const MAX_CHUNK: usize = 256 << 10;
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
    phases: &'a [(Huff, Huff)],
}

#[derive(Default)]
struct Run {
    diffs: Vec<i16>,
    marks: Vec<u64>,
}

impl Scan<'_> {
    fn run(&self, mut st: State, end: u64, limit: usize, out: &mut Run, stop: &[u64], save_marks: bool) -> Result<(State, Option<usize>), State> {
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
            if save_marks && out.marks.len() < MARKS {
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
    eof: bool,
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
    let raw = &d[data_start..];
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8);
    let origin = State { bit: 0, phase: 0 };
    let seg_blocks = if ri > 0 { ri * bpm } else { usize::MAX };
    let mut pieces: Vec<Mutex<Piece>>;
    if ri > 0 {
        let segs = total.div_ceil(seg_blocks);
        let (rst, scan_end) = find_rst(raw, threads);
        if rst.len() + 1 < segs {
            return None;
        }
        let per = segs.div_ceil(raw.len().div_ceil(CHUNK).max(1));
        pieces = (0..segs.div_ceil(per))
            .map(|_| Mutex::new(Piece { start: origin, end: Ok(origin), eof: false, run: Run::default() }))
            .collect();
        let next = AtomicUsize::new(0);
        let ok = std::thread::scope(|sc| {
            let hs: Vec<_> = (0..threads)
                .map(|_| {
                    let phases = &phases;
                    let rst = &rst;
                    let pieces = &pieces;
                    let next = &next;
                    sc.spawn(move || {
                        let mut buf = Vec::new();
                        loop {
                            let i = next.fetch_add(1, Ordering::Relaxed);
                            let Some(p) = pieces.get(i) else { return true };
                            let mut p = p.lock().unwrap();
                            for g in i * per..((i + 1) * per).min(segs) {
                                let seg_start = if g == 0 { 0 } else { rst[g - 1] + 2 };
                                let seg_end = rst.get(g).copied().unwrap_or(scan_end);
                                let (main_len, _) = unstuff_into(&raw[seg_start..seg_end], 0, seg_end - seg_start, 0, &mut buf);
                                let end_bits = (main_len * 8) as u64;
                                let scan = Scan { buf: &buf, phases };
                                let lim = p.run.diffs.len() + seg_blocks.min(total - g * seg_blocks);
                                if scan.run(origin, end_bits, lim, &mut p.run, &[], false).is_err() || p.run.diffs.len() != lim {
                                    return false;
                                }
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
        let chunk = (raw.len() / (threads * 8)).clamp(CHUNK, MAX_CHUNK);
        let ranges = split_raw(raw, chunk);
        let mut n = ranges.len();
        pieces = (0..n)
            .map(|_| Mutex::new(Piece { start: origin, end: Err(origin), eof: false, run: Run::default() }))
            .collect();
        let mut todo: Vec<usize> = (0..n).collect();
        let mut good = 0;
        let mut first_pass = true;
        loop {
            let next = AtomicUsize::new(0);
            std::thread::scope(|sc| {
                for _ in 0..threads.min(todo.len()) {
                    let phases = &phases;
                    let ranges = &ranges;
                    let pieces = &pieces;
                    let todo = &todo;
                    let next = &next;
                    sc.spawn(move || {
                        let mut buf = Vec::new();
                        loop {
                            let Some(&i) = todo.get(next.fetch_add(1, Ordering::Relaxed)) else { break };
                            let mut p = pieces[i].lock().unwrap();
                            let (r0, r1) = ranges[i];
                            let (main_len, eof) = unstuff_into(raw, r0, r1, OVERLAP, &mut buf);
                            p.eof = eof;
                            let end_bits = (main_len * 8) as u64;
                            let scan = Scan { buf: &buf, phases };
                            let old = std::mem::take(&mut p.run);
                            let mut new = Run::default();
                            let r = scan.run(p.start, end_bits, usize::MAX, &mut new, &old.marks, true);
                            p.end = match r {
                                Ok((_, Some(at))) => {
                                    new.diffs.extend_from_slice(&old.diffs[at..]);
                                    new.marks.extend_from_slice(&old.marks[at..]);
                                    new.marks.truncate(MARKS);
                                    p.end
                                }
                                Ok((e, None)) => Ok(State { bit: e.bit - end_bits, phase: e.phase }),
                                Err(e) => Err(e),
                            };
                            p.run = new;
                        }
                    });
                }
            });
            if first_pass {
                first_pass = false;
                if let Some(k) = pieces.iter_mut().position(|p| p.get_mut().unwrap().eof) {
                    n = k + 1;
                    pieces.truncate(n);
                }
            }
            let end_of = |p: &mut Vec<Mutex<Piece>>, i: usize| if i == 0 { Ok(origin) } else { p[i - 1].get_mut().unwrap().end };
            while good < n {
                let Ok(ts) = end_of(&mut pieces, good) else { return None };
                let p = pieces[good].get_mut().unwrap();
                if p.start != ts {
                    break;
                }
                p.run.marks = Vec::new();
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
    let mut pred = [0i16; 4];
    let mut left = 0;
    let mut base = vec![0usize; comps.len()];
    let (mut m, mut ph, mut count) = (0usize, 0usize, 0usize);
    for p in pieces {
        let diffs = p.into_inner().unwrap().run.diffs;
        for d in diffs {
            if count == total {
                break;
            }
            if ph == 0 {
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
            }
            let (ci, off, _, q0) = place[ph];
            pred[ci] = pred[ci].wrapping_add(d);
            planes[ci].1[base[ci] + off] = ((pred[ci] as i32 * q0 + 1024) / 8).clamp(0, 255) as u8;
            ph += 1;
            count += 1;
            if ph == bpm {
                ph = 0;
                m += 1;
                for (ci, c) in comps.iter().enumerate() {
                    base[ci] += c.h;
                }
            }
        }
    }
    if count < total {
        return None;
    }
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

fn split_raw(raw: &[u8], chunk: usize) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut start = 0;
    while start < raw.len() {
        let mut end = (start + chunk).min(raw.len());
        while end < raw.len() && raw[end - 1] == 0xFF {
            end += 1;
        }
        ranges.push((start, end));
        start = end;
    }
    if ranges.is_empty() {
        ranges.push((0, 0));
    }
    ranges
}

fn find_rst(raw: &[u8], threads: usize) -> (Vec<usize>, usize) {
    let chunk = raw.len().div_ceil(threads).max(CHUNK);
    let ranges = split_raw(raw, chunk);
    let parts: Vec<(Vec<usize>, Option<usize>)> = std::thread::scope(|sc| {
        let hs: Vec<_> = ranges
            .iter()
            .map(|&(s0, s1)| {
                sc.spawn(move || {
                    let mut rst = Vec::new();
                    let mut i = s0;
                    while i < s1 {
                        let mut j = i;
                        while j + 8 <= s1 {
                            let w = !u64::from_ne_bytes(raw[j..j + 8].try_into().unwrap());
                            if w.wrapping_sub(0x0101_0101_0101_0101) & !w & 0x8080_8080_8080_8080 != 0 {
                                break;
                            }
                            j += 8;
                        }
                        let Some(p) = raw[j..s1].iter().position(|&b| b == 0xFF) else { break };
                        i = j + p;
                        match raw.get(i + 1) {
                            Some(0) => i += 2,
                            Some(0xD0..=0xD7) => {
                                rst.push(i);
                                i += 2;
                            }
                            Some(0xFF) => i += 1,
                            _ => return (rst, Some(i)),
                        }
                    }
                    (rst, None)
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let mut rst = Vec::new();
    let mut end = raw.len();
    for (r, eof) in parts {
        rst.extend(r);
        if let Some(e) = eof {
            end = e;
            break;
        }
    }
    (rst, end)
}

fn unstuff_into(raw: &[u8], start: usize, end: usize, overlap: usize, out: &mut Vec<u8>) -> (usize, bool) {
    out.clear();
    let mut i = start;
    let mut hit_eof = false;
    while i < end {
        let mut j = i;
        while j + 8 <= end {
            let w = !u64::from_ne_bytes(raw[j..j + 8].try_into().unwrap());
            if w.wrapping_sub(0x0101_0101_0101_0101) & !w & 0x8080_8080_8080_8080 != 0 {
                break;
            }
            j += 8;
        }
        let Some(p) = raw[j..end].iter().position(|&b| b == 0xFF) else {
            out.extend_from_slice(&raw[i..end]);
            i = end;
            break;
        };
        out.extend_from_slice(&raw[i..j + p]);
        i = j + p;
        match raw.get(i + 1) {
            Some(0) => {
                out.push(0xFF);
                i += 2;
            }
            Some(0xD0..=0xD7) => i += 2,
            Some(0xFF) => i += 1,
            _ => {
                hit_eof = true;
                break;
            }
        }
    }
    let main_len = out.len();
    let target = main_len + overlap;
    while !hit_eof && out.len() < target && i < raw.len() {
        let need = target - out.len();
        let lim = (i + need).min(raw.len());
        let Some(p) = raw[i..lim].iter().position(|&b| b == 0xFF) else {
            out.extend_from_slice(&raw[i..lim]);
            break;
        };
        out.extend_from_slice(&raw[i..i + p]);
        i += p;
        match raw.get(i + 1) {
            Some(0) => {
                out.push(0xFF);
                i += 2;
            }
            Some(0xD0..=0xD7) => i += 2,
            Some(0xFF) => i += 1,
            _ => break,
        }
    }
    out.resize(out.len() + PAD, 0);
    (main_len, hit_eof)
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
            let mut with_tail = jpeg.clone();
            with_tail.extend(std::iter::repeat_n(0x42u8, 300 << 10));
            let (tw, th, tgot, trgb) = super::decode_eighth(&with_tail).unwrap();
            assert_eq!((tw, th, trgb, tgot), (fw, fh, rgb, got));
            for n in (0..jpeg.len()).step_by(jpeg.len() / 97) {
                let _ = super::decode_eighth(&jpeg[..n]);
                let mut bad = jpeg.clone();
                bad[n] ^= 0x5A;
                let _ = super::decode_eighth(&bad);
            }
        }
    }

    #[test]
    fn eighth_handles_restart_intervals() {
        let mut d = Vec::new();
        d.extend_from_slice(&[0xFF, 0xD8]);
        d.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, 0x00]);
        d.extend_from_slice(&[1u8; 64]);
        d.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 8, 0, 128, 0, 128, 1, 1, 0x11, 0]);
        d.extend_from_slice(&[0xFF, 0xDD, 0x00, 0x04, 0x00, 0x04]);
        let mut dc_dht = vec![0xFF, 0xC4, 0x00, 0x16, 0x00, 0, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        dc_dht.extend_from_slice(&[0, 5, 6]);
        d.extend_from_slice(&dc_dht);
        let mut ac_dht = vec![0xFF, 0xC4, 0x00, 0x14, 0x10, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        ac_dht.push(0x00);
        d.extend_from_slice(&ac_dht);
        d.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 1, 1, 0x00, 0, 63, 0]);
        let mcus = 16 * 16;
        let ri = 4;
        for seg in 0..(mcus / ri) {
            if seg > 0 {
                d.extend_from_slice(&[0xFF, 0xD0 + ((seg - 1) & 7) as u8]);
            }
            let mut bits = 0u64;
            let mut nb = 0u32;
            for k in 0..ri {
                let (code, clen, val, vlen) = if (seg + k) & 1 == 0 { (0b01u64, 2, 0x1Fu64, 5) } else { (0b10u64, 2, 0x3Fu64, 6) };
                bits = (bits << clen) | code;
                nb += clen;
                bits = (bits << vlen) | val;
                nb += vlen;
                bits <<= 1;
                nb += 1;
                while nb >= 8 {
                    nb -= 8;
                    let b = ((bits >> nb) & 0xFF) as u8;
                    d.push(b);
                    if b == 0xFF {
                        d.push(0x00);
                    }
                }
            }
            if nb > 0 {
                let b = (((bits << (8 - nb)) | ((1 << (8 - nb)) - 1)) & 0xFF) as u8;
                d.push(b);
                if b == 0xFF {
                    d.push(0x00);
                }
            }
        }
        d.extend_from_slice(&[0xFF, 0xD9]);
        let (w, h, want) = reference(&d);
        let (fw, fh, got, rgb) = super::decode_eighth(&d).unwrap();
        assert_eq!((fw, fh, rgb), (w as u32, h as u32, false));
        assert_eq!(got, want);
    }
}
