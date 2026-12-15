use std::ops::Range;

use crate::decode::Decoded;
use crate::orient::{self, Tiff};
use crate::source::{RAW_EXTS, ext_of};

pub fn is_raw(name: &str) -> bool {
    RAW_EXTS.contains(&ext_of(name).as_str())
}

pub fn decode(data: Vec<u8>, name: &str, f: impl FnOnce(Vec<u8>) -> Result<Decoded, String>) -> Result<Decoded, String> {
    let (jpeg, exif_at) = preview(&data).ok_or("RAW 안에 미리보기 JPEG이 없음")?;
    let bytes = data.len() as u64;
    let rotatable = orient::editable(&data);
    let exif = match exif_at {
        Some(r) if r == (0..data.len()) => crate::metadata::from_tiff(data),
        Some(r) => {
            let tiff = data[r].to_vec();
            drop(data);
            crate::metadata::from_tiff(tiff)
        }
        None => {
            drop(data);
            Vec::new()
        }
    };
    let mut d = f(jpeg)?;
    d.bytes = bytes;
    d.format = format!("RAW {}", ext_of(name).to_uppercase());
    d.rotatable = rotatable;
    if !exif.is_empty() {
        d.exif = exif;
    }
    Ok(d)
}

pub const HEAD: u64 = 8 << 20;

pub fn preview_within(head: &[u8]) -> bool {
    let (cands, whole) = match raf_jpeg(head) {
        Some(c) => (vec![c], true),
        None if cr3_cmt1(head).is_some() => (cr3_jpegs(head), true),
        None => tiff_jpegs(head),
    };
    whole && !cands.is_empty() && cands.iter().all(|&(o, l)| o.saturating_add(l) <= head.len())
}

fn preview(d: &[u8]) -> Option<(Vec<u8>, Option<Range<usize>>)> {
    if let Some((start, len)) = raf_jpeg(d) {
        return Some((d.get(start..start + len)?.to_vec(), None));
    }
    let (cands, meta) = match cr3_cmt1(d) {
        Some((s, e)) => (cr3_jpegs(d), s..e),
        None => (tiff_jpegs(d).0, 0..d.len()),
    };
    let best = cands
        .into_iter()
        .filter_map(|(o, l)| {
            let j = d.get(o..o.checked_add(l)?)?;
            jpeg_area(j).map(|a| (a, j))
        })
        .max_by_key(|(a, _)| *a)?
        .1;
    let jpeg = match orient::tiff_orientation(&d[..meta.end], meta.start) {
        Some(o) => orient::set_jpeg(best, o)?,
        None => best.to_vec(),
    };
    Some((jpeg, Some(meta)))
}

fn be32(d: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_be_bytes(d.get(at..at + 4)?.try_into().ok()?) as usize)
}

pub fn raf_jpeg(d: &[u8]) -> Option<(usize, usize)> {
    d.starts_with(b"FUJIFILMCCD-RAW").then_some(())?;
    Some((be32(d, 84)?, be32(d, 88)?))
}

fn jpeg_area(j: &[u8]) -> Option<u64> {
    use std::ops::ControlFlow;
    crate::decode::scan_jpeg(j, |m, _, _, seg| match m {
        0xC0..=0xC2 => {
            let out = (seg.len() >= 5).then(|| {
                let (h, w) = (u16::from_be_bytes([seg[1], seg[2]]), u16::from_be_bytes([seg[3], seg[4]]));
                (seg[0] == 8 && w > 0 && h > 0).then_some(w as u64 * h as u64)
            }).flatten();
            ControlFlow::Break(out)
        }
        0xC3..=0xCF if !matches!(m, 0xC4 | 0xC8 | 0xCC) => ControlFlow::Break(None),
        0xD0..=0xDA | 0x01 => ControlFlow::Break(None),
        _ => ControlFlow::Continue(()),
    })
}

