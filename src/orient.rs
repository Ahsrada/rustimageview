use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op {
    Rotate,
    FlipH,
    FlipV,
}

const MATRIX: [[i8; 4]; 8] = [
    [1, 0, 0, 1],
    [-1, 0, 0, 1],
    [-1, 0, 0, -1],
    [1, 0, 0, -1],
    [0, 1, 1, 0],
    [0, -1, 1, 0],
    [0, -1, -1, 0],
    [0, 1, -1, 0],
];

pub fn apply(o: u16, op: Op) -> u16 {
    let m = MATRIX[if (1..=8).contains(&o) { o as usize - 1 } else { 0 }];
    let p = match op {
        Op::Rotate => MATRIX[5],
        Op::FlipH => MATRIX[1],
        Op::FlipV => MATRIX[3],
    };
    let r = [
        p[0] * m[0] + p[1] * m[2],
        p[0] * m[1] + p[1] * m[3],
        p[2] * m[0] + p[3] * m[2],
        p[2] * m[1] + p[3] * m[3],
    ];
    MATRIX.iter().position(|x| *x == r).map_or(1, |i| i as u16 + 1)
}

#[derive(Clone, Copy)]
pub struct Tiff<'a> {
    pub d: &'a [u8],
    pub le: bool,
}

impl<'a> Tiff<'a> {
    pub fn new(d: &'a [u8]) -> Option<(Self, usize)> {
        let le = match d.get(..2)? {
            b"II" => true,
            b"MM" => false,
            _ => return None,
        };
        let t = Tiff { d, le };
        matches!(t.u16(2)?, 42 | 0x4F52 | 0x5352 | 0x55).then_some(())?;
        Some((t, t.u32(4)? as usize))
    }

    pub fn u16(&self, at: usize) -> Option<u16> {
        let b = self.d.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if self.le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) })
    }

    pub fn u32(&self, at: usize) -> Option<u32> {
        let b = self.d.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if self.le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) })
    }

    pub fn entries(&self, ifd: usize) -> impl Iterator<Item = usize> + 'a {
        let t = *self;
        let n = t.u16(ifd).unwrap_or(0) as usize;
        (0..n).map(move |i| ifd + 2 + i * 12).filter(move |&e| e + 12 <= t.d.len())
    }

    pub fn value(&self, e: usize) -> Option<u32> {
        match self.u16(e + 2)? {
            3 => self.u16(e + 8).map(u32::from),
            4 | 13 => self.u32(e + 8),
            _ => None,
        }
    }

    pub fn next(&self, ifd: usize) -> Option<usize> {
        let n = self.u16(ifd)? as usize;
        self.u32(ifd + 2 + n * 12).map(|v| v as usize)
    }

    fn put16(&self, v: u16) -> [u8; 2] {
        if self.le { v.to_le_bytes() } else { v.to_be_bytes() }
    }

    fn put32(&self, v: u32) -> [u8; 4] {
        if self.le { v.to_le_bytes() } else { v.to_be_bytes() }
    }
}

struct Spot {
    pos: usize,
    le: bool,
}

fn tiff_spot(d: &[u8], base: usize) -> Option<Spot> {
    let (t, ifd0) = Tiff::new(d.get(base..)?)?;
    let e = t.entries(ifd0).find(|&e| t.u16(e) == Some(0x112) && t.u16(e + 2) == Some(3) && t.u32(e + 4) == Some(1))?;
    Some(Spot { pos: base + e + 8, le: t.le })
}

pub fn tiff_orientation(d: &[u8], base: usize) -> Option<u16> {
    let s = tiff_spot(d, base)?;
    Tiff { d, le: s.le }.u16(s.pos)
}

fn jpeg_exif(d: &[u8]) -> Option<Option<(usize, usize)>> {
    if !d.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut i = 2;
    loop {
        let (&0xFF, &m) = (d.get(i)?, d.get(i + 1)?) else { return None };
        if m == 0xFF {
            i += 1;
            continue;
        }
        if matches!(m, 0xDA | 0xD0..=0xD9 | 0x01) {
            return Some(None);
        }
        let len = u16::from_be_bytes([*d.get(i + 2)?, *d.get(i + 3)?]) as usize;
        let end = i + 2 + len;
        if len < 2 || end > d.len() {
            return None;
        }
        if m == 0xE1 && d[i + 4..end].starts_with(b"Exif\0\0") {
            return Some(Some((i, end)));
        }
        i = end;
    }
}

