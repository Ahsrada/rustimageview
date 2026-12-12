//! 이미지 소스: 폴더 또는 압축파일(zip/cbz, 7z/cb7, tar/cbt) 내부 이미지 목록.

use std::cmp::Ordering;
use std::fs::{self, File};
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::thread;

pub const IMAGE_EXTS: &[&str] = &[
    "jpg", "jpeg", "jpe", "jfif", "png", "apng", "gif", "webp", "bmp", "dib", "tif", "tiff",
    "ico", "tga", "dds", "exr", "hdr", "pnm", "pbm", "pgm", "ppm", "pam", "qoi", "ff",
    "farbfeld", "svg", "svgz", "jxl", "avif", "heic", "heif",
];
pub const ARCHIVE_EXTS: &[&str] = &["zip", "cbz", "7z", "cb7", "tar", "cbt"];

/// 환경설정의 파일 연결 묶음 (표시 이름, 확장자들). 순서 = assets/rustimgview.rc의
/// 포맷 아이콘 ID(2부터)이자 환경설정 대화상자 체크박스 ID(1000부터). 일반 압축파일(zip/7z/tar)은 제외.
#[cfg(any(windows, test))]
pub const ASSOC_GROUPS: &[(&str, &[&str])] = &[
    ("JPEG", &["jpg", "jpeg", "jpe", "jfif"]),
    ("PNG", &["png", "apng"]),
    ("GIF", &["gif"]),
    ("WebP", &["webp"]),
    ("AVIF", &["avif"]),
    ("JPEG XL", &["jxl"]),
    ("BMP", &["bmp", "dib"]),
    ("TIFF", &["tif", "tiff"]),
    ("ICO", &["ico"]),
    ("TGA", &["tga"]),
    ("DDS", &["dds"]),
    ("OpenEXR", &["exr"]),
    ("HDR", &["hdr"]),
    ("PNM", &["pnm", "pbm", "pgm", "ppm", "pam"]),
    ("QOI", &["qoi"]),
    ("SVG", &["svg", "svgz"]),
    ("CBZ", &["cbz"]),
    ("CB7", &["cb7"]),
    ("CBT", &["cbt"]),
    // 맨 뒤에 둠: 순서가 아이콘 리소스 ID라 중간에 넣으면 기존 연결의 아이콘이 밀림
    ("HEIC", &["heic", "heif"]),
];