fn tiff_jpegs(d: &[u8]) -> (Vec<(usize, usize)>, bool) {
    let mut out = Vec::new();
    let Some((t, ifd0)) = Tiff::new(d) else { return (out, false) };
    let mut todo = vec![ifd0];
    let (mut seen, mut whole) = (0, true);
    while let Some(ifd) = todo.pop() {
        seen += 1;
        if ifd == 0 || seen > 64 {
            continue;
        }
        let n = t.u16(ifd).unwrap_or(0) as usize;
        whole &= ifd + 2 + n * 12 + 4 <= d.len();
        let (mut jpeg, mut jpeg_len, mut strip, mut strip_len, mut comp) = (None, None, None, None, None);
        for e in t.entries(ifd) {
            let count = t.u32(e + 4).unwrap_or(0) as usize;
            match t.u16(e) {
                Some(0x0201) => jpeg = t.value(e),
                Some(0x0202) => jpeg_len = t.value(e),
                Some(0x0111) if count == 1 => strip = t.value(e),
                Some(0x0117) if count == 1 => strip_len = t.value(e),
                Some(0x0103) => comp = t.value(e),
                Some(0x002E) => out.extend(t.u32(e + 8).map(|o| (o as usize, count))),
                Some(0x014A) if count == 1 => todo.extend(t.value(e).map(|v| v as usize)),
                Some(0x014A) => {
                    let at = t.u32(e + 8).unwrap_or(0) as usize;
                    let n = count.min(16);
                    whole &= at.checked_add(n * 4).is_some_and(|end| end <= d.len());
                    todo.extend((0..n).filter_map(|i| t.u32(at + i * 4)).map(|v| v as usize));
                }
                _ => {}
            }
        }
        if let (Some(o), Some(l)) = (jpeg, jpeg_len) {
            out.push((o as usize, l as usize));
        }
        if let (Some(6 | 7), Some(o), Some(l)) = (comp, strip, strip_len) {
            out.push((o as usize, l as usize));
        }
        todo.extend(t.next(ifd).filter(|&n| n != 0));
    }
    (out, whole)
}

fn boxes(d: &[u8], (start, end): (usize, usize)) -> Vec<([u8; 4], (usize, usize))> {
    let mut out = Vec::new();
    let mut i = start;
    while i + 8 <= end {
        let Some(size) = be32(d, i) else { break };
        let (head, size) = match size {
            1 => match d.get(i + 8..i + 16) {
                Some(b) => (16, u64::from_be_bytes(b.try_into().unwrap()) as usize),
                None => break,
            },
            0 => (8, end - i),
            s => (8, s),
        };
        if size < head || size > end - i {
            break;
        }
        out.push((d[i + 4..i + 8].try_into().unwrap(), (i + head, i + size)));
        i += size;
    }
    out
}

fn child(d: &[u8], parent: (usize, usize), name: &[u8; 4]) -> Option<(usize, usize)> {
    boxes(d, parent).into_iter().find(|(n, _)| n == name).map(|(_, r)| r)
}

fn cr3_moov(d: &[u8]) -> Option<(usize, usize)> {
    (d.get(4..12) == Some(b"ftypcrx ")).then_some(())?;
    child(d, (0, d.len()), b"moov")
}

pub fn cr3_cmt1(d: &[u8]) -> Option<(usize, usize)> {
    let moov = cr3_moov(d)?;
    boxes(d, moov).into_iter().filter(|(n, _)| n == b"uuid").find_map(|(_, (s, e))| child(d, (s + 16, e), b"CMT1"))
}