enum Target {
    Patch(Spot),
    AddTag { seg: usize, end: usize },
    Insert(usize),
}

fn target(d: &[u8]) -> Option<Target> {
    if d.starts_with(&[0xFF, 0xD8]) {
        return Some(match jpeg_exif(d)? {
            Some((seg, end)) => match tiff_spot(&d[..end], seg + 10) {
                Some(s) => Target::Patch(s),
                None => {
                    Tiff::new(&d[seg + 10..end])?;
                    Target::AddTag { seg, end }
                }
            },
            None if d.get(2..4) == Some(&[0xFF, 0xE0]) => {
                Target::Insert(4 + u16::from_be_bytes([*d.get(4)?, *d.get(5)?]) as usize)
            }
            None => Target::Insert(2),
        });
    }
    if let Some((start, len)) = crate::raw::raf_jpeg(d) {
        let Target::Patch(s) = target(d.get(start..(start + len).min(d.len()))?)? else { return None };
        return Some(Target::Patch(Spot { pos: start + s.pos, le: s.le }));
    }
    if let Some((start, end)) = crate::raw::cr3_cmt1(d) {
        return tiff_spot(&d[..end], start).map(Target::Patch);
    }
    tiff_spot(d, 0).map(Target::Patch)
}

pub fn editable(d: &[u8]) -> bool {
    target(d).is_some()
}

enum Edit {
    Patch(usize, [u8; 2]),
    Rewrite(Vec<u8>),
}

fn edit(d: &[u8], f: impl FnOnce(u16) -> u16) -> Option<Edit> {
    Some(match target(d)? {
        Target::Patch(s) => {
            let t = Tiff { d, le: s.le };
            Edit::Patch(s.pos, t.put16(f(t.u16(s.pos)?)))
        }
        Target::AddTag { seg, end } => Edit::Rewrite(add_tag(d, seg, end, f(1))?),
        Target::Insert(at) => {
            let mut out = Vec::with_capacity(d.len() + 36);
            out.extend_from_slice(d.get(..at)?);
            out.extend_from_slice(b"\xFF\xE1\x00\x22Exif\0\0MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01");
            out.extend_from_slice(&f(1).to_be_bytes());
            out.extend_from_slice(&[0; 6]);
            out.extend_from_slice(&d[at..]);
            Edit::Rewrite(out)
        }
    })
}

fn add_tag(d: &[u8], seg: usize, end: usize, o: u16) -> Option<Vec<u8>> {
    let (t, ifd0) = Tiff::new(&d[seg + 10..end])?;
    let n = t.u16(ifd0)? as usize;
    let entries = t.d.get(ifd0 + 2..ifd0 + 2 + 12 * n + 4)?;
    let mut tiff = t.d.to_vec();
    if tiff.len() % 2 == 1 {
        tiff.push(0);
    }
    let at = tiff.len();
    let pos = (0..n).find(|&i| t.u16(ifd0 + 2 + 12 * i).unwrap_or(0) > 0x112).unwrap_or(n);
    tiff.extend_from_slice(&t.put16(n as u16 + 1));
    tiff.extend_from_slice(&entries[..12 * pos]);
    tiff.extend_from_slice(&t.put16(0x112));
    tiff.extend_from_slice(&t.put16(3));
    tiff.extend_from_slice(&t.put32(1));
    tiff.extend_from_slice(&t.put16(o));
    tiff.extend_from_slice(&[0, 0]);
    tiff.extend_from_slice(&entries[12 * pos..]);
    tiff[4..8].copy_from_slice(&t.put32(at as u32));
    let len = u16::try_from(tiff.len() + 8).ok()?;
    let mut out = Vec::with_capacity(d.len() + tiff.len());
    out.extend_from_slice(&d[..seg + 2]);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(b"Exif\0\0");
    out.extend_from_slice(&tiff);
    out.extend_from_slice(&d[end..]);
    Some(out)
}

pub fn set_jpeg(jpeg: &[u8], o: u16) -> Option<Vec<u8>> {
    match edit(jpeg, |_| o)? {
        Edit::Patch(pos, v) => {
            let mut out = jpeg.to_vec();
            out[pos..pos + 2].copy_from_slice(&v);
            Some(out)
        }
        Edit::Rewrite(out) => Some(out),
    }
}

