use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::ptr::null;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use fast_image_resize as fir;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Gdi::InvalidateRect;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    VK_1, VK_2, VK_3, VK_A, VK_ADD, VK_BACK, VK_C, VK_D, VK_DELETE, VK_DOWN, VK_E, VK_END,
    VK_ESCAPE, VK_F, VK_F1, VK_F11, VK_G, VK_H, VK_HOME, VK_I, VK_J, VK_K, VK_L, VK_LEFT, VK_N,
    VK_NEXT, VK_NUMPAD1, VK_NUMPAD2, VK_NUMPAD3, VK_OEM_2, VK_OEM_4, VK_OEM_6, VK_OEM_MINUS,
    VK_OEM_PERIOD, VK_OEM_PLUS, VK_P, VK_PRIOR, VK_Q, VK_RETURN, VK_RIGHT, VK_S, VK_SPACE,
    VK_SUBTRACT, VK_UP, VK_W, VK_X,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    PostMessageW, SW_SHOWMAXIMIZED, SetWindowTextW, WINDOWPLACEMENT, WM_APP,
};

use crate::decode::{BG, Decoded};
use crate::settings::Settings;
use crate::source::{self, Source};
use crate::window::{dpi_scale, w};
use crate::{
    CLICK_DISTANCE, Click, DOUBLE_CLICK_TIME, Job, ZOOM_SETTLE, Zoom, cancel_full_jobs, decode,
    enqueue_full_job, fast_resize_active, fill_outside, font, format_label, neighbor_pages, next_page_uses_fit,
    replace_fit_jobs, win, zoom_settle_tick,
};

const SCALE_CACHE_MAX_PX: u64 = 16_000_000;

type Loaded = Arc<Result<Decoded, String>>;

pub enum UserEvent {
    Loaded { generation: u64, idx: usize, img: Loaded, full: Option<u64> },
}

#[derive(Clone)]
pub struct EventProxy {
    pub tx: mpsc::Sender<UserEvent>,
    pub hwnd: Arc<AtomicIsize>,
}

impl EventProxy {
    fn send_event(&self, ev: UserEvent) -> Result<(), mpsc::SendError<UserEvent>> {
        self.tx.send(ev)?;
        let hwnd = self.hwnd.load(Ordering::Acquire);
        if hwnd != 0 {
            // SAFETY: 살아 있는 창 핸들에 빈 알림 메시지만 게시함 (포인터 전달 없음)
            unsafe { PostMessageW(hwnd, WM_APP, 0, 0) };
        }
        Ok(())
    }
}

struct LoaderState {
    queue: VecDeque<Job>,
    inflight: Option<Job>,
    viewport: Option<(u32, u32)>,
    fit: bool,
    stale: bool,
    stop: bool,
}

