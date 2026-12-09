//! 이미지 소스: 폴더 또는 압축파일(zip/cbz, 7z/cb7, tar/cbt) 내부 이미지 목록.

use std::cmp::Ordering;
use std::fs::{self, File};
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};

pub const IMAGE_EXTS: &[&str] = &[
    "jpg", "jpeg", "jpe", "jfif", "png", "apng", "gif", "webp", "bmp", "dib", "tif", "tiff",
    "ico", "tga", "dds", "exr", "hdr", "pnm", "pbm", "pgm", "ppm", "pam", "qoi", "ff",
    "farbfeld", "svg", "svgz", "jxl",
];
pub const ARCHIVE_EXTS: &[&str] = &["zip", "cbz", "7z", "cb7", "tar", "cbt"];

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
    /// zip 내부 인덱스 (이름 인코딩이 깨져도 정확히 찾기 위함)
    pub index: usize,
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
                entries.insert(0, Entry { name, index: 0 });
                0
            }
        };
        Ok((Source { kind: Kind::Dir, path: dir, entries }, start))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn container_name(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    pub fn display_name(&self, i: usize) -> String {
        let Some(e) = self.entries.get(i) else { return self.container_name() };
        match self.kind {
            Kind::Dir => e.name.clone(),
            _ => format!("{} › {}", self.container_name(), e.name),
        }
    }

    /// 같은 폴더의 이전/다음 압축파일 (압축파일을 보고 있을 때만)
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
        .map(|name| Entry { name, index: 0 })
        .collect();
    v.sort_by(|a, b| natural_cmp(&a.name, &b.name));
    Ok(v)
}

fn list_archive(path: &Path, kind: Kind) -> io::Result<Vec<Entry>> {
    let mut v = Vec::new();
    match kind {
        Kind::Zip => {
            let mut z = zip::ZipArchive::new(BufReader::new(File::open(path)?)).map_err(io::Error::other)?;
            for i in 0..z.len() {
                let Ok(f) = z.by_index_raw(i) else { continue };
                let Ok(name) = f.name() else { continue };
                if !f.is_dir() && is_image(&name) {
                    v.push(Entry { name: name.into_owned(), index: i });
                }
            }
        }
        Kind::SevenZ => {
            let a = sevenz_rust2::Archive::open(path).map_err(io::Error::other)?;
            for f in &a.files {
                if !f.is_directory() && f.has_stream() && is_image(f.name()) {
                    v.push(Entry { name: f.name().to_string(), index: 0 });
                }
            }
        }
        Kind::Tar => {
            let mut t = tar::Archive::new(BufReader::new(File::open(path)?));
            for e in t.entries()? {
                let e = e?;
                if e.header().entry_type().is_file() {
                    let name = e.path()?.to_string_lossy().into_owned();
                    if is_image(&name) {
                        v.push(Entry { name, index: 0 });
                    }
                }
            }
        }
        Kind::Dir => unreachable!(),
    }
    v.sort_by(|a, b| natural_cmp(&a.name, &b.name));
    Ok(v)
}

/// 로더 스레드에서 사용하는 리더. 압축파일 핸들을 열어둔 채 재사용한다.
pub struct Reader {
    src: Source,
    zip: Option<zip::ZipArchive<BufReader<File>>>,
    sz: Option<sevenz_rust2::ArchiveReader<File>>,
}

impl Reader {
    pub fn new(src: Source) -> Self {
        Reader { src, zip: None, sz: None }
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
                let mut buf = Vec::with_capacity(f.size().min(512 << 20) as usize);
                f.read_to_end(&mut buf)?;
                Ok(buf)
            }
            Kind::SevenZ => {
                if self.sz.is_none() {
                    let r = sevenz_rust2::ArchiveReader::open(&self.src.path, sevenz_rust2::Password::empty())
                        .map_err(io::Error::other)?;
                    self.sz = Some(r);
                }
                self.sz.as_mut().unwrap().read_file(&e.name).map_err(io::Error::other)
            }
            Kind::Tar => {
                let mut t = tar::Archive::new(BufReader::new(File::open(&self.src.path)?));
                for ent in t.entries()? {
                    let mut ent = ent?;
                    if ent.path()?.to_string_lossy() == e.name {
                        let mut buf = Vec::with_capacity(ent.size().min(512 << 20) as usize);
                        ent.read_to_end(&mut buf)?;
                        return Ok(buf);
                    }
                }
                Err(io::Error::new(io::ErrorKind::NotFound, "entry not found"))
            }
        }
    }
}

/// 자연 정렬: "2.jpg" < "10.jpg", 대소문자 무시
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let take = |it: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut s = String::new();
                    while let Some(&ch) = it.peek() {
                        if !ch.is_ascii_digit() {
                            break;
                        }
                        s.push(ch);
                        it.next();
                    }
                    s
                };
                let (na, nb) = (take(&mut x), take(&mut y));
                let (ta, tb) = (na.trim_start_matches('0'), nb.trim_start_matches('0'));
                let o = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
                if o != Ordering::Equal {
                    return o;
                }
            }
            (Some(c), Some(d)) => {
                let o = c.to_lowercase().cmp(d.to_lowercase());
                if o != Ordering::Equal {
                    return o;
                }
                x.next();
                y.next();
            }
        }
    }
}
