#![cfg_attr(windows, windows_subsystem = "windows")]

mod decode;
mod font;
mod source;

use std::collections::{HashMap, VecDeque};
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use fast_image_resize as fir;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{Fullscreen, Window, WindowId};

use decode::{BG, Decoded};
use source::Source;

/// 이 픽셀 수 이하일 때만 고품질 리사이즈 결과를 캐시 (초과 시 nearest 실시간 샘플링)
const SCALE_CACHE_MAX_PX: u64 = 16_000_000;

type Loaded = Arc<Result<Decoded, String>>;

enum UserEvent {
    Loaded { generation: u64, idx: usize, img: Loaded },
}

// ───────────────────────── 백그라운드 로더 ─────────────────────────

struct LoaderState {
    queue: VecDeque<usize>,
    inflight: Option<usize>,
    stop: bool,
}

struct Loader {
    shared: Arc<(Mutex<LoaderState>, Condvar)>,
}

impl Loader {
    fn new(src: Source, generation: u64, proxy: EventLoopProxy<UserEvent>) -> Self {
        let shared = Arc::new((
            Mutex::new(LoaderState { queue: VecDeque::new(), inflight: None, stop: false }),
            Condvar::new(),
        ));
        let sh = shared.clone();
        thread::spawn(move || {
            let names: Vec<String> = src.entries.iter().map(|e| e.name.clone()).collect();
            let mut reader = source::Reader::new(src);
            loop {
                let idx = {
                    let (m, cv) = &*sh;
                    let mut st = m.lock().unwrap();
                    loop {
                        if st.stop {
                            return;
                        }
                        if let Some(i) = st.queue.pop_front() {
                            st.inflight = Some(i);
                            break i;
                        }
                        st = cv.wait(st).unwrap();
                    }
                };
                let res = reader
                    .read(idx)
                    .map_err(|e| e.to_string())
                    .and_then(|d| decode::decode(&d, &names[idx]));
                sh.0.lock().unwrap().inflight = None;
                if proxy.send_event(UserEvent::Loaded { generation, idx, img: Arc::new(res) }).is_err() {
                    return;
                }
            }
        });
        Loader { shared }
    }

    /// 대기열을 통째로 교체 (빠른 넘김 시 오래된 요청은 버려짐)
    fn request(&self, want: &[usize]) {
        let (m, cv) = &*self.shared;
        let mut st = m.lock().unwrap();
        let inflight = st.inflight;
        st.queue = want.iter().copied().filter(|&i| Some(i) != inflight).collect();
        cv.notify_one();
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        let (m, cv) = &*self.shared;
        let mut st = m.lock().unwrap();
        st.stop = true;
        st.queue.clear();
        cv.notify_one();
    }
}

// ───────────────────────── 뷰어 ─────────────────────────

#[derive(Clone, Copy, PartialEq)]
enum Zoom {
    Fit,
    FitWidth,
    Manual(f64),
}

#[derive(Clone, Copy)]
enum Place {
    Top,
    Bottom,
}

#[derive(Clone, Copy)]
struct Geo {
    s: f64,
    sw: u32,
    sh: u32,
    ww: u32,
    wh: u32,
}

struct App {
    proxy: EventLoopProxy<UserEvent>,
    window: Option<Rc<Window>>,
    surface: Option<softbuffer::Surface<Rc<Window>, Rc<Window>>>,
    src: Source,
    cur: usize,
    generation: u64,
    loader: Option<Loader>,
    cache: HashMap<usize, Loaded>,
    shown: Option<(usize, Loaded)>,
    zoom: Zoom,
    ox: f64,
    oy: f64,
    place: Option<Place>,
    scaled: Option<((u64, usize, u32, u32), Vec<u32>)>,
    resizer: fir::Resizer,
    info: bool,
    help: bool,
    text: font::Text,
    cursor: (f64, f64),
    drag: Option<(f64, f64)>,
    mods: ModifiersState,
    wheel_acc: f64,
    last_geo: Option<Geo>,
    status: Option<String>,
}