pub fn save(path: &Path, op: Op) -> io::Result<()> {
    let mut f = File::open(path)?;
    let mut data = Vec::new();
    (&mut f).take(1 << 20).read_to_end(&mut data)?;
    if (data.len() as u64) < f.metadata()?.len() && !matches!(target(&data), Some(Target::Patch(_))) {
        data = fs::read(path)?;
    }
    drop(f);
    match edit(&data, |o| apply(o, op)).ok_or_else(|| io::Error::other("회전/반전을 저장할 수 없는 파일"))? {
        Edit::Patch(pos, v) => {
            let mut f = OpenOptions::new().write(true).open(path)?;
            f.seek(SeekFrom::Start(pos as u64))?;
            f.write_all(&v)?;
            f.sync_all()
        }
        Edit::Rewrite(out) => {
            let mut tmp = path.as_os_str().to_owned();
            tmp.push(".rotating");
            let tmp = PathBuf::from(tmp);
            let result = File::create(&tmp)
                .and_then(|mut f| f.write_all(&out).and_then(|()| f.sync_all()))
                .and_then(|()| fs::rename(&tmp, path));
            if result.is_err() {
                let _ = fs::remove_file(&tmp);
            }
            result
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{DynamicImage, RgbImage, metadata::Orientation};

    fn sample() -> DynamicImage {
        DynamicImage::ImageRgb8(RgbImage::from_fn(3, 2, |x, y| image::Rgb([x as u8 * 40, y as u8 * 90, 7])))
    }

    fn oriented(o: u16) -> DynamicImage {
        let mut img = sample();
        img.apply_orientation(Orientation::from_exif(o as u8).unwrap());
        img
    }

    #[test]
    fn apply_matches_image_transforms() {
        for o in 1..=8 {
            for op in [Op::Rotate, Op::FlipH, Op::FlipV] {
                let shown = oriented(o);
                let want = match op {
                    Op::Rotate => shown.rotate90(),
                    Op::FlipH => shown.fliph(),
                    Op::FlipV => shown.flipv(),
                };
                assert_eq!(oriented(apply(o, op)), want, "{o} {op:?}");
            }
        }
        assert_eq!(apply(0, Op::Rotate), 6);
    }

    fn jpeg(exif: Option<&[u8]>) -> Vec<u8> {
        use image::{ExtendedColorType, ImageEncoder, codecs::jpeg::JpegEncoder};
        let mut out = Vec::new();
        let mut enc = JpegEncoder::new(&mut out);
        if let Some(e) = exif {
            enc.set_exif_metadata(e.to_vec()).unwrap();
        }
        enc.write_image(&[0u8; 3 * 4 * 2], 4, 2, ExtendedColorType::Rgb8).unwrap();
        out
    }

    fn shown(data: Vec<u8>) -> (u32, u32, Vec<String>) {
        let d = crate::decode::decode(data, "t.jpg").unwrap();
        assert!(d.rotatable);
        (d.w, d.h, d.exif)
    }

    #[test]
    fn jpeg_edits_cover_patch_add_and_insert() {
        let with_tag = b"II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x01\0\0\0\0\0\0\0";
        let without_tag = b"II\x2a\0\x08\0\0\0\x01\0\x0f\x01\x02\0\x05\0\0\0\x1a\0\0\0\0\0\0\0Acme\0";
        for (src, make) in [(jpeg(Some(with_tag)), false), (jpeg(Some(without_tag)), true), (jpeg(None), false)] {
            let out = set_jpeg(&src, 6).unwrap();
            let (w, h, exif) = shown(out.clone());
            assert_eq!((w, h), (2, 4));
            assert_eq!(exif.iter().any(|l| l == "Make  Acme"), make);
            let again = set_jpeg(&out, 1).unwrap();
            assert_eq!(again.len(), out.len());
            assert_eq!(shown(again).0, 4);
        }
    }

    #[test]
    fn save_rewrites_file_in_place_and_by_rename() {
        let dir = std::env::temp_dir().join(format!("rotate-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.jpg");
        fs::write(&path, jpeg(None)).unwrap();
        save(&path, Op::Rotate).unwrap();
        assert_eq!(shown(fs::read(&path).unwrap()).0, 2);
        save(&path, Op::Rotate).unwrap();
        save(&path, Op::FlipV).unwrap();
        let data = fs::read(&path).unwrap();
        assert_eq!(tiff_orientation(&data, jpeg_exif(&data).unwrap().unwrap().0 + 10), Some(apply(apply(6, Op::Rotate), Op::FlipV)));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn non_editable_formats_are_rejected() {
        let mut png = Vec::new();
        sample().write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        assert!(!editable(&png));
        assert!(!editable(b"II\x2a\0\x08\0\0\0\0\0\0\0\0\0"));
    }
}