fn cr3_jpegs(d: &[u8]) -> Vec<(usize, usize)> {
    let Some(moov) = cr3_moov(d) else { return Vec::new() };
    boxes(d, moov)
        .into_iter()
        .filter(|(n, _)| n == b"trak")
        .filter_map(|(_, trak)| {
            let stbl = child(d, child(d, child(d, trak, b"mdia")?, b"minf")?, b"stbl")?;
            let (sz, _) = child(d, stbl, b"stsz")?;
            let size = match be32(d, sz + 4)? {
                0 => be32(d, sz + 12)?,
                s => s,
            };
            let offset = match child(d, stbl, b"co64") {
                Some((co, _)) => u64::from_be_bytes(d.get(co + 8..co + 16)?.try_into().ok()?) as usize,
                None => be32(d, child(d, stbl, b"stco")?.0 + 8)?,
            };
            Some((offset, size))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny_jpeg(w: u32, h: u32) -> Vec<u8> {
        let mut out = Vec::new();
        image::RgbImage::new(w, h).write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Jpeg).unwrap();
        out
    }

    fn synthetic_nef() -> Vec<u8> {
        let (small, big) = (tiny_jpeg(8, 4), tiny_jpeg(40, 20));
        let mut raw = b"II\x2a\0\x08\0\0\0".to_vec();
        let ifd0_entries: [(u16, u16, u32, u32); 3] = [(0x0112, 3, 1, 6), (0x0201, 4, 1, 0), (0x0202, 4, 1, small.len() as u32)];
        let sub_at = 8 + 2 + 12 * 4 + 4;
        let sub_entries: [(u16, u16, u32, u32); 3] = [(0x0103, 3, 1, 6), (0x0111, 4, 1, 0), (0x0117, 4, 1, big.len() as u32)];
        let small_at = sub_at + 2 + 12 * 3 + 4;
        let big_at = small_at + small.len();
        let mut ifd = |entries: &[(u16, u16, u32, u32)], data_at: usize, extra: Option<u32>| {
            raw.extend((entries.len() as u16 + extra.is_some() as u16).to_le_bytes());
            for &(tag, typ, n, v) in entries {
                let v = if v == 0 { data_at as u32 } else { v };
                raw.extend(tag.to_le_bytes());
                raw.extend(typ.to_le_bytes());
                raw.extend(n.to_le_bytes());
                raw.extend(if typ == 3 { (v as u16).to_le_bytes().into_iter().chain([0, 0]).collect::<Vec<_>>() } else { v.to_le_bytes().to_vec() });
            }
            if let Some(sub) = extra {
                raw.extend([0x4A, 0x01, 4, 0, 1, 0, 0, 0]);
                raw.extend(sub.to_le_bytes());
            }
            raw.extend([0; 4]);
        };
        ifd(&ifd0_entries, small_at, Some(sub_at as u32));
        ifd(&sub_entries, big_at, None);
        raw.extend(&small);
        raw.extend(&big);
        raw
    }

    #[test]
    fn tiff_raw_uses_largest_preview_and_ifd0_orientation() {
        assert!(is_raw("x.NEF"));
        assert_rotates("x.nef", synthetic_nef(), (20, 40));
    }

    #[test]
    fn dir_reader_reads_only_the_head_when_the_preview_fits() {
        let dir = std::env::temp_dir().join(format!("raw-head-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut raw = synthetic_nef();
        let preview_end = raw.len();
        raw.resize(HEAD as usize * 2, 0);
        std::fs::write(dir.join("a.nef"), &raw).unwrap();
        let big = tiny_jpeg(40, 20);
        let far = HEAD as usize + 100;
        let mut cut = raw.clone();
        cut[far..far + big.len()].copy_from_slice(&big);
        let strip = cut.windows(8).position(|w| w == [0x11, 0x01, 4, 0, 1, 0, 0, 0]).unwrap() + 8;
        cut[strip..strip + 4].copy_from_slice(&(far as u32).to_le_bytes());
        let cut_len = cut.len();
        std::fs::write(dir.join("b.nef"), &cut).unwrap();
        assert!(preview_within(&raw[..preview_end]));
        assert!(!preview_within(&cut[..HEAD as usize]));

        let mut far_sub = synthetic_nef();
        let sub_tag = far_sub.windows(8).position(|w| w == [0x4A, 0x01, 4, 0, 1, 0, 0, 0]).unwrap();
        far_sub[sub_tag + 4..sub_tag + 8].copy_from_slice(&2u32.to_le_bytes());
        far_sub[sub_tag + 8..sub_tag + 12].copy_from_slice(&(HEAD as u32 + 64).to_le_bytes());
        assert!(!preview_within(&far_sub));
        let (src, _) = crate::source::Source::open(&dir.join("a.nef")).unwrap();
        let mut reader = crate::source::Reader::new(&src);
        let (head, size) = reader.read_sized(0).unwrap();
        assert_eq!((head.len() as u64, size), (HEAD, raw.len() as u64));
        let d = crate::decode::decode(head, "a.nef").unwrap();
        assert_eq!((d.w, d.h), (20, 40));
        let (all, size) = reader.read_sized(1).unwrap();
        assert_eq!((all.len(), size), (cut_len, cut_len as u64));
        assert_eq!(crate::decode::decode(all, "b.nef").unwrap().w, 20);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn assert_rotates(name: &str, raw: Vec<u8>, (w, h): (u32, u32)) {
        let d = crate::decode::decode(raw.clone(), name).unwrap();
        assert_eq!((d.w, d.h), (w, h), "{name}");
        assert_eq!(d.format, format!("RAW {}", ext_of(name).to_uppercase()));
        assert!(d.rotatable, "{name}");
        let path = std::env::temp_dir().join(format!("{}-{name}", std::process::id()));
        std::fs::write(&path, &raw).unwrap();
        orient::save(&path, orient::Op::Rotate).unwrap();
        let saved = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(saved.len(), raw.len());
        assert_eq!(saved.iter().zip(&raw).filter(|(a, b)| a != b).count(), 1, "{name}");
        let d = crate::decode::decode(saved, name).unwrap();
        assert_eq!((d.w, d.h), (h, w), "{name}");
    }

    #[test]
    fn raf_uses_embedded_jpeg_exif_past_the_read_head() {
        let mut jpeg = Vec::new();
        let mut enc = image::codecs::jpeg::JpegEncoder::new(&mut jpeg);
        image::ImageEncoder::set_exif_metadata(&mut enc, b"MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0".to_vec()).unwrap();
        image::ImageEncoder::write_image(enc, &[0; 40 * 20 * 3], 40, 20, image::ExtendedColorType::Rgb8).unwrap();
        let len = jpeg.len() + (2 << 20);
        let mut raw = b"FUJIFILMCCD-RAW 0201".to_vec();
        raw.resize(84, 0);
        raw.extend(96u32.to_be_bytes());
        raw.extend((len as u32).to_be_bytes());
        raw.resize(96, 0);
        raw.extend(&jpeg);
        raw.resize(96 + len, 0);
        assert_rotates("x.raf", raw, (20, 40));
    }

    #[test]
    fn cr3_uses_trak_jpeg_and_cmt1_orientation() {
        fn bx(name: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
            let body = parts.concat();
            [&(body.len() as u32 + 8).to_be_bytes()[..], name, &body].concat()
        }
        let jpeg = tiny_jpeg(40, 20);
        let ftyp = bx(b"ftyp", &[b"crx \0\0\0\x01"]);
        let cmt1 = bx(b"CMT1", &[b"II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0"]);
        let moov = |offset: u32| {
            let stsz = bx(b"stsz", &[&[0; 4], &(jpeg.len() as u32).to_be_bytes(), &1u32.to_be_bytes()]);
            let stco = bx(b"stco", &[&[0; 4], &1u32.to_be_bytes(), &offset.to_be_bytes()]);
            let stbl = bx(b"stbl", &[&stsz, &stco]);
            let trak = bx(b"trak", &[&bx(b"mdia", &[&bx(b"minf", &[&stbl])])]);
            bx(b"moov", &[&bx(b"uuid", &[&[0x85; 16], &cmt1]), &trak])
        };
        let offset = (ftyp.len() + moov(0).len()) as u32;
        let raw = [ftyp, moov(offset), jpeg].concat();
        assert_rotates("x.cr3", raw, (20, 40));
    }

    #[test]
    #[ignore]
    fn probe_raw_samples() {
        let dir = std::env::var("RAW_DIR").unwrap_or("/tmp/rawsamples".into());
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            let name = p.file_name().unwrap().to_string_lossy().to_string();
            let t = std::time::Instant::now();
            let data = std::fs::read(&p).unwrap();
            match crate::decode::decode_fit(data, &name, || Some((2560, 1440))) {
                Ok(d) => println!("{name}: {}x{} buf {}x{} {} rot={} exif={} {:?}", d.w, d.h, d.pw, d.ph, d.format, d.rotatable, d.exif.len(), t.elapsed()),
                Err(e) => println!("{name}: ERR {e}"),
            }
        }
    }
}