pub fn ext_of(name: &str) -> String {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

pub fn is_image(name: &str) -> bool {
    IMAGE_EXTS.contains(&ext_of(name).as_str())
}

pub fn is_archive(name: &str) -> bool {
    ARCHIVE_EXTS.contains(&ext_of(name).as_str())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Dir,
    Zip,
    SevenZ,
    Tar,
}

#[derive(Clone)]
pub struct Entry {
    pub name: String,
    /// zip: 항목 인덱스 (이름 인코딩이 깨져도 정확히 찾기 위함), 7z: 파일 인덱스
    pub index: usize,
    /// tar: 데이터 시작 위치와 크기 (매번 처음부터 훑지 않고 바로 읽기 위함)
    pub offset: u64,
    pub size: u64,
}

impl Entry {
    fn named(name: String) -> Self {
        Entry { name, index: 0, offset: 0, size: 0 }
    }
}

#[derive(Clone)]
pub struct Source {
    pub kind: Kind,
    /// 폴더 경로 또는 압축파일 경로
    pub path: PathBuf,
    pub entries: Vec<Entry>,
}

impl Source {
    /// 경로를 열고 (소스, 시작 인덱스) 반환.
    pub fn open(path: &Path) -> io::Result<(Source, usize)> {
        let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if path.is_dir() {
            let entries = list_dir(&path, is_image)?;
            if entries.is_empty() {
                // 이미지가 없고 압축파일만 있으면 첫 압축파일을 연다
                if let Some(first) = list_dir(&path, is_archive)?.first() {
                    return Source::open(&path.join(&first.name));
                }
            }
            return Ok((Source { kind: Kind::Dir, path, entries }, 0));
        }
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
        if is_archive(&name) {
            let kind = match ext_of(&name).as_str() {
                "zip" | "cbz" => Kind::Zip,
                "7z" | "cb7" => Kind::SevenZ,
                _ => Kind::Tar,
            };
            let entries = list_archive(&path, kind)?;
            return Ok((Source { kind, path, entries }, 0));
        }
        let dir = path.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
        let mut entries = list_dir(&dir, is_image)?;
        let start = match entries.iter().position(|e| e.name == name) {
            Some(i) => i,
            None => {
                // 확장자가 목록에 없어도 직접 연 파일은 보여준다
                entries.insert(0, Entry::named(name));
                0
            }
        };
        Ok((Source { kind: Kind::Dir, path: dir, entries }, start))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(any(windows, test))]
    pub fn entry_path(&self, i: usize) -> Option<PathBuf> {
        if self.kind != Kind::Dir {
            return None;
        }
        let name = &self.entries.get(i)?.name;
        let mut components = Path::new(name).components();
        match (components.next(), components.next()) {
            (Some(std::path::Component::Normal(name)), None) => Some(self.path.join(name)),
            _ => None,
        }
    }

    #[cfg(windows)]
    pub fn container_name(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    #[cfg(windows)]
    pub fn display_name(&self, i: usize) -> String {
        let Some(e) = self.entries.get(i) else { return self.container_name() };
        match self.kind {
            Kind::Dir => e.name.clone(),
            _ => format!("{} › {}", self.container_name(), e.name),
        }
    }

    /// 같은 폴더의 이전/다음 압축파일 (압축파일을 보고 있을 때만)
    #[cfg(windows)]
    pub fn sibling_archive(&self, delta: isize) -> Option<PathBuf> {
        if self.kind == Kind::Dir {
            return None;
        }
        let dir = self.path.parent()?;
        let list = list_dir(dir, is_archive).ok()?;
        let me = self.container_name();
        let pos = list.iter().position(|e| e.name == me)? as isize + delta;
        list.get(usize::try_from(pos).ok()?).map(|e| dir.join(&e.name))
    }
}

fn list_dir(dir: &Path, filter: fn(&str) -> bool) -> io::Result<Vec<Entry>> {
    let mut v: Vec<Entry> = fs::read_dir(dir)?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| !t.is_dir()).unwrap_or(false))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| filter(n))
        .map(Entry::named)
        .collect();
    v.sort_by(|a, b| natural_cmp(&a.name, &b.name));
    Ok(v)
}

fn list_archive(path: &Path, kind: Kind) -> io::Result<Vec<Entry>> {
    // (항목, 이미 확정된 이름 또는 인코딩 추정이 필요한 raw 바이트)
    let mut raw: Vec<(Entry, Result<String, Vec<u8>>)> = Vec::new();
    match kind {
        Kind::Zip => {
            let z = zip::ZipArchive::new(BufReader::new(File::open(path)?)).map_err(io::Error::other)?;
            for i in 0..z.len() {
                // 중앙 디렉터리에 반영된 유니코드 이름을 사용하고 로컬 헤더는 읽을 때 연다.
                let f = z.by_index_data(i).map_err(io::Error::other)?;
                if f.is_dir() {
                    continue;
                }
                let bytes = f.name_raw();
                let name = match (std::str::from_utf8(bytes), f.name()) {
                    (Ok(s), _) => Ok(s.to_string()),
                    // UTF-8 플래그 없는 이름을 zip이 CP437로 해석한 경우(1바이트=1글자) → 직접 추정
                    (Err(_), Ok(n)) if n.chars().count() != bytes.len() => Ok(n.into_owned()),
                    _ => Err(bytes.to_vec()),
                };
                raw.push((Entry { index: i, ..Entry::named(String::new()) }, name));
            }
        }
        Kind::SevenZ => {
            // 7z 이름은 UTF-16이라 인코딩 문제 없음
            let a = sevenz_rust2::Archive::open(path).map_err(io::Error::other)?;
            for (i, f) in a.files.iter().enumerate() {
                if !f.is_directory() && f.has_stream() {
                    raw.push((Entry { index: i, ..Entry::named(String::new()) }, Ok(f.name().to_string())));
                }
            }
        }
        Kind::Tar => {
            let file = File::open(path)?;
            let archive_size = file.metadata()?.len();
            let mut t = tar::Archive::new(BufReader::new(file));
            for e in t.entries_with_seek()? {
                let e = e?;
                if !e.header().entry_type().is_file() {
                    continue;
                }
                let offset = e.raw_file_position();
                let size = e.size();
                // Seek can succeed past EOF, including when only the padding is truncated.
                let padded_size = size.checked_next_multiple_of(512)
                    .ok_or_else(|| io::Error::other("tar entry size overflow"))?;
                check_tar_range(offset, padded_size, archive_size)?;
                let bytes = e.path_bytes();
                let name = std::str::from_utf8(&bytes).map(str::to_string).map_err(|_| bytes.to_vec());
                raw.push((Entry { offset, size, ..Entry::named(String::new()) }, name));
            }
        }
        Kind::Dir => unreachable!(),
    }
    // UTF-8이 아닌 이름들을 모아 한 번에 인코딩 추정 (CP949, Shift_JIS, GBK 등)
    let mut detector = chardetng::EncodingDetector::new();
    for name in raw.iter().filter_map(|(_, name)| name.as_ref().err()) {
        detector.feed(name, false);
        detector.feed(b"\n", false);
    }
    detector.feed(b"", true);
    let encoding = detector.guess(None, false);
    let mut v: Vec<Entry> = raw
        .into_iter()
        .map(|(mut e, n)| {
            e.name = n.unwrap_or_else(|bytes| {
                let mut decoder = encoding.new_decoder_without_bom_handling();
                let mut name = vec![0; decoder.max_utf8_buffer_length(bytes.len()).unwrap()];
                let (_, _, written, _) = decoder.decode_to_utf8(&bytes, &mut name, true);
                name.truncate(written);
                String::from_utf8(name).expect("encoding_rs writes UTF-8")
            });
            e
        })
        .filter(|e| is_image(&e.name))
        .collect();
    v.sort_by(|a, b| path_cmp(&a.name, &b.name));
    Ok(v)
}

