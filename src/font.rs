//! 오버레이 텍스트 렌더러. 시스템 폰트를 런타임에 찾아 쓰고(번들 없음),
//! 글리프가 없을 때만 다음 폰트(CJK 등)를 지연 로드한다.

use std::collections::HashMap;
use std::path::PathBuf;

use ab_glyph::{Font, FontRef, PxScale, ScaleFont, point};

struct Glyph {
    left: i32,
    top: i32,
    w: usize,
    h: usize,
    advance: f32,
    cov: Vec<u8>,
}

pub struct Text {
    candidates: Vec<PathBuf>,
    next: usize,
    fonts: Vec<FontRef<'static>>,
    cache: HashMap<char, Glyph>,
    px: f32,
}

impl Text {
    pub fn new() -> Self {
        let mut t = Text { candidates: candidates(), next: 0, fonts: Vec::new(), cache: HashMap::new(), px: 15.0 };
        t.load_next();
        t
    }

    pub fn set_size(&mut self, px: f32) {
        if (px - self.px).abs() > 0.01 {
            self.px = px;
            self.cache.clear();
        }
    }

    fn load_next(&mut self) -> bool {
        while self.next < self.candidates.len() {
            let p = &self.candidates[self.next];
            self.next += 1;
            // mmap: CJK 폰트(~20MB)도 실제 쓰는 글리프 페이지만 메모리에 올라옴
            // SAFETY: 시스템 폰트 파일은 실행 중 바뀌지 않는다고 가정
            let Ok(map) = std::fs::File::open(p).and_then(|f| unsafe { memmap2::Mmap::map(&f) }) else { continue };
            // 로드한 폰트는 프로그램 끝까지 쓰므로 leak (최대 후보 수만큼만)
            let data: &'static [u8] = Box::leak(Box::new(map));
            if let Ok(f) = FontRef::try_from_slice_and_index(data, 0) {
                self.fonts.push(f);
                return true;
            }
        }
        false
    }

    pub fn ascent(&self) -> f32 {
        self.fonts.first().map(|f| f.as_scaled(PxScale::from(self.px)).ascent()).unwrap_or(self.px)
    }

    pub fn line_height(&self) -> f32 {
        self.fonts
            .first()
            .map(|f| {
                let s = f.as_scaled(PxScale::from(self.px));
                s.ascent() - s.descent() + s.line_gap()
            })
            .unwrap_or(self.px * 1.3)
            .ceil()
    }

    fn glyph(&mut self, c: char) -> Option<&Glyph> {
        if !self.cache.contains_key(&c) {
            let fi = loop {
                if let Some(i) = self.fonts.iter().position(|f| f.glyph_id(c).0 != 0) {
                    break Some(i);
                }
                if c.is_whitespace() || c.is_control() || !self.load_next() {
                    break None;
                }
            };
            let font = &self.fonts[fi.unwrap_or(0).min(self.fonts.len().checked_sub(1)?)];
            let scaled = font.as_scaled(PxScale::from(self.px));
            let id = font.glyph_id(c);
            let advance = scaled.h_advance(id);
            let g = match font.outline_glyph(id.with_scale_and_position(self.px, point(0.0, 0.0))) {
                Some(o) => {
                    let b = o.px_bounds();
                    let (w, h) = (b.width() as usize, b.height() as usize);
                    let mut cov = vec![0u8; w * h];
                    o.draw(|x, y, v| {
                        if let Some(p) = cov.get_mut(y as usize * w + x as usize) {
                            *p = (v * 255.0) as u8;
                        }
                    });
                    Glyph { left: b.min.x as i32, top: b.min.y as i32, w, h, advance, cov }
                }
                None => Glyph { left: 0, top: 0, w: 0, h: 0, advance, cov: Vec::new() },
            };
            self.cache.insert(c, g);
        }
        self.cache.get(&c)
    }

    pub fn measure(&mut self, s: &str) -> f32 {
        s.chars().map(|c| self.glyph(c).map(|g| g.advance).unwrap_or(0.0)).sum()
    }

    /// (x, baseline) 위치에 흰색 텍스트를 그린다.
    pub fn draw(&mut self, buf: &mut [u32], bw: usize, bh: usize, x: f32, baseline: f32, s: &str, color: u32) {
        let mut pen = x;
        for c in s.chars() {
            let Some(g) = self.glyph(c) else { continue };
            let ox = pen.round() as i32 + g.left;
            let oy = baseline.round() as i32 + g.top;
            for gy in 0..g.h {
                let y = oy + gy as i32;
                if y < 0 || y as usize >= bh {
                    continue;
                }
                for gx in 0..g.w {
                    let x = ox + gx as i32;
                    let a = g.cov[gy * g.w + gx] as u32;
                    if a == 0 || x < 0 || x as usize >= bw {
                        continue;
                    }
                    let d = &mut buf[y as usize * bw + x as usize];
                    let mix = |sh: u32| ((((color >> sh) & 0xFF) * a + ((*d >> sh) & 0xFF) * (255 - a)) / 255) << sh;
                    *d = mix(16) | mix(8) | mix(0);
                }
            }
            pen += g.advance;
        }
    }
}

fn candidates() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = Vec::new();
    #[cfg(windows)]
    {
        let win = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
        for f in ["segoeui.ttf", "malgun.ttf", "YuGothM.ttc", "msyh.ttc", "arial.ttf"] {
            v.push(PathBuf::from(&win).join("Fonts").join(f));
        }
    }
    #[cfg(target_os = "macos")]
    {
        for f in [
            "/System/Library/Fonts/SFNS.ttf",
            "/System/Library/Fonts/Helvetica.ttc",
            "/System/Library/Fonts/AppleSDGothicNeo.ttc",
            "/System/Library/Fonts/Hiragino Sans GB.ttc",
        ] {
            v.push(f.into());
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        // 기본 폰트만 fc-match로 (프로세스 실행 1회), CJK는 아래 고정 경로에서
        if let Ok(o) = std::process::Command::new("fc-match").args(["-f", "%{file}", "sans-serif"]).output() {
            if let Ok(s) = String::from_utf8(o.stdout) {
                if !s.is_empty() {
                    v.push(s.into());
                }
            }
        }
        for f in [
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/liberation/LiberationSans-Regular.ttf",
            "/usr/share/fonts/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        ] {
            v.push(f.into());
        }
    }
    let mut seen = std::collections::HashSet::new();
    v.retain(|p| seen.insert(p.clone()));
    v
}