impl App {
    fn new(proxy: EventLoopProxy<UserEvent>, path: PathBuf) -> Self {
        let mut app = App {
            proxy,
            window: None,
            surface: None,
            src: Source { kind: source::Kind::Dir, path: PathBuf::new(), entries: Vec::new() },
            cur: 0,
            generation: 0,
            loader: None,
            cache: HashMap::new(),
            shown: None,
            zoom: Zoom::Fit,
            ox: 0.0,
            oy: 0.0,
            place: None,
            scaled: None,
            resizer: fir::Resizer::new(),
            info: true,
            help: false,
            text: font::Text::new(),
            cursor: (0.0, 0.0),
            drag: None,
            mods: ModifiersState::empty(),
            wheel_acc: 0.0,
            last_geo: None,
            status: None,
        };
        app.open(path);
        app
    }

    fn open(&mut self, path: PathBuf) {
        match Source::open(&path) {
            Ok((src, start)) => {
                self.generation += 1;
                self.loader = None; // 이전 로더 정지
                self.loader = Some(Loader::new(src.clone(), self.generation, self.proxy.clone()));
                self.src = src;
                self.cache.clear();
                self.shown = None;
                self.scaled = None;
                self.cur = start;
                self.place = Some(Place::Top);
                self.status = None;
                self.request();
                self.update_title();
            }
            Err(e) => self.status = Some(format!("{}: {e}", path.display())),
        }
        self.redraw();
    }

    fn request(&mut self) {
        let n = self.src.len();
        if n == 0 {
            return;
        }
        let lo = self.cur.saturating_sub(1);
        let hi = (self.cur + 1).min(n - 1);
        self.cache.retain(|&i, _| i >= lo && i <= hi);
        let want: Vec<usize> = [self.cur, self.cur + 1, self.cur.wrapping_sub(1)]
            .into_iter()
            .filter(|&i| i < n && !self.cache.contains_key(&i))
            .collect();
        if let Some(l) = &self.loader {
            l.request(&want);
        }
    }

    fn go(&mut self, idx: isize, place: Place) {
        let n = self.src.len() as isize;
        if n == 0 {
            return;
        }
        let idx = idx.clamp(0, n - 1) as usize;
        if idx == self.cur {
            return;
        }
        self.cur = idx;
        self.place = Some(place);
        self.wheel_acc = 0.0;
        self.request();
        self.update_title();
        self.redraw();
    }

    fn step(&mut self, d: isize) {
        self.go(self.cur as isize + d, Place::Top);
    }

    fn update_title(&self) {
        if let Some(w) = &self.window {
            w.set_title(&format!("{} - lustimgview", self.src.display_name(self.cur)));
        }
    }

    fn redraw(&self) {
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }

    fn current(&self) -> Option<&Decoded> {
        self.shown.as_ref().and_then(|(_, r)| r.as_ref().as_ref().ok())
    }

    fn scale_for(&self, iw: u32, ih: u32, ww: u32, wh: u32) -> f64 {
        let (fx, fy) = (ww as f64 / iw as f64, wh as f64 / ih as f64);
        match self.zoom {
            Zoom::Fit => fx.min(fy),
            Zoom::FitWidth => fx,
            Zoom::Manual(s) => s,
        }
    }

    fn geometry(&mut self, iw: u32, ih: u32, ww: u32, wh: u32) -> Geo {
        let s = self.scale_for(iw, ih, ww, wh);
        let sw = ((iw as f64 * s).round() as u32).max(1);
        let sh = ((ih as f64 * s).round() as u32).max(1);
        self.ox = if sw <= ww { 0.0 } else { self.ox.clamp(0.0, (sw - ww) as f64) };
        self.oy = if sh <= wh { 0.0 } else { self.oy.clamp(0.0, (sh - wh) as f64) };
        Geo { s, sw, sh, ww, wh }
    }

    /// 화면 좌표 → 스케일된 이미지 좌표 기준 원점 오프셋 (중앙정렬 포함)
    fn view_origin(&self, g: &Geo) -> (f64, f64) {
        let x = if g.sw <= g.ww { -(((g.ww - g.sw) / 2) as f64) } else { self.ox };
        let y = if g.sh <= g.wh { -(((g.wh - g.sh) / 2) as f64) } else { self.oy };
        (x, y)
    }