fn check_tar_range(offset: u64, size: u64, archive_size: u64) -> io::Result<()> {
    match offset.checked_add(size) {
        Some(end) if end <= archive_size => Ok(()),
        _ => Err(io::Error::other("tar entry exceeds archive size")),
    }
}

/// 압축파일 내부 경로 정렬: 폴더 단위로 자연 정렬, 같은 단계에서는 파일이 하위 폴더보다 먼저
pub fn path_cmp(a: &str, b: &str) -> Ordering {
    let mut x = a.split(['/', '\\']).filter(|s| !s.is_empty()).peekable();
    let mut y = b.split(['/', '\\']).filter(|s| !s.is_empty()).peekable();
    loop {
        match (x.next(), y.next()) {
            (None, None) => return Ordering::Equal,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(p), Some(q)) => {
                let (pf, qf) = (x.peek().is_none(), y.peek().is_none());
                if pf != qf {
                    return if pf { Ordering::Less } else { Ordering::Greater };
                }
                let o = natural_cmp(p, q);
                if o != Ordering::Equal {
                    return o;
                }
            }
        }
    }
}

/// 로더 스레드에서 사용하는 리더. 압축파일 핸들을 열어둔 채 재사용한다.
pub struct Reader<'a> {
    src: &'a Source,
    file: Option<File>,
    zip: Option<zip::ZipArchive<BufReader<File>>>,
    sz: Option<Arc<sevenz_rust2::Archive>>,
    sz_cursor: Option<SzCursor>,
    /// 7z 파일 인덱스 → 정렬된 목록에서의 위치
    sz_pos: std::collections::HashMap<usize, usize>,
    /// 커서가 지나가며 버릴 뻔한 "곧 볼 장"들 (정렬 위치 → 압축 해제된 바이트)
    sz_cache: std::collections::HashMap<usize, Vec<u8>>,
}

/// 7z 앞쪽 보관: 정렬 순서로 다음 몇 장까지, 최대 몇 바이트까지
const SZ_AHEAD: usize = 24;
const SZ_CACHE_MAX: usize = 32 << 20;
/// 압축파일 항목 하나의 최대 크기. 적힌 크기를 믿지 않고 실제로 풀린 양으로도 끊음 (압축 폭탄 방지)
const MAX_ENTRY: u64 = 1 << 30;