struct Loader {
    shared: Arc<(Mutex<LoaderState>, Condvar)>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Loader {
    fn new(
        src: Source,
        generation: u64,
        viewport: Option<(u32, u32)>,
        fit: bool,
        proxy: EventProxy,
    ) -> Self {
        let shared = Arc::new((
            Mutex::new(LoaderState {
                queue: VecDeque::new(),
                inflight: None,
                viewport,
                fit,
                stale: false,
                stop: false,
            }),
            Condvar::new(),
        ));
        let sh = shared.clone();
        let handle = thread::spawn(move || {
            let mut reader = source::Reader::new(&src);
            loop {
                let (idx, full) = {
                    let (m, cv) = &*sh;
                    let mut st = m.lock().unwrap();
                    loop {
                        if st.stop {
                            return;
                        }
                        if let Some(i) = st.queue.pop_front() {
                            st.inflight = Some(i);
                            st.stale = false;
                            break i;
                        }
                        st = cv.wait(st).unwrap();
                    }
                };
                let name = &src.entries[idx].name;
                let read = reader.read_sized(idx);
                {
                    let mut st = sh.0.lock().unwrap();
                    if st.stale || st.stop {
                        st.inflight = None;
                        continue;
                    }
                }
                let res = read.map_err(|e| e.to_string()).and_then(|(d, size)| {
                    let mut img = match full {
                        Some(_) => decode::decode(d, name),
                        None if sh.0.lock().unwrap().fit => {
                            decode::decode_fit(d, name, || sh.0.lock().unwrap().viewport)
                        }
                        None => decode::decode(d, name),
                    }?;
                    img.bytes = size;
                    Ok(img)
                });
                sh.0.lock().unwrap().inflight = None;
                if proxy
                    .send_event(UserEvent::Loaded { generation, idx, img: Arc::new(res), full })
                    .is_err()
                {
                    return;
                }
            }
        });
        Loader { shared, handle: Some(handle) }
    }

    fn request(&self, want: &[usize]) {
        let (m, cv) = &*self.shared;
        let mut st = m.lock().unwrap();
        let inflight = st.inflight;
        st.stale = !replace_fit_jobs(&mut st.queue, inflight, want);
        cv.notify_one();
    }

    fn request_full(&self, idx: usize, id: u64) {
        let (m, cv) = &*self.shared;
        let mut st = m.lock().unwrap();
        let inflight = st.inflight;
        st.stale |= !enqueue_full_job(&mut st.queue, inflight, idx, id);
        cv.notify_one();
    }

    fn cancel_full(&self) {
        let mut st = self.shared.0.lock().unwrap();
        let inflight = st.inflight;
        st.stale |= !cancel_full_jobs(&mut st.queue, inflight);
    }

    fn set_viewport(&self, v: (u32, u32)) {
        let (m, cv) = &*self.shared;
        m.lock().unwrap().viewport = Some(v);
        cv.notify_one();
    }

    fn set_fit(&self, fit: bool) {
        self.shared.0.lock().unwrap().fit = fit;
    }

    fn stop(&self) {
        let (m, cv) = &*self.shared;
        let mut st = m.lock().unwrap();
        st.stop = true;
        st.queue.clear();
        cv.notify_one();
    }

    fn join(mut self) {
        self.stop();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Player {
    rx: mpsc::Receiver<(usize, Vec<u32>, Duration)>,
    frame: Option<Vec<u32>>,
    frame_no: usize,
    total: Option<usize>,
    deadline: Instant,
    paused: bool,
    serial: u64,
}

impl Player {
    fn start(a: &decode::Anim) -> Self {
        let (tx, rx) = mpsc::sync_channel(1);
        let (fmt, data) = (a.format, a.data.clone());
        thread::spawn(move || {
            let mut skip_first = true;
            loop {
                let Ok(frames) = decode::frames(fmt, data.clone()) else { return };
                let mut n = 0;
                for (i, f) in frames.enumerate() {
                    let Ok(f) = f else { break };
                    n += 1;
                    if skip_first {
                        skip_first = false;
                        continue;
                    }
                    let delay = decode::frame_delay(&f);
                    let px = decode::rgba_to_px(f.into_buffer().as_raw());
                    if tx.send((i, px, delay)).is_err() {
                        return;
                    }
                }
                if n < 2 {
                    return;
                }
            }
        });
        Player {
            rx,
            frame: None,
            frame_no: 0,
            total: None,
            deadline: Instant::now() + a.first_delay,
            paused: false,
            serial: 0,
        }
    }

    fn tick(&mut self, now: Instant) -> bool {
        if self.paused || now < self.deadline {
            return false;
        }
        match self.rx.try_recv() {
            Ok((i, px, delay)) => {
                if i == 0 && self.total.is_none() {
                    self.total = Some(self.frame_no + 1);
                }
                self.frame_no = i;
                self.frame = Some(px);
                self.serial += 1;
                let next = self.deadline + delay;
                self.deadline = if next < now { now + delay } else { next };
                true
            }
            Err(mpsc::TryRecvError::Empty) => {
                self.deadline = now + Duration::from_millis(5);
                false
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.paused = true;
                false
            }
        }
    }

    fn pixels(&self, count: usize) -> Option<(&[u32], u64)> {
        self.frame.as_deref().filter(|px| px.len() == count).map(|px| (px, self.serial))
    }
}

#[derive(Clone, Copy)]
enum Place {
    Top,
    Bottom,
}

struct ZoomAnim {
    s0: f64,
    s1: f64,
    start: Instant,
    p: (f64, f64),
    a: (f64, f64),
    end_mode: Zoom,
}

const ZOOM_DUR: Duration = Duration::from_millis(110);
const SCROLL_DUR: Duration = Duration::from_millis(110);

struct ScrollAnim {
    x: bool,
    from: f64,
    to: f64,
    start: Instant,
}

fn ease(t: f64) -> f64 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(4)
}
const FRAME_MIN: Duration = Duration::from_millis(8);
const STARTUP_WAIT: Duration = Duration::from_millis(100);
const TOAST_DUR: Duration = Duration::from_millis(1500);
const DOT_STEP: Duration = Duration::from_millis(300);

#[derive(Default)]
enum LeftButton {
    #[default]
    Up,
    Pressed(Click),
    Dragging,
}

#[derive(Clone, Copy)]
struct Geo {
    s: f64,
    sw: u32,
    sh: u32,
    ww: u32,
    wh: u32,
}

enum Startup {
    Waiting(Instant),
    Loading,
    Done,
}

pub enum TickResult {
    ShowInitial,
    Wait(Option<Instant>),
}

pub enum WinAction {
    ToggleFullscreen,
    Close,
    Delete { permanent: bool },
    ContextMenu,
    Preferences,
}

pub struct App {
    proxy: EventProxy,
    startup: Startup,
    pub hwnd: HWND,
    pub framebuf: Vec<u32>,
    pub fb_size: (u32, u32),
    pub dirty: bool,
    pub fullscreen: bool,
    pub saved_placement: Option<WINDOWPLACEMENT>,
    pub resizing: bool,
    pub resized_during_drag: bool,
    src: Source,
    cur: usize,
    generation: u64,
    loader: Option<Loader>,
    viewport: Option<(u32, u32)>,
    cache: HashMap<usize, Loaded>,
    full: Option<(usize, u64, Option<Loaded>)>,
    req_id: u64,
    shown: Option<(usize, Loaded)>,
    anim: Option<Player>,
    zoom: Zoom,
    ox: f64,
    oy: f64,
    place: Option<Place>,
    scaled: Option<((u64, usize, u32, u32, u64, u32), Vec<u32>)>,
    resizer: fir::Resizer,
    pub settings: Settings,
    help: bool,
    text: font::Text,
    cursor: (f64, f64),
    left_button: LeftButton,
    last_click: Option<Click>,
    wheel_acc: f64,
    last_geo: Option<Geo>,
    zoom_anim: Option<ZoomAnim>,
    pub zoom_settle: Option<Instant>,
    scroll_anim: Option<ScrollAnim>,
    last_frame: Instant,
    status: Option<String>,
    copy_pending: Option<Instant>,
    toast: Option<(String, Instant)>,
}

impl App {
    pub fn new(proxy: EventProxy, path: PathBuf, monitor_size: Option<(u32, u32)>) -> Self {
        let settings = Settings::load();
        let win_est = settings.view_width.zip(settings.view_height).unwrap_or((
            (settings.window_width * 2.0) as u32,
            (settings.window_height * 2.0) as u32,
        ));
        let viewport = Some(match monitor_size {
            Some((mw, mh)) => (win_est.0.max(mw), win_est.1.max(mh)),
            None => win_est,
        });
        let mut app = App {
            proxy,
            startup: Startup::Waiting(Instant::now() + STARTUP_WAIT),
            hwnd: 0,
            framebuf: Vec::new(),
            fb_size: (0, 0),
            dirty: true,
            fullscreen: false,
            saved_placement: None,
            resizing: false,
            resized_during_drag: false,
            src: Source { kind: source::Kind::Dir, path: PathBuf::new(), entries: Vec::new() },
            cur: 0,
            generation: 0,
            loader: None,
            viewport,
            cache: HashMap::new(),
            full: None,
            req_id: 0,
            shown: None,
            anim: None,
            zoom: Zoom::Fit,
            ox: 0.0,
            oy: 0.0,
            place: None,
            scaled: None,
            resizer: fir::Resizer::new(),
            settings,
            help: false,
            text: font::Text::new(),
            cursor: (0.0, 0.0),
            left_button: LeftButton::Up,
            last_click: None,
            wheel_acc: 0.0,
            last_geo: None,
            zoom_anim: None,
            zoom_settle: None,
            scroll_anim: None,
            last_frame: Instant::now(),
            status: None,
            copy_pending: None,
            toast: None,
        };
        app.open(path);
        app
    }

    pub fn is_waiting(&self) -> bool {
        matches!(self.startup, Startup::Waiting(_))
    }

    pub fn is_grabbing(&self) -> bool {
        !matches!(self.left_button, LeftButton::Up)
    }

    pub fn open(&mut self, path: PathBuf) {
        match Source::open(&path) {
            Ok((src, start)) => {
                self.src = src;
                self.reload_source(start);
            }
            Err(e) => self.status = Some(format!("{}: {e}", path.display())),
        }
        self.redraw();
    }

    fn reload_source(&mut self, start: usize) {
        self.finish_zoom();
        self.generation += 1;
        self.loader = None;
        self.loader = Some(Loader::new(
            self.src.clone(),
            self.generation,
            self.viewport,
            self.decode_as_fit(),
            self.proxy.clone(),
        ));
        self.cache.clear();
        self.full = None;
        self.shown = None;
        self.anim = None;
        self.scaled = None;
        self.last_geo = None;
        self.zoom_settle = None;
        self.scroll_anim = None;
        self.last_click = None;
        self.cur = start;
        self.place = Some(Place::Top);
        self.status = None;
        self.request();
        self.update_title();
    }

    fn request(&mut self) {
        self.copy_pending = None;
        if let Some((old, ..)) = self.full.take() {
            if let (Some((i, _)), Some(r)) = (&self.shown, self.cache.get(&old)) {
                if *i == old {
                    self.shown = Some((old, r.clone()));
                }
            }
        }
        let n = self.src.len();
        if n == 0 {
            if let Some(l) = &self.loader {
                l.cancel_full();
            }
            return;
        }
        let near = neighbor_pages(self.cur, n);
        self.cache.retain(|i, _| near.contains(i));
        let want: Vec<usize> = near.into_iter().filter(|i| !self.cache.contains_key(i)).collect();
        if let Some(l) = &self.loader {
            l.request(&want);
        }
    }

    fn go(&mut self, idx: isize, place: Place) {
        let n = self.src.len() as isize;
        if n == 0 {
            return;
        }
        let idx = idx.rem_euclid(n) as usize;
        if idx == self.cur {
            return;
        }
        self.finish_zoom();
        self.zoom_settle = None;
        self.scroll_anim = None;
        self.last_click = None;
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

    fn side(&mut self, d: isize) {
        let ww = self.last_geo.map(|g| g.ww as f64).unwrap_or(0.0);
        if d.abs() > 1 || !self.scroll_axis(true, d.signum() as f64 * ww * 0.15, true) {
            self.step(d);
        }
    }

    pub fn update_title(&self) {
        if self.hwnd != 0 {
            let title = w(&format!("{} - rustimgview", self.src.display_name(self.cur)));
            // SAFETY: 유효한 HWND와 NUL 종료 UTF-16 문자열. WM_SETTEXT는 DefWindowProcW로 직행해 재진입 안전
            unsafe { SetWindowTextW(self.hwnd, title.as_ptr()) };
        }
    }

    pub fn redraw(&mut self) {
        self.dirty = true;
        if self.hwnd != 0 && !self.is_waiting() {
            // SAFETY: 클라이언트 영역을 무효화해 다음 WM_PAINT에서 갱신 (배경 지우기 안 함)
            unsafe { InvalidateRect(self.hwnd, null(), 0) };
        }
    }

    pub fn set_viewport(&mut self, w: u32, h: u32) {
        if w > 0 && h > 0 {
            self.viewport = Some((w, h));
            if let Some(l) = &self.loader {
                l.set_viewport((w, h));
            }
        }
    }

    fn decode_as_fit(&self) -> bool {
        let zoom = self.zoom_anim.as_ref().map_or(self.zoom, |z| z.end_mode);
        next_page_uses_fit(zoom, self.settings.reset_zoom_on_navigation)
    }

    fn sync_loader_fit(&self) {
        if let Some(l) = &self.loader {
            l.set_fit(self.decode_as_fit());
        }
    }

    fn update_full(&mut self, ww: u32, wh: u32, defer_request: bool) {
        let Some(Ok(d)) = self.cache.get(&self.cur).map(|r| r.as_ref()) else { return };
        if d.pw == d.w {
            return;
        }
        let new_page = self.shown.as_ref().map(|s| s.0) != Some(self.cur);
        let zoom = if new_page && self.place.is_some() && self.settings.reset_zoom_on_navigation {
            Zoom::Fit
        } else {
            self.zoom
        };
        let target = self
            .zoom_anim
            .as_ref()
            .map_or_else(|| scale_for_mode(zoom, d.w, d.h, ww, wh), |z| z.s1);
        if target <= d.pw as f64 / d.w as f64 + 1e-9 {
            if self.copy_pending.is_none() && self.full.take().is_some() {
                if let Some(l) = &self.loader {
                    l.cancel_full();
                }
            }
        } else if self.full.is_none() && !defer_request {
            self.req_id += 1;
            self.full = Some((self.cur, self.req_id, None));
            if let Some(l) = &self.loader {
                l.request_full(self.cur, self.req_id);
            }
        }
    }

    fn current(&self) -> Option<&Decoded> {
        self.shown.as_ref().and_then(|(_, r)| r.as_ref().as_ref().ok())
    }

    fn geometry(&mut self, iw: u32, ih: u32, ww: u32, wh: u32) -> Geo {
        let s = scale_for_mode(self.zoom, iw, ih, ww, wh);
        let sw = ((iw as f64 * s).round() as u32).max(1);
        let sh = ((ih as f64 * s).round() as u32).max(1);
        self.ox = if sw <= ww { 0.0 } else { self.ox.clamp(0.0, (sw - ww) as f64) };
        self.oy = if sh <= wh { 0.0 } else { self.oy.clamp(0.0, (sh - wh) as f64) };
        Geo { s, sw, sh, ww, wh }
    }

    fn view_origin(&self, g: &Geo) -> (f64, f64) {
        let x = if g.sw <= g.ww { -(((g.ww - g.sw) / 2) as f64) } else { self.ox };
        let y = if g.sh <= g.wh { -(((g.wh - g.sh) / 2) as f64) } else { self.oy };
        (x, y)
    }

    fn zoom_by(&mut self, f: f64, anchor: Option<(f64, f64)>) {
        let Some(g) = self.last_geo else { return };
        let base = self.zoom_anim.as_ref().map(|z| z.s1).unwrap_or(g.s);
        let s1 = (base * f).clamp(0.02, 32.0);
        self.animate_zoom(Zoom::Manual(s1), s1, anchor);
    }

    fn set_zoom(&mut self, z: Zoom) {
        match (self.last_geo, self.current().map(|d| (d.w, d.h))) {
            (Some(g), Some((iw, ih))) => {
                self.animate_zoom(z, scale_for_mode(z, iw, ih, g.ww, g.wh), None)
            }
            _ => {
                self.zoom = z;
                self.sync_loader_fit();
                self.redraw();
            }
        }
    }

    fn double_click_zoom(&mut self) {
        let (Some(g), Some(d)) = (self.last_geo, self.current()) else { return };
        let mode = self.zoom_anim.as_ref().map_or(self.zoom, |anim| anim.end_mode);
        let fit = scale_for_mode(Zoom::Fit, d.w, d.h, g.ww, g.wh);
        if mode != Zoom::Fit {
            self.animate_zoom(Zoom::Fit, fit, None);
        } else if fit < 1.0 {
            self.animate_zoom(Zoom::Manual(1.0), 1.0, Some(self.cursor));
        }
    }

    fn click_distance(&self) -> f64 {
        CLICK_DISTANCE * dpi_scale(self.hwnd)
    }

    fn animate_zoom(&mut self, end_mode: Zoom, s1: f64, anchor: Option<(f64, f64)>) {
        let Some(g) = self.last_geo else { return };
        self.scroll_anim = None;
        let a = anchor.unwrap_or((g.ww as f64 / 2.0, g.wh as f64 / 2.0));
        let (vx, vy) = self.view_origin(&g);
        let p = ((vx + a.0) / g.s, (vy + a.1) / g.s);
        if (s1 - g.s).abs() < 1e-9 {
            self.zoom_anim = None;
            self.zoom = end_mode;
        } else {
            let now = Instant::now();
            let start = now - FRAME_MIN;
            self.zoom_anim = Some(ZoomAnim { s0: g.s, s1, start, p, a, end_mode });
            self.zoom_settle = Some(now + ZOOM_SETTLE);
        }
        self.sync_loader_fit();
        self.redraw();
    }

    fn step_zoom(&mut self, now: Instant) {
        let Some(z) = &self.zoom_anim else { return };
        let t = (now.duration_since(z.start).as_secs_f64() / ZOOM_DUR.as_secs_f64()).min(1.0);
        let e = ease(t);
        let s = z.s0 * (z.s1 / z.s0).powf(e);
        self.ox = z.p.0 * s - z.a.0;
        self.oy = z.p.1 * s - z.a.1;
        if t >= 1.0 {
            self.zoom = z.end_mode;
            self.zoom_anim = None;
            self.sync_loader_fit();
        } else {
            self.zoom = Zoom::Manual(s);
        }
    }

    pub fn finish_zoom(&mut self) {
        if let Some(z) = &self.zoom_anim {
            let start = z.start;
            self.step_zoom(start + ZOOM_DUR);
        }
    }

    fn scroll(&mut self, dy: f64, smooth: bool) -> bool {
        self.scroll_axis(false, dy, smooth)
    }

    fn scroll_axis(&mut self, x: bool, d: f64, smooth: bool) -> bool {
        let Some(g) = self.last_geo else { return false };
        let (size, view, pos) = if x { (g.sw, g.ww, self.ox) } else { (g.sh, g.wh, self.oy) };
        if size <= view {
            return false;
        }
        let max = (size - view) as f64;
        let cur = match &self.scroll_anim {
            Some(a) if a.x == x => a.to,
            _ => pos,
        };
        let to = (cur + d).clamp(0.0, max);
        if (to - cur).abs() < 0.5 {
            return false;
        }
        self.finish_scroll();
        if smooth {
            self.finish_zoom();
            let start = Instant::now() - FRAME_MIN;
            self.scroll_anim = Some(ScrollAnim { x, from: pos, to, start });
        } else if x {
            self.ox = to;
        } else {
            self.oy = to;
        }
        self.redraw();
        true
    }

    fn step_scroll(&mut self, now: Instant) {
        let Some(a) = &self.scroll_anim else { return };
        let t = now.duration_since(a.start).as_secs_f64() / SCROLL_DUR.as_secs_f64();
        let v = a.from + (a.to - a.from) * ease(t);
        if a.x { self.ox = v } else { self.oy = v }
        if t >= 1.0 {
            self.scroll_anim = None;
        }
    }

    pub fn finish_scroll(&mut self) {
        if let Some(a) = self.scroll_anim.take() {
            if a.x { self.ox = a.to } else { self.oy = a.to }
        }
    }

    fn page(&mut self, forward: bool) {
        let wh = self.last_geo.map(|g| g.wh as f64).unwrap_or(0.0);
        if forward {
            if !self.scroll(wh * 0.9, true) {
                self.go(self.cur as isize + 1, Place::Top);
            }
        } else if !self.scroll(-wh * 0.9, true) {
            self.go(self.cur as isize - 1, Place::Bottom);
        }
    }

    fn wheel(&mut self, dy_px: f64, smooth: bool) {
        let wh = self.last_geo.map(|g| g.wh as f64).unwrap_or(0.0);
        if self.scroll(dy_px, smooth) {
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

    pub fn on_key(
        &mut self,
        vk: u16,
        shift: bool,
        ctrl: bool,
        alt: bool,
        repeat: bool,
    ) -> Option<WinAction> {
        let jump = if shift { 10 } else { 1 };
        match vk {
            VK_C if ctrl && !alt && !repeat => {
                if shift {
                    self.copy_file(self.hwnd, false);
                } else {
                    self.copy_image(self.hwnd);
                }
            }
            VK_X if ctrl && !alt && !repeat => {
                self.copy_file(self.hwnd, true);
            }
            VK_DELETE if !ctrl && !alt && !repeat => {
                return Some(WinAction::Delete { permanent: shift });
            }
            VK_RIGHT | VK_D | VK_L | VK_N if !ctrl && !alt => self.side(jump),
            VK_LEFT | VK_A | VK_H | VK_P if !ctrl && !alt => self.side(-jump),
            VK_BACK if !ctrl && !alt => self.step(-1),
            VK_DOWN if !ctrl && !alt => {
                let wh = self.last_geo.map(|g| g.wh as f64).unwrap_or(0.0);
                self.scroll(wh * 0.15, true);
            }
            VK_S | VK_J if !ctrl && !alt && !shift => {
                let wh = self.last_geo.map(|g| g.wh as f64).unwrap_or(0.0);
                self.scroll(wh * 0.15, true);
            }
            VK_UP if !ctrl && !alt => {
                let wh = self.last_geo.map(|g| g.wh as f64).unwrap_or(0.0);
                self.scroll(-wh * 0.15, true);
            }
            VK_W | VK_K if !ctrl && !alt && !shift => {
                let wh = self.last_geo.map(|g| g.wh as f64).unwrap_or(0.0);
                self.scroll(-wh * 0.15, true);
            }
            VK_SPACE if !ctrl && !alt => self.page(!shift),
            VK_NEXT if !ctrl && !alt => self.page(true),
            VK_PRIOR if !ctrl && !alt => self.page(false),
            VK_HOME if !ctrl && !alt => self.go(0, Place::Top),
            VK_G if !ctrl && !alt && !shift => self.go(0, Place::Top),
            VK_END if !ctrl && !alt => self.go(self.src.len() as isize - 1, Place::Top),
            VK_G if !ctrl && !alt && shift => self.go(self.src.len() as isize - 1, Place::Top),
            VK_OEM_PLUS | VK_ADD if !ctrl && !alt => self.zoom_by(1.25, None),
            VK_OEM_MINUS | VK_SUBTRACT if !ctrl && !alt => self.zoom_by(0.8, None),
            VK_1 if !ctrl && !alt && !shift => self.set_zoom(Zoom::Manual(1.0)),
            VK_NUMPAD1 if !ctrl && !alt => self.set_zoom(Zoom::Manual(1.0)),
            VK_2 if !ctrl && !alt && !shift => self.set_zoom(Zoom::FitWidth),
            VK_NUMPAD2 if !ctrl && !alt => self.set_zoom(Zoom::FitWidth),
            VK_3 if !ctrl && !alt && !shift => self.set_zoom(Zoom::Fit),
            VK_NUMPAD3 if !ctrl && !alt => self.set_zoom(Zoom::Fit),
            VK_F if !ctrl && !alt && !shift && !repeat => return Some(WinAction::ToggleFullscreen),
            VK_F11 | VK_RETURN if !ctrl && !alt && !repeat => {
                return Some(WinAction::ToggleFullscreen);
            }
            VK_I if !ctrl && !alt && !shift && !repeat => self.toggle_info(),
            VK_E if !ctrl && !alt && !shift && !repeat => self.toggle_exif(),
            VK_OEM_2 if !ctrl && !alt && shift && !repeat => self.toggle_help(),
            VK_F1 if !ctrl && !alt && !repeat => self.toggle_help(),
            VK_OEM_PERIOD if !ctrl && !alt && !shift && !repeat => self.toggle_playback(),
            VK_OEM_6 if !ctrl && !alt && !shift && !repeat => self.sibling(1),
            VK_OEM_4 if !ctrl && !alt && !shift && !repeat => self.sibling(-1),
            VK_ESCAPE if !ctrl && !alt && !repeat => {
                return Some(if self.fullscreen {
                    WinAction::ToggleFullscreen
                } else {
                    WinAction::Close
                });
            }
            VK_Q if !ctrl && !alt && !shift && !repeat => return Some(WinAction::Close),
            _ => {}
        }
        None
    }

    pub fn on_left_down(&mut self, pos: (f64, f64)) {
        self.cursor = pos;
        self.left_button = LeftButton::Pressed(Click { at: Instant::now(), pos });
    }

    pub fn on_left_up(&mut self) {
        if let LeftButton::Pressed(click) = std::mem::take(&mut self.left_button) {
            let previous = self.last_click.take();
            if click.at.elapsed() <= DOUBLE_CLICK_TIME {
                if previous.is_some_and(|p| click.follows(p, self.click_distance())) {
                    self.double_click_zoom();
                } else {
                    self.last_click = Some(click);
                }
            }
        }
    }

    pub fn on_mouse_move(&mut self, pos: (f64, f64)) {
        let drag_from = match self.left_button {
            LeftButton::Dragging => Some(self.cursor),
            LeftButton::Pressed(click) if !click.near(pos, self.click_distance()) => {
                self.left_button = LeftButton::Dragging;
                self.last_click = None;
                self.finish_zoom();
                self.scroll_anim = None;
                Some(click.pos)
            }
            _ => None,
        };
        if let Some((lx, ly)) = drag_from {
            self.ox -= pos.0 - lx;
            self.oy -= pos.1 - ly;
            self.redraw();
        }
        self.cursor = pos;
    }

    pub fn on_wheel(&mut self, pos: (f64, f64), delta: i32, smooth: bool, ctrl: bool) {
        self.cursor = pos;
        self.last_click = None;
        if delta == 0 {
            return;
        }
        let wh = self.last_geo.map(|g| g.wh as f64).unwrap_or(800.0);
        let notches = delta as f64 / 120.0;
        if ctrl != self.settings.wheel_zoom {
            self.zoom_by(1.25f64.powf(notches), Some(self.cursor));
        } else {
            self.wheel(-notches * wh * 0.15, smooth);
        }
    }

    pub fn reset_pointer(&mut self) {
        self.left_button = LeftButton::Up;
        self.last_click = None;
    }

    pub fn tick(&mut self) -> TickResult {
        if let Startup::Waiting(deadline) = self.startup {
            let loading = self.src.len() != 0 && !self.cache.contains_key(&self.cur);
            if loading && Instant::now() < deadline {
                return TickResult::Wait(Some(deadline));
            }
            self.startup = if loading { Startup::Loading } else { Startup::Done };
            return TickResult::ShowInitial;
        }
        let now = Instant::now();
        let mut wake: Option<Instant> = None;
        let mut redraw = false;
        if let Some(p) = &mut self.anim {
            redraw |= p.tick(now);
            if !p.paused {
                wake = Some(p.deadline);
            }
        }
        if self.zoom_anim.is_some() || self.scroll_anim.is_some() {
            let next = self.last_frame + FRAME_MIN;
            if now >= next {
                redraw = true;
            } else {
                wake = Some(wake.map_or(next, |w| w.min(next)));
            }
        }
        let (settle_redraw, settle_wake) =
            zoom_settle_tick(now, self.zoom_anim.is_some(), self.zoom_settle);
        redraw |= settle_redraw;
        if let Some(t) = settle_wake {
            wake = Some(wake.map_or(t, |w| w.min(t)));
        }
        if let Some(t0) = self.copy_pending {
            let step = |t: Instant| t.saturating_duration_since(t0).as_millis() / DOT_STEP.as_millis();
            if step(now) != step(self.last_frame) {
                redraw = true;
            }
            let next = t0 + DOT_STEP * (step(now) + 1) as u32;
            wake = Some(wake.map_or(next, |w| w.min(next)));
        }
        if let Some((_, until)) = &self.toast {
            if now >= *until {
                self.toast = None;
                redraw = true;
            } else {
                wake = Some(wake.map_or(*until, |w| w.min(*until)));
            }
        }
        if redraw {
            self.redraw();
        }
        TickResult::Wait(wake)
    }

    fn toggle_info(&mut self) {
        self.settings.show_info = !self.settings.show_info;
        self.redraw();
    }

    fn toggle_exif(&mut self) {
        self.settings.show_exif = !self.settings.show_exif;
        self.redraw();
    }

    fn toggle_help(&mut self) {
        self.help = !self.help;
        self.redraw();
    }

    fn toggle_playback(&mut self) {
        if let Some(p) = &mut self.anim {
            p.paused = !p.paused;
            p.deadline = Instant::now();
            self.redraw();
        }
    }

    fn active_image(&self) -> Option<&Decoded> {
        let (i, img) = self.shown.as_ref()?;
        if *i != self.cur {
            return None;
        }
        img.as_ref().as_ref().ok()
    }

    pub fn active_file(&self) -> Option<PathBuf> {
        self.active_image()?;
        self.src.entry_path(self.cur).filter(|p| win::editable_file(p))
    }

    fn copy_image(&mut self, hwnd: HWND) {
        let Some(d) = self.active_image() else { return };
        let result = if d.pw == d.w {
            let (px, _) = self.anim.as_ref().and_then(|p| p.pixels(d.px.len())).unwrap_or((&d.px, 0));
            win::copy_image(hwnd, d, px)
        } else {
            match self.full.as_ref().filter(|f| f.0 == self.cur).map(|f| f.2.as_deref()) {
                Some(Some(Ok(full))) => win::copy_image(hwnd, full, &full.px),
                Some(Some(Err(e))) => Err(std::io::Error::other(e.clone())),
                pending => {
                    if pending.is_none() {
                        self.req_id += 1;
                        self.full = Some((self.cur, self.req_id, None));
                        if let Some(l) = &self.loader {
                            l.request_full(self.cur, self.req_id);
                        }
                    }
                    self.copy_pending.get_or_insert_with(Instant::now);
                    self.toast = None;
                    self.redraw();
                    return;
                }
            }
        };
        self.copy_pending = None;
        self.clipboard_result(result, "이미지를 복사했음");
    }

    fn copy_file(&mut self, hwnd: HWND, cut: bool) {
        let Some(path) = self.active_file() else { return };
        let done = if cut { "파일을 잘라냈음" } else { "파일을 복사했음" };
        self.clipboard_result(win::copy_file(hwnd, &path, cut), done);
    }

    fn clipboard_result(&mut self, result: std::io::Result<()>, done: &str) {
        match result {
            Ok(()) => {
                self.status = None;
                self.toast = Some((done.into(), Instant::now() + TOAST_DUR));
            }
            Err(e) => self.status = Some(format!("클립보드: {e}")),
        }
        self.redraw();
    }

    pub fn finish_delete(&mut self, path: &PathBuf, result: std::io::Result<bool>) {
        match result {
            Ok(true) => {
                if self.src.entry_path(self.cur).as_ref() == Some(path) {
                    self.src.entries.remove(self.cur);
                    self.reload_source(self.cur.min(self.src.len().saturating_sub(1)));
                }
            }
            Ok(false) => return,
            Err(e) => self.status = Some(format!("{}: {e}", path.display())),
        }
        self.redraw();
    }

    fn transform(&mut self, op: crate::orient::Op) {
        let Some(path) = self.active_file() else { return };
        if let Some(l) = self.loader.take() {
            l.join();
        }
        match crate::orient::save(&path, op) {
            Ok(()) => self.reload_source(self.cur),
            Err(e) => {
                self.status = Some(format!("{}: {e}", path.display()));
                self.loader = Some(Loader::new(
                    self.src.clone(),
                    self.generation,
                    self.viewport,
                    self.decode_as_fit(),
                    self.proxy.clone(),
                ));
                self.request();
            }
        }
        self.redraw();
    }

    pub fn menu_state(&self) -> win::MenuState {
        let editable = self.active_file().is_some();
        win::MenuState {
            zoom: self.zoom_anim.as_ref().map_or(self.zoom, |z| z.end_mode),
            info: self.settings.show_info,
            exif: self.settings.show_exif,
            help: self.help,
            fullscreen: self.fullscreen,
            paused: self.anim.as_ref().map(|p| p.paused),
            image: self.active_image().is_some(),
            editable,
            multiple: self.src.len() > 1,
            archive: self.src.kind != source::Kind::Dir,
            rotatable: editable && self.active_image().is_some_and(|d| d.rotatable),
        }
    }

    pub fn apply_menu_cmd(&mut self, cmd: win::MenuCmd) -> Option<WinAction> {
        use win::MenuCmd::*;
        match cmd {
            View(z) => self.set_zoom(z),
            ZoomBy(f) => self.zoom_by(f, None),
            First => self.go(0, Place::Top),
            Last => self.go(self.src.len() as isize - 1, Place::Top),
            Step(d) => self.step(d),
            Archive(d) => self.sibling(d),
            Fullscreen => return Some(WinAction::ToggleFullscreen),
            Playback => self.toggle_playback(),
            Help => self.toggle_help(),
            ToggleInfo => self.toggle_info(),
            ToggleExif => self.toggle_exif(),
            CopyImage => self.copy_image(self.hwnd),
            CopyFile => self.copy_file(self.hwnd, false),
            Cut => self.copy_file(self.hwnd, true),
            Recycle => return Some(WinAction::Delete { permanent: false }),
            Preferences => return Some(WinAction::Preferences),
            Transform(op) => self.transform(op),
        }
        None
    }

    pub fn prefs(&self) -> win::Prefs {
        win::Prefs {
            wheel_zoom: self.settings.wheel_zoom,
            reset_zoom: self.settings.reset_zoom_on_navigation,
            theme: self.settings.theme,
            new_window: self.settings.open_in_new_window,
        }
    }

    pub fn apply_preferences(&mut self, p: win::Prefs) {
        self.settings.wheel_zoom = p.wheel_zoom;
        self.settings.reset_zoom_on_navigation = p.reset_zoom;
        self.settings.theme = p.theme.min(2);
        self.settings.open_in_new_window = p.new_window;
        self.sync_loader_fit();
        self.settings.save();
    }

    fn sibling(&mut self, d: isize) {
        if let Some(p) = self.src.sibling_archive(d) {
            self.open(p);
        }
    }

    pub fn user_event(&mut self, ev: UserEvent) {
        let (generation, idx, img) = match ev {
            UserEvent::Loaded { generation, idx, img, full: None } => (generation, idx, img),
            UserEvent::Loaded { generation, idx, img, full: Some(id) } => {
                if let Some(f) = self
                    .full
                    .as_mut()
                    .filter(|f| generation == self.generation && f.0 == idx && f.1 == id)
                {
                    if let Err(e) = img.as_ref() {
                        self.status = Some(format!("원본: {e}"));
                    }
                    f.2 = Some(img);
                    self.redraw();
                    if self.copy_pending.is_some() {
                        self.copy_image(self.hwnd);
                    }
                }
                return;
            }
        };
        if generation != self.generation {
            return;
        }
        let n = self.src.len();
        if n > 0 && neighbor_pages(self.cur, n).contains(&idx) {
            self.cache.insert(idx, img);
        }
        if idx == self.cur {
            self.redraw();
        }
    }

    pub fn exiting(&mut self, is_zoomed: bool, (cw, ch): (u32, u32)) {
        self.settings.fullscreen = self.fullscreen;
        self.settings.maximized = if self.fullscreen {
            self.saved_placement
                .as_ref()
                .is_some_and(|wp| wp.showCmd == SW_SHOWMAXIMIZED as u32)
        } else {
            is_zoomed
        };
        if cw > 0 && ch > 0 {
            (self.settings.view_width, self.settings.view_height) = (Some(cw), Some(ch));
        }
        self.settings.save();
    }

    pub fn render(&mut self, ww: u32, wh: u32, scale: f32) -> bool {
        if ww == 0 || wh == 0 {
            return false;
        }
        let now = Instant::now();
        let fast = self.sync_shown(ww, wh, now);
        let geo = self.draw_image(ww, wh, fast);
        self.draw_overlays(ww, wh, scale, now, geo);
        self.dirty = false;
        true
    }

    fn sync_shown(&mut self, ww: u32, wh: u32, now: Instant) -> bool {
        if self.zoom_anim.is_none() && self.zoom_settle.is_some_and(|t| now >= t) {
            self.zoom_settle = None;
        }
        let defer_full =
            fast_resize_active(now, self.zoom_anim.is_some(), self.zoom_settle, self.resizing);
        self.update_full(ww, wh, defer_full);
        let full = self
            .full
            .as_ref()
            .filter(|f| f.0 == self.cur)
            .and_then(|f| f.2.clone())
            .filter(|r| r.is_ok());
        if let Some(img) = full.or_else(|| self.cache.get(&self.cur).cloned()) {
            if let Some((_, shown)) = self.shown.as_ref().filter(|(i, _)| *i == self.cur) {
                if !Arc::ptr_eq(shown, &img) {
                    self.shown = Some((self.cur, img));
                }
            } else {
                self.anim =
                    img.as_ref().as_ref().ok().and_then(|d| d.anim.as_ref()).map(Player::start);
                self.shown = Some((self.cur, img));
                if let Some(p) = self.place.take() {
                    if self.settings.reset_zoom_on_navigation {
                        self.zoom = Zoom::Fit;
                        self.zoom_anim = None;
                        self.zoom_settle = None;
                    }
                    self.ox = 0.0;
                    self.oy = match p {
                        Place::Top => 0.0,
                        Place::Bottom => f64::MAX,
                    };
                }
            }
        }

        self.step_zoom(now);
        self.step_scroll(now);
        self.last_frame = now;
        if self.zoom_anim.is_none() && self.zoom_settle.is_some_and(|t| now >= t) {
            self.zoom_settle = None;
        }
        let fast =
            fast_resize_active(now, self.zoom_anim.is_some(), self.zoom_settle, self.resizing);
        if !fast && defer_full {
            self.update_full(ww, wh, false);
        }
        fast
    }

    fn draw_image(&mut self, ww: u32, wh: u32, fast: bool) -> Option<Geo> {
        let mut frame = std::mem::take(&mut self.scaled);
        let geo = self.current().map(|d| (d.w, d.h)).map(|(iw, ih)| self.geometry(iw, ih, ww, wh));
        self.last_geo = geo;
        let (vx, vy) = geo.map(|g| self.view_origin(&g)).unwrap_or_default();

        let len = (ww as usize).saturating_mul(wh as usize);
        if self.framebuf.len() != len {
            self.framebuf.resize(len, BG);
        }
        self.fb_size = (ww, wh);
        let buf = &mut self.framebuf;
        let mut drawn = None;

        let generation = self.generation;
        if let (Some(g), Some((idx, img))) = (geo, self.shown.as_ref()) {
            if let Ok(d) = img.as_ref() {
                let (px, serial) = self
                    .anim
                    .as_ref()
                    .and_then(|p| p.pixels(d.px.len()))
                    .unwrap_or((&d.px, 0));
                let (vx, vy) = (vx as i64, vy as i64);
                let dx0 = (-vx).max(0) as usize;
                let dy0 = (-vy).max(0) as usize;
                let sx0 = vx.max(0) as usize;
                let sy0 = vy.max(0) as usize;
                let cw = (g.sw as usize - sx0).min(ww as usize - dx0);
                let ch = (g.sh as usize - sy0).min(wh as usize - dy0);
                let ww = ww as usize;
                drawn = Some((dx0, dy0, cw, ch));

                let direct = g.sw == d.pw && g.sh == d.ph;
                let cacheable = (g.sw as u64) * (g.sh as u64) <= SCALE_CACHE_MAX_PX;
                let coarse = d.pw < d.w && g.s > d.pw as f64 / d.w as f64 + 1e-9;
                if direct || (cacheable && !fast && !coarse) {
                    let src: &[u32] = if direct {
                        px
                    } else {
                        let key = (generation, *idx, g.sw, g.sh, serial, d.pw);
                        if frame.as_ref().map(|(k, _)| *k) != Some(key) {
                            let v = match &d.svg {
                                Some(t) => decode::render_svg(t, g.sw, g.sh),
                                None => decode::resize(&mut self.resizer, px, d.pw, d.ph, g.sw, g.sh),
                            };
                            frame = Some((key, v));
                        }
                        &frame.as_ref().unwrap().1
                    };
                    let stride = g.sw as usize;
                    for y in 0..ch {
                        let s = (sy0 + y) * stride + sx0;
                        let t = (dy0 + y) * ww + dx0;
                        buf[t..t + cw].copy_from_slice(&src[s..s + cw]);
                    }
                } else if let (Some(t), false) = (&d.svg, fast) {
                    let v = decode::render_svg_region(
                        t,
                        g.sw,
                        g.sh,
                        sx0 as u32,
                        sy0 as u32,
                        cw as u32,
                        ch as u32,
                    );
                    for y in 0..ch {
                        let t = (dy0 + y) * ww + dx0;
                        buf[t..t + cw].copy_from_slice(&v[y * cw..(y + 1) * cw]);
                    }
                } else {
                    let (kx, ky) =
                        (d.pw as f64 / d.w as f64 / g.s, d.ph as f64 / d.h as f64 / g.s);
                    let xmap: Vec<usize> = (0..cw)
                        .map(|i| (((sx0 + i) as f64 + 0.5) * kx).min(d.pw as f64 - 1.0) as usize)
                        .collect();
                    for y in 0..ch {
                        let sy =
                            (((sy0 + y) as f64 + 0.5) * ky).min(d.ph as f64 - 1.0) as usize;
                        let row = &px[sy * d.pw as usize..];
                        let t = (dy0 + y) * ww + dx0;
                        for (o, &sx) in buf[t..t + cw].iter_mut().zip(&xmap) {
                            *o = row[sx];
                        }
                    }
                }
            }
        }
        self.scaled = frame;
        fill_outside(buf, ww as usize, drawn);
        geo
    }

    fn draw_overlays(&mut self, ww: u32, wh: u32, scale: f32, now: Instant, geo: Option<Geo>) {
        self.text.set_size(14.0 * scale);
        let mut lines: Vec<String> = Vec::new();
        if let Some(s) = &self.status {
            lines.push(s.clone());
        }
        let n = self.src.len();
        let current = self.shown.as_ref().filter(|(i, _)| *i == self.cur).map(|(_, r)| r.as_ref());
        if n == 0 {
            lines.push(format!("{} — no images", self.src.container_name()));
        } else if self.settings.show_info {
            lines.push(self.src.display_name(self.cur));
            let loading = current.is_none();
            match current {
                Some(Ok(d)) => {
                    let fmt = format_label(&d.format, &self.src.entries[self.cur.min(n - 1)].name);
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
            let anim = match &self.anim {
                Some(p) if !loading => format!(
                    "  ·  frame {}/{}{}",
                    p.frame_no + 1,
                    p.total.map(|t| t.to_string()).unwrap_or_else(|| "?".into()),
                    if p.paused { " (paused)" } else { "" }
                ),
                _ => String::new(),
            };
            let sharpening = self.full.as_ref().is_some_and(|f| f.0 == self.cur && f.2.is_none());
            lines.push(format!(
                "{} / {}  ·  {pct} ({zoom}){anim}{}",
                self.cur + 1,
                n,
                if loading || sharpening { "  ·  loading…" } else { "" }
            ));
        } else if let Some(Err(e)) = current {
            lines.push(format!("error: {e}"));
        } else if matches!(self.startup, Startup::Loading) && current.is_none() {
            lines.push("Loading…".into());
        }
        if n == 0 || current.is_some() {
            self.startup = Startup::Done;
        }
        let exif = match current {
            Some(Ok(d)) if self.settings.show_exif => d.exif.as_slice(),
            _ => &[],
        };
        let buf = &mut self.framebuf;
        let size = (ww as usize, wh as usize);
        let margin = (10.0 * scale).round() as usize;
        let mut bottom = size.1.saturating_sub(margin);
        let width = box_width(&mut self.text, lines.iter().chain(exif).map(String::as_str), scale);
        if !lines.is_empty() {
            let top = draw_box(&mut self.text, buf, size, &lines, scale, width, Some(bottom), false);
            bottom = top.saturating_sub((6.0 * scale).round() as usize);
        }
        if !exif.is_empty() {
            draw_box(&mut self.text, buf, size, exif, scale, width, Some(bottom), false);
        }
        if self.help {
            let width = box_width(&mut self.text, HELP.iter().copied(), scale);
            draw_box(&mut self.text, buf, size, HELP, scale, width, None, false);
        }
        let corner = match (self.copy_pending, &self.toast) {
            (Some(t0), _) => {
                let dots = (now.saturating_duration_since(t0).as_millis() / DOT_STEP.as_millis()) % 3 + 1;
                Some((format!("이미지 복사 중{}", ".".repeat(dots as usize)), "이미지 복사 중..."))
            }
            (None, Some((t, _))) => Some((t.clone(), t.as_str())),
            _ => None,
        };
        if let Some((line, widest)) = corner {
            let width = box_width(&mut self.text, std::iter::once(widest), scale);
            let bottom = size.1.saturating_sub(margin);
            draw_box(&mut self.text, buf, size, &[line], scale, width, Some(bottom), true);
        }
    }
}

fn scale_for_mode(zoom: Zoom, iw: u32, ih: u32, ww: u32, wh: u32) -> f64 {
    let (fx, fy) = (ww as f64 / iw as f64, wh as f64 / ih as f64);
    match zoom {
        Zoom::Fit => fx.min(fy).min(1.0),
        Zoom::FitWidth => fx,
        Zoom::Manual(s) => s,
    }
}

const HELP: &[&str] = &[
    "← → / A D        previous / next  (Shift: 10)",
    "                 zoomed in: pan first, then turn page",
    "↑ ↓ / W S        pan up / down",
    "Space / PgDn     scroll down, then next",
    "Shift+Space/PgUp scroll up, then previous",
    "Home / End       first / last  (next/prev wrap around)",
    "1 / 2 / 3        100% / fit width / fit window",
    "+ / -            zoom (wheel or Ctrl+wheel, see preferences)",
    "[ / ]            previous / next archive",
    "F / F11 / Enter  fullscreen",
    ".                play / pause animation",
    "I                info overlay",
    "E                EXIF overlay",
    "Ctrl+C / Ctrl+X  copy image / cut file",
    "Ctrl+Shift+C     copy file",
    "Del / Shift+Del  recycle / permanently delete",
    "Q / Esc          quit",
];

fn box_width<'a>(
    text: &mut font::Text,
    lines: impl Iterator<Item = &'a str>,
    scale: f32,
) -> usize {
    let tw = lines.map(|line| text.measure(line)).fold(0.0f32, f32::max);
    (tw + (8.0 * scale).round() * 2.0).ceil() as usize
}

fn draw_box(
    text: &mut font::Text,
    buf: &mut [u32],
    (ww, wh): (usize, usize),
    lines: &[impl AsRef<str>],
    scale: f32,
    width: usize,
    bottom: Option<usize>,
    right: bool,
) -> usize {
    let pad = (8.0 * scale).round();
    let margin = (10.0 * scale).round() as usize;
    let lh = text.line_height();
    let bh = (lh * lines.len() as f32 + pad * 2.0).ceil() as usize;
    let x0 = if right { ww.saturating_sub(margin + width) } else { margin.min(ww) };
    let x1 = x0 + width.min(ww - x0);
    let y0 = bottom.map_or(margin.min(wh), |y| y.saturating_sub(bh));
    let y1 = (y0 + bh).min(bottom.unwrap_or(wh));
    for y in y0..y1 {
        for p in &mut buf[y * ww + x0..y * ww + x1] {
            *p = ((*p >> 2) & 0x3F3F3F) + 0x0A0A0A;
        }
    }
    let asc = text.ascent();
    for (i, l) in lines.iter().enumerate() {
        let base = y0 as f32 + pad + lh * i as f32 + asc;
        if base > y1 as f32 {
            break;
        }
        let color = if i == 0 && bottom.is_some() { 0xFFFFFF } else { 0xD0D0D0 };
        text.draw(buf, ww, y1, x0 as f32 + pad, base, l.as_ref(), color);
    }
    y0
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