    fn zoom_by(&mut self, f: f64, anchor: Option<(f64, f64)>) {
        let Some(g) = self.last_geo else { return };
        let (ax, ay) = anchor.unwrap_or((g.ww as f64 / 2.0, g.wh as f64 / 2.0));
        let (vx, vy) = self.view_origin(&g);
        let (ix, iy) = ((vx + ax) / g.s, (vy + ay) / g.s);
        let ns = (g.s * f).clamp(0.02, 32.0);
        self.zoom = Zoom::Manual(ns);
        self.ox = ix * ns - ax;
        self.oy = iy * ns - ay;
        self.redraw();
    }

    fn set_zoom(&mut self, z: Zoom) {
        self.zoom = z;
        self.redraw();
    }

    /// 세로 스크롤. 움직였으면 true
    fn scroll(&mut self, dy: f64) -> bool {
        let Some(g) = self.last_geo else { return false };
        if g.sh <= g.wh {
            return false;
        }
        let max = (g.sh - g.wh) as f64;
        let ny = (self.oy + dy).clamp(0.0, max);
        let moved = (ny - self.oy).abs() > 0.5;
        self.oy = ny;
        if moved {
            self.redraw();
        }
        moved
    }

    fn page(&mut self, forward: bool) {
        let wh = self.last_geo.map(|g| g.wh as f64).unwrap_or(0.0);
        if forward {
            if !self.scroll(wh * 0.9) {
                self.go(self.cur as isize + 1, Place::Top);
            }
        } else if !self.scroll(-wh * 0.9) {
            self.go(self.cur as isize - 1, Place::Bottom);
        }
    }

    fn wheel(&mut self, dy_px: f64) {
        // dy_px > 0: 아래로
        let wh = self.last_geo.map(|g| g.wh as f64).unwrap_or(0.0);
        if self.scroll(dy_px) {
            self.wheel_acc = 0.0;
            return;
        }
        self.wheel_acc += dy_px;
        let th = (wh * 0.1).max(60.0);
        if self.wheel_acc >= th {
            self.go(self.cur as isize + 1, Place::Top);
        } else if self.wheel_acc <= -th {
            self.go(self.cur as isize - 1, Place::Bottom);
        }
    }

    fn toggle_fullscreen(&self) {
        if let Some(w) = &self.window {
            w.set_fullscreen(if w.fullscreen().is_some() { None } else { Some(Fullscreen::Borderless(None)) });
        }
    }

    fn key(&mut self, el: &ActiveEventLoop, ev: KeyEvent) {
        let shift = self.mods.shift_key();
        let jump = if shift { 10 } else { 1 };
        match ev.logical_key.as_ref() {
            Key::Named(NamedKey::ArrowRight) | Key::Character("l" | "n") => self.step(jump),
            Key::Named(NamedKey::ArrowLeft) | Key::Character("h" | "p") => self.step(-jump),
            Key::Named(NamedKey::Backspace) => self.step(-1),
            Key::Named(NamedKey::ArrowDown) | Key::Character("j") => {
                let wh = self.last_geo.map(|g| g.wh as f64).unwrap_or(0.0);
                self.scroll(wh * 0.15);
            }
            Key::Named(NamedKey::ArrowUp) | Key::Character("k") => {
                let wh = self.last_geo.map(|g| g.wh as f64).unwrap_or(0.0);
                self.scroll(-wh * 0.15);
            }
            Key::Named(NamedKey::Space) => self.page(!shift),
            Key::Named(NamedKey::PageDown) => self.page(true),
            Key::Named(NamedKey::PageUp) => self.page(false),
            Key::Named(NamedKey::Home) | Key::Character("g") => self.go(0, Place::Top),
            Key::Named(NamedKey::End) | Key::Character("G") => self.go(isize::MAX, Place::Top),
            Key::Character("+" | "=") => self.zoom_by(1.25, None),
            Key::Character("-" | "_") => self.zoom_by(0.8, None),
            Key::Character("0") => self.set_zoom(Zoom::Fit),
            Key::Character("w") => self.set_zoom(Zoom::FitWidth),
            Key::Character("1") => self.set_zoom(Zoom::Manual(1.0)),
            Key::Character("f") | Key::Named(NamedKey::F11 | NamedKey::Enter) => self.toggle_fullscreen(),
            Key::Character("i") => {
                self.info = !self.info;
                self.redraw();
            }
            Key::Character("?") | Key::Named(NamedKey::F1) => {
                self.help = !self.help;
                self.redraw();
            }
            Key::Character("]") => self.sibling(1),
            Key::Character("[") => self.sibling(-1),
            Key::Named(NamedKey::Escape) => {
                if self.window.as_ref().is_some_and(|w| w.fullscreen().is_some()) {
                    self.toggle_fullscreen();
                } else {
                    el.exit();
                }
            }
            Key::Character("q") => el.exit(),
            _ => {}
        }
    }