fn read_limited(r: &mut dyn Read, size: u64, limit: u64) -> io::Result<Vec<u8>> {
    let too_large = || io::Error::other(format!("entry too large (> {} MiB)", limit >> 20));
    if size > limit {
        return Err(too_large());
    }
    let mut buf = Vec::with_capacity(size.min(512 << 20) as usize);
    r.take(limit + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > limit {
        return Err(too_large());
    }
    Ok(buf)
}

impl<'a> Reader<'a> {
    pub fn new(src: &'a Source) -> Self {
        Reader {
            src,
            file: None,
            zip: None,
            sz: None,
            sz_cursor: None,
            sz_pos: Default::default(),
            sz_cache: Default::default(),
        }
    }

    pub fn read(&mut self, idx: usize) -> io::Result<Vec<u8>> {
        let e = self.src.entries.get(idx).ok_or_else(|| io::Error::other("index out of range"))?;
        match self.src.kind {
            Kind::Dir => fs::read(self.src.path.join(&e.name)),
            Kind::Zip => {
                if self.zip.is_none() {
                    let f = BufReader::new(File::open(&self.src.path)?);
                    self.zip = Some(zip::ZipArchive::new(f).map_err(io::Error::other)?);
                }
                let z = self.zip.as_mut().unwrap();
                let mut f = z.by_index(e.index).map_err(io::Error::other)?;
                let size = f.size();
                read_limited(&mut f, size, MAX_ENTRY)
            }
            Kind::SevenZ => self.read_7z(idx, e),
            Kind::Tar => {
                use std::io::{Seek, SeekFrom};
                if self.file.is_none() {
                    self.file = Some(File::open(&self.src.path)?);
                }
                let f = self.file.as_mut().unwrap();
                check_tar_range(e.offset, e.size, f.metadata()?.len())?;
                let size = usize::try_from(e.size).map_err(io::Error::other)?;
                f.seek(SeekFrom::Start(e.offset))?;
                let mut buf = vec![0u8; size];
                f.read_exact(&mut buf)?;
                Ok(buf)
            }
        }
    }

    /// 7z: 블록(솔리드 묶음) 단위로 이어서 푸는 커서를 유지한다.
    /// 순서대로 넘기면 앞부분을 다시 풀지 않아서 솔리드 압축도 빠르다.
    /// 압축파일 안 저장 순서가 정렬 순서와 다르면(역순 등), 지나가는 항목 중
    /// 곧 볼 장만 제한된 크기로 보관해서 블록을 처음부터 다시 푸는 횟수를 줄인다.
    fn read_7z(&mut self, idx: usize, e: &Entry) -> io::Result<Vec<u8>> {
        if self.sz.is_none() {
            let a = sevenz_rust2::Archive::open(&self.src.path).map_err(io::Error::other)?;
            self.sz = Some(Arc::new(a));
            self.sz_pos = self.src.entries.iter().enumerate().map(|(p, e)| (e.index, p)).collect();
        }
        self.sz_cache.retain(|&p, _| p + 2 >= idx && p <= idx + SZ_AHEAD);
        if let Some(d) = self.sz_cache.remove(&idx) {
            return Ok(d);
        }
        let archive = self.sz.clone().unwrap();
        let Some(block) = archive.stream_map.file_block_index.get(e.index).copied().flatten() else {
            return Ok(Vec::new());
        };
        for fresh in [false, true] {
            let reuse = !fresh && self.sz_cursor.as_ref().is_some_and(|c| c.block == block && c.last < e.index);
            if !reuse {
                self.sz_cursor = Some(SzCursor::start(self.src.path.clone(), archive.clone(), block));
            }
            let c = self.sz_cursor.as_mut().unwrap();
            while let Ok((fi, data)) = c.rx.recv() {
                c.last = fi;
                if fi == e.index {
                    return data;
                }
                if let (Ok(d), Some(&p)) = (data, self.sz_pos.get(&fi)) {
                    let used: usize = self.sz_cache.values().map(Vec::len).sum();
                    if p > idx && p <= idx + SZ_AHEAD && used + d.len() <= SZ_CACHE_MAX {
                        self.sz_cache.insert(p, d);
                    }
                }
                if fi > e.index {
                    break;
                }
            }
            self.sz_cursor = None;
        }
        Err(io::Error::new(io::ErrorKind::NotFound, "entry not found"))
    }
}

struct SzCursor {
    block: usize,
    last: usize,
    rx: mpsc::Receiver<(usize, io::Result<Vec<u8>>)>,
}

impl SzCursor {
    fn start(path: PathBuf, archive: Arc<sevenz_rust2::Archive>, block: usize) -> Self {
        // 크기 0 채널: 요청한 만큼만 풀고 대기 (미리 풀어둔 1개 외엔 메모리 안 씀)
        let (tx, rx) = mpsc::sync_channel(0);
        let first = archive.stream_map.block_first_file_index[block];
        thread::spawn(move || {
            let mut f = match File::open(&path) {
                Ok(f) => BufReader::new(f),
                Err(e) => {
                    let _ = tx.send((first, Err(e)));
                    return;
                }
            };
            let pw = sevenz_rust2::Password::empty();
            let dec = sevenz_rust2::BlockDecoder::new(1, block, &archive, &pw, &mut f);
            let mut fi = first;
            let res = dec.for_each_entries(&mut |entry, r| {
                let i = fi;
                fi += 1;
                if !entry.has_stream() || !is_image(entry.name()) {
                    return Ok(true);
                }
                let res = read_limited(r, entry.size, MAX_ENTRY);
                // 받는 쪽이 사라졌으면(다른 블록으로 이동) 중단. 한도를 넘는 항목이면 나머지를 풀어 버리지 않고 블록 중단
                Ok(tx.send((i, res)).is_ok() && entry.size <= MAX_ENTRY)
            });
            if let Err(e) = res {
                let _ = tx.send((fi.saturating_sub(1), Err(io::Error::other(e))));
            }
        });
        SzCursor { block, last: first.wrapping_sub(1), rx }
    }
}

/// 자연 정렬: "2.jpg" < "10.jpg", 대소문자 무시
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a, b);
    loop {
        match (x.chars().next(), y.chars().next()) {
            (None, None) => return a.cmp(b),
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let rest_x = x.trim_start_matches(|c: char| c.is_ascii_digit());
                let rest_y = y.trim_start_matches(|c: char| c.is_ascii_digit());
                let ta = x[..x.len() - rest_x.len()].trim_start_matches('0');
                let tb = y[..y.len() - rest_y.len()].trim_start_matches('0');
                let o = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
                if o != Ordering::Equal {
                    return o;
                }
                (x, y) = (rest_x, rest_y);
            }
            (Some(c), Some(d)) => {
                let o = c.to_lowercase().cmp(d.to_lowercase());
                if o != Ordering::Equal {
                    return o;
                }
                x = &x[c.len_utf8()..];
                y = &y[d.len_utf8()..];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn read_limited_rejects_oversized_entries() {
        use super::read_limited;
        assert!(read_limited(&mut std::io::empty(), 5, 4).is_err());
        // 적힌 크기는 작아도 실제로 한도를 넘게 풀리면 거부
        assert!(read_limited(&mut &b"abcde"[..], 1, 4).is_err());
        assert_eq!(read_limited(&mut &b"abcd"[..], 4, 4).unwrap(), b"abcd");
    }

    use super::*;

    #[test]
    fn natural_order() {
        let mut v = vec!["10.jpg", "2.jpg", "1.jpg", "B.jpg", "a.jpg", "002.jpg"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, ["1.jpg", "002.jpg", "2.jpg", "10.jpg", "a.jpg", "B.jpg"]);
    }

    /// 목록 이름/순서와, 각 항목을 저장 순서와 다른 순서로 읽어도 내용이 맞는지
    #[test]
    fn archives() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let cases: [(&str, &[(&str, &str)]); 3] = [
            ("cp949.zip", &[("만화_01.jpg", "kr1"), ("만화_02.jpg", "kr2"), ("만화_10.jpg", "kr10")]),
            // 7z는 ch10, cover, readme, ch2 순으로 저장 → 정렬 순서와 달라 커서 재시작/보관 경로를 탐
            ("rev.7z", &[("cover.jpg", "cover"), ("ch2/1.jpg", "c2"), ("ch10/1.jpg", "c10")]),
            ("nest.tar", &[("cover.jpg", "cover"), ("ch2/1.jpg", "c2"), ("ch10/1.jpg", "c10")]),
        ];
        for (file, want) in cases {
            let (src, _) = Source::open(&dir.join(file)).unwrap();
            assert!(src.entry_path(0).is_none(), "{file}");
            let names: Vec<&str> = src.entries.iter().map(|e| e.name.as_str()).collect();
            assert_eq!(names, want.iter().map(|w| w.0).collect::<Vec<_>>(), "{file}");
            let mut r = Reader::new(&src);
            for i in [0, 2, 1, 2, 0] {
                assert_eq!(r.read(i).unwrap(), want[i].1.as_bytes(), "{file} #{i}");
            }
        }
    }

    /// 각 테스트의 임시 압축파일은 읽기 핸들이 닫힌 뒤 삭제한다.
    fn with_archive(name: &str, contents: &[u8], test: impl FnOnce(&Path)) {
        let dir = std::env::temp_dir().join(format!("rustimgview-{}-{name}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, contents).unwrap();
        test(&path);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn tar_rejects_truncated_entries() {
        let mut header = tar::Header::new_gnu();
        header.set_path("page.jpg").unwrap();
        header.set_size(4);
        header.set_cksum();
        let mut archive = header.as_bytes().to_vec();
        archive.extend_from_slice(b"page");
        with_archive("missing-body.tar", &archive[..514], |path| {
            assert!(Source::open(path).is_err());
        });
        with_archive("missing-padding.tar", &archive, |path| {
            assert!(Source::open(path).is_err());
        });

        archive.resize(1024, 0);
        with_archive("complete-member.tar", &archive, |path| {
            let (src, _) = Source::open(path).unwrap();
            assert_eq!(Reader::new(&src).read(0).unwrap(), b"page");
            File::options().write(true).open(path).unwrap().set_len(514).unwrap();
            assert!(Reader::new(&src).read(0).is_err());
        });
        assert!(check_tar_range(u64::MAX - 1, 2, u64::MAX).is_err());
    }

    #[test]
    fn zip_lists_unicode_and_defers_local_header_errors() {
        use std::io::{Cursor, Write};
        use zip::write::SimpleFileOptions;

        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let stored = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("01.jpg", stored).unwrap();
        zip.write_all(b"broken").unwrap();

        let mut unicode = vec![1]; // Info-ZIP Unicode Path version
        unicode.extend_from_slice(&0x60bc30ecu32.to_le_bytes()); // CRC-32 of cafe.jpg
        unicode.extend_from_slice("café.jpg".as_bytes());
        let mut options = stored.large_file(true).into_full_options();
        options.add_extra_field(0x7075, unicode, false).unwrap();
        zip.start_file("cafe.jpg", options).unwrap();
        zip.write_all(b"usable").unwrap();

        let mut archive = zip.finish().unwrap().into_inner();
        archive[0] = 0; // first local header signature, with central directory intact
        with_archive("broken-local.zip", &archive, |path| {
            let (src, _) = Source::open(path).unwrap();
            assert_eq!(src.len(), 2);
            assert_eq!(src.entries[0].name, "01.jpg");
            assert_eq!(src.entries[1].name, "café.jpg");
            let mut reader = Reader::new(&src);
            assert!(reader.read(0).is_err());
            assert_eq!(reader.read(1).unwrap(), b"usable");
        });
    }

    #[test]
    fn entry_path_only_accepts_file_names() {
        let src = Source {
            kind: Kind::Dir,
            path: PathBuf::from("images"),
            entries: ["photo.png", "../photo.png", "sub/photo.png", ""].into_iter()
                .map(|name| Entry::named(name.into())).collect(),
        };
        assert_eq!(src.entry_path(0), Some(src.path.join("photo.png")));
        assert!((1..=4).all(|i| src.entry_path(i).is_none()));
    }

    /// 연결 묶음의 확장자는 모두 지원 확장자이고, rc 대화상자 체크박스 순서와 일치해야 함
    #[test]
    fn assoc_groups_match_rc() {
        let rc = include_str!("../assets/rustimgview.rc");
        for (i, (label, exts)) in ASSOC_GROUPS.iter().enumerate() {
            for e in *exts {
                assert!(IMAGE_EXTS.contains(e) || ARCHIVE_EXTS.contains(e), "{e}");
            }
            let line = rc.lines().find(|l| l.contains(&format!(", {},", 1000 + i))).expect(label);
            assert!(line.contains(&format!("\"{label} (")), "{line}");
        }
    }

    #[test]
    fn path_order() {
        let mut v = vec!["ch10/1.jpg", "ch2/1.jpg", "cover.jpg", "ch1/2.jpg", "ch1/10.jpg", "ch1 extra/1.jpg"];
        v.sort_by(|a, b| path_cmp(a, b));
        assert_eq!(v, ["cover.jpg", "ch1/2.jpg", "ch1/10.jpg", "ch1 extra/1.jpg", "ch2/1.jpg", "ch10/1.jpg"]);
    }
}