    fn sibling(&mut self, d: isize) {
        if let Some(p) = self.src.sibling_archive(d) {
            self.open(p);
        }
    }

    // ───────────── 렌더링 ─────────────

    fn draw(&mut self) {
        let Some(win) = self.window.clone() else { return };
        let size = win.inner_size();
        let (Some(nw), Some(nh)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else { return };
        let (ww, wh) = (size.width, size.height);

        // 현재 인덱스가 로드됐으면 표시 이미지 교체
        if let Some(img) = self.cache.get(&self.cur) {
            if self.shown.as_ref().map(|(i, _)| *i) != Some(self.cur) {
                self.shown = Some((self.cur, img.clone()));
                if let Some(p) = self.place.take() {
                    self.ox = 0.0;
                    self.oy = match p {
                        Place::Top => 0.0,
                        Place::Bottom => f64::MAX,
                    };
                }
            }
        }

        let mut frame = std::mem::take(&mut self.scaled);
        let geo = self.current().map(|d| (d.w, d.h)).map(|(iw, ih)| self.geometry(iw, ih, ww, wh));
        self.last_geo = geo;

        let Some(surface) = self.surface.as_mut() else { return };
        if surface.resize(nw, nh).is_err() {
            return;
        }
        let Ok(mut buf) = surface.buffer_mut() else { return };
        buf.fill(BG);

        let generation = self.generation;
        if let (Some(g), Some((idx, img))) = (geo, self.shown.as_ref()) {
            if let Ok(d) = img.as_ref() {
                let (vx, vy) = {
                    let x = if g.sw <= ww { -(((ww - g.sw) / 2) as i64) } else { self.ox as i64 };
                    let y = if g.sh <= wh { -(((wh - g.sh) / 2) as i64) } else { self.oy as i64 };
                    (x, y)
                };
                // 화면에 그릴 영역
                let dx0 = (-vx).max(0) as usize;
                let dy0 = (-vy).max(0) as usize;
                let sx0 = vx.max(0) as usize;
                let sy0 = vy.max(0) as usize;
                let cw = (g.sw as usize - sx0).min(ww as usize - dx0);
                let ch = (g.sh as usize - sy0).min(wh as usize - dy0);
                let ww = ww as usize;

                let direct = g.sw == d.w && g.sh == d.h;
                let cacheable = (g.sw as u64) * (g.sh as u64) <= SCALE_CACHE_MAX_PX;
                if direct || cacheable {
                    let src: &[u32] = if direct {
                        &d.px
                    } else {
                        let key = (generation, *idx, g.sw, g.sh);
                        if frame.as_ref().map(|(k, _)| *k) != Some(key) {
                            frame = Some((key, resize(&mut self.resizer, d, g.sw, g.sh)));
                        }
                        &frame.as_ref().unwrap().1
                    };
                    let stride = g.sw as usize;
                    for y in 0..ch {
                        let s = (sy0 + y) * stride + sx0;
                        let t = (dy0 + y) * ww + dx0;
                        buf[t..t + cw].copy_from_slice(&src[s..s + cw]);
                    }
                } else {
                    // 아주 큰 확대: nearest 실시간 샘플링 (메모리 절약)
                    let xmap: Vec<usize> = (0..cw)
                        .map(|i| (((sx0 + i) as f64 + 0.5) / g.s).min(d.w as f64 - 1.0) as usize)
                        .collect();
                    for y in 0..ch {
                        let sy = (((sy0 + y) as f64 + 0.5) / g.s).min(d.h as f64 - 1.0) as usize;
                        let row = &d.px[sy * d.w as usize..];
                        let t = (dy0 + y) * ww + dx0;
                        for (o, &sx) in buf[t..t + cw].iter_mut().zip(&xmap) {
                            *o = row[sx];
                        }
                    }
                }
            }
        }
        self.scaled = frame;

        // 오버레이
        let scale = win.scale_factor() as f32;
        self.text.set_size(14.0 * scale);
        let mut lines: Vec<String> = Vec::new();
        if let Some(s) = &self.status {
            lines.push(s.clone());
        }
        let n = self.src.len();
        if n == 0 {
            lines.push(format!("{} — no images", self.src.container_name()));
        } else if self.info {
            lines.push(self.src.display_name(self.cur));
            let loading = self.shown.as_ref().map(|(i, _)| *i) != Some(self.cur);
            match self.shown.as_ref().map(|(_, r)| r.as_ref()) {
                Some(Ok(d)) => {
                    let ext = source::ext_of(&self.src.entries[self.cur.min(n - 1)].name).to_uppercase();
                    let fmt = if d.format == ext || (d.format == "JPEG" && ext == "JPG") {
                        d.format.clone()
                    } else {
                        format!("{} ({ext})", d.format)
                    };
                    lines.push(format!(
                        "{} × {}  ·  {:.2} MP  ·  {}  ·  {}",
                        d.w,
                        d.h,
                        d.w as f64 * d.h as f64 / 1e6,
                        human_size(d.bytes),
                        fmt
                    ));
                }
                Some(Err(e)) => lines.push(format!("error: {e}")),
                None => {}
            }
            let zoom = match self.zoom {
                Zoom::Fit => "fit",
                Zoom::FitWidth => "fit width",
                Zoom::Manual(_) => "manual",
            };
            let pct = geo.map(|g| format!("{:.0}%", g.s * 100.0)).unwrap_or_default();
            lines.push(format!(
                "{} / {}  ·  {pct} ({zoom}){}",
                self.cur + 1,
                n,
                if loading { "  ·  loading…" } else { "" }
            ));
        }
        let (ww, wh) = (ww as usize, wh as usize);
        if !lines.is_empty() {
            draw_box(&mut self.text, &mut buf, ww, wh, &lines, scale, false);
        }
        if self.help {
            let help: Vec<String> = HELP.iter().map(|s| s.to_string()).collect();
            draw_box(&mut self.text, &mut buf, ww, wh, &help, scale, true);
        }
        win.pre_present_notify();
        let _ = buf.present();
    }
}

const HELP: &[&str] = &[
    "→ / l / n        next   (Shift: +10)",
    "← / h / p / BS   previous",
    "Space / PgDn     scroll down, then next",
    "Shift+Space/PgUp scroll up, then previous",
    "↑ ↓ / j k        scroll",
    "Home End / g G   first / last",
    "+ / -            zoom (Ctrl+wheel)",
    "0 / w / 1        fit / fit width / 100%",
    "[ / ]            previous / next archive",
    "f / Enter / F11  fullscreen",
    "i                info overlay",
    "q / Esc          quit",
];

fn draw_box(text: &mut font::Text, buf: &mut [u32], ww: usize, wh: usize, lines: &[String], scale: f32, top: bool) {
    let pad = (8.0 * scale).round();
    let margin = (10.0 * scale).round();
    let lh = text.line_height();
    let tw = lines.iter().map(|l| text.measure(l)).fold(0.0f32, f32::max);
    let bw = ((tw + pad * 2.0).ceil() as usize).min(ww.saturating_sub(margin as usize));
    let bh = ((lh * lines.len() as f32 + pad * 2.0).ceil() as usize).min(wh);
    let x0 = margin as usize;
    let y0 = if top { margin as usize } else { wh.saturating_sub(bh + margin as usize) };
    for y in y0..(y0 + bh).min(wh) {
        for p in &mut buf[y * ww + x0.min(ww)..y * ww + (x0 + bw).min(ww)] {
            *p = ((*p >> 2) & 0x3F3F3F) + 0x0A0A0A; // 어둡게
        }
    }
    let asc = text.ascent();
    for (i, l) in lines.iter().enumerate() {
        let base = y0 as f32 + pad + lh * i as f32 + asc;
        let color = if i == 0 && !top { 0xFFFFFF } else { 0xD0D0D0 };
        text.draw(buf, ww, wh, x0 as f32 + pad, base, l, color);
    }
}

fn resize(resizer: &mut fir::Resizer, d: &Decoded, sw: u32, sh: u32) -> Vec<u32> {
    let mut out = vec![0u32; sw as usize * sh as usize];
    let src = fir::images::ImageRef::new(d.w, d.h, bytemuck::cast_slice(&d.px), fir::PixelType::U8x4).unwrap();
    let mut dst =
        fir::images::Image::from_slice_u8(sw, sh, bytemuck::cast_slice_mut(&mut out), fir::PixelType::U8x4).unwrap();
    let alg = if sw < d.w {
        fir::ResizeAlg::Convolution(fir::FilterType::CatmullRom)
    } else {
        fir::ResizeAlg::Convolution(fir::FilterType::Bilinear)
    };
    let opts = fir::ResizeOptions::new().resize_alg(alg).use_alpha(false);
    let _ = resizer.resize(&src, &mut dst, &opts);
    out
}

fn human_size(b: u64) -> String {
    let b = b as f64;
    if b < 1024.0 {
        format!("{b} B")
    } else if b < 1024.0 * 1024.0 {
        format!("{:.1} KB", b / 1024.0)
    } else {
        format!("{:.2} MB", b / 1024.0 / 1024.0)
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = Window::default_attributes()
            .with_title("lustimgview")
            .with_inner_size(LogicalSize::new(1100.0, 1300.0));
        #[cfg(all(unix, not(target_os = "macos")))]
        let attrs = {
            use winit::platform::wayland::WindowAttributesExtWayland;
            attrs.with_name("lustimgview", "lustimgview")
        };
        let win = Rc::new(el.create_window(attrs).expect("window"));
        let ctx = softbuffer::Context::new(win.clone()).expect("softbuffer context");
        self.surface = Some(softbuffer::Surface::new(&ctx, win.clone()).expect("softbuffer surface"));
        self.window = Some(win);
        self.update_title();
        self.redraw();
    }

    fn user_event(&mut self, _el: &ActiveEventLoop, ev: UserEvent) {
        let UserEvent::Loaded { generation, idx, img } = ev;
        if generation != self.generation {
            return;
        }
        if idx + 1 >= self.cur && idx <= self.cur + 1 {
            self.cache.insert(idx, img);
        }
        if idx == self.cur {
            self.redraw();
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, ev: WindowEvent) {
        match ev {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::RedrawRequested => self.draw(),
            WindowEvent::Resized(_) => self.redraw(),
            WindowEvent::ModifiersChanged(m) => self.mods = m.state(),
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => self.key(el, event),
            WindowEvent::DroppedFile(p) => self.open(p),
            WindowEvent::MouseWheel { delta, .. } => {
                let wh = self.last_geo.map(|g| g.wh as f64).unwrap_or(800.0);
                let dy = match delta {
                    MouseScrollDelta::LineDelta(_, y) => -(y as f64) * wh * 0.15,
                    MouseScrollDelta::PixelDelta(PhysicalPosition { y, .. }) => -y,
                };
                if self.mods.control_key() {
                    self.zoom_by(if dy < 0.0 { 1.25 } else { 0.8 }, Some(self.cursor));
                } else {
                    self.wheel(dy);
                }
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                self.drag = (state == ElementState::Pressed).then_some(self.cursor);
            }
            WindowEvent::CursorMoved { position, .. } => {
                let p = (position.x, position.y);
                if let Some((lx, ly)) = self.drag {
                    self.ox -= p.0 - lx;
                    self.oy -= p.1 - ly;
                    self.drag = Some(p);
                    self.redraw();
                }
                self.cursor = p;
            }
            _ => {}
        }
    }
}

fn main() {
    let path = std::env::args_os().nth(1).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    let el = EventLoop::<UserEvent>::with_user_event().build().expect("event loop");
    el.set_control_flow(ControlFlow::Wait);
    let mut app = App::new(el.create_proxy(), path);
    el.run_app(&mut app).expect("run");
}
