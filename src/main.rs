#![cfg_attr(windows, windows_subsystem = "windows")]

mod avif;
mod decode;
#[cfg(all(unix, not(target_os = "macos")))]
mod dnd;
mod font;
mod heic;
mod metadata;
mod settings;
mod source;
#[cfg(windows)]
mod win;

use std::collections::{HashMap, VecDeque};
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use fast_image_resize as fir;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{CursorIcon, Fullscreen, Window, WindowId};
#[cfg(windows)]
use windows_sys::Win32::Foundation::HWND;

use decode::{BG, Decoded};
use settings::Settings;
use source::Source;

/// 이 픽셀 수 이하일 때만 고품질 리사이즈 결과를 캐시 (초과 시 nearest 실시간 샘플링)
const SCALE_CACHE_MAX_PX: u64 = 16_000_000;

type Loaded = Arc<Result<Decoded, String>>;

enum UserEvent {
    /// full: 원본 요청 ID (None이면 맞춤용 요청)
    Loaded { generation: u64, idx: usize, img: Loaded, full: Option<u64> },
    #[cfg(all(unix, not(target_os = "macos")))]
    Dropped(Option<PathBuf>, wayland_client::protocol::wl_data_offer::WlDataOffer),
}

// ───────────────────────── 백그라운드 로더 ─────────────────────────

/// (장 번호, 원본 요청 ID). ID가 없으면 맞춤 보기용(큰 이미지는 축소본)
type Job = (usize, Option<u64>);

struct LoaderState {
    queue: VecDeque<Job>,
    inflight: Option<Job>,
    /// 맞춤 축소본 크기를 정할 창 크기 (물리 픽셀)
    viewport: Option<(u32, u32)>,
    /// 다음 장을 맞춤 축소본으로 디코딩할지 (확대 유지 이동 시 2회 디코딩 방지)
    fit: bool,
    stop: bool,
}

struct Loader {
    shared: Arc<(Mutex<LoaderState>, Condvar)>,
}

impl Loader {
    fn new(
        src: Source,
        generation: u64,
        viewport: Option<(u32, u32)>,
        fit: bool,
        proxy: EventLoopProxy<UserEvent>,
    ) -> Self {
        let shared = Arc::new((
            Mutex::new(LoaderState { queue: VecDeque::new(), inflight: None, viewport, fit, stop: false }),
            Condvar::new(),
        ));
        let sh = shared.clone();
        thread::spawn(move || {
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
                            break i;
                        }
                        st = cv.wait(st).unwrap();
                    }
                };
                let name = &src.entries[idx].name;
                let res = reader.read(idx).map_err(|e| e.to_string()).and_then(|d| match full {
                    Some(_) => decode::decode(d, name),
                    None if sh.0.lock().unwrap().fit => decode::decode_fit(d, name, || sh.0.lock().unwrap().viewport),
                    None => decode::decode(d, name),
                });
                sh.0.lock().unwrap().inflight = None;
                if proxy.send_event(UserEvent::Loaded { generation, idx, img: Arc::new(res), full }).is_err() {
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
        st.queue = want.iter().map(|&i| (i, None)).filter(|&j| Some(j) != inflight).collect();
        cv.notify_one();
    }

    /// 현재 장 원본은 맨 앞에
    fn request_full(&self, idx: usize, id: u64) {
        let (m, cv) = &*self.shared;
        m.lock().unwrap().queue.push_front((idx, Some(id)));
        cv.notify_one();
    }

    fn set_viewport(&self, v: (u32, u32)) {
        let (m, cv) = &*self.shared;
        m.lock().unwrap().viewport = Some(v);
        cv.notify_one();
    }

    fn set_fit(&self, fit: bool) {
        self.shared.0.lock().unwrap().fit = fit;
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

// ───────────────────────── 애니메이션 재생 ─────────────────────────

/// 현재 이미지의 애니메이션 재생기. 전용 스레드가 프레임을 한 장씩 디코딩하고
/// 크기 1 채널로 넘긴다 → 메모리에는 표시 중 1장 + 대기 1장 + 디코딩 중 1장뿐.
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
            let mut skip_first = true; // 첫 프레임은 이미 Decoded.px로 표시 중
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
                    // 받는 쪽(Player)이 사라지면 종료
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

    /// 시간이 됐으면 다음 프레임으로. 화면 갱신이 필요하면 true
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
                // 밀리지 않았으면 원래 일정 유지, 많이 밀렸으면 지금부터
                let next = self.deadline + delay;
                self.deadline = if next < now { now + delay } else { next };
                true
            }
            Err(mpsc::TryRecvError::Empty) => {
                // 디코딩이 프레임 간격보다 느림 → 잠시 후 다시 확인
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

/// 부드러운 확대/축소: 기준점 `a`(화면 좌표)에 있는 이미지 위치 `p`를 고정한 채
/// 배율을 s0 → s1로 감속 보간한다.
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

/// 부드러운 세로 스크롤 (oy: from → to)
struct ScrollAnim {
    /// true: 가로(ox), false: 세로(oy)
    x: bool,
    from: f64,
    to: f64,
    start: Instant,
}

/// ease-out quart: 초반에 빠르게 확 움직이고 부드럽게 멈춤
fn ease(t: f64) -> f64 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(4)
}
/// 전환 중 프레임 간격 상한 (~120fps)
const FRAME_MIN: Duration = Duration::from_millis(8);
const STARTUP_WAIT: Duration = Duration::from_millis(100);

const DOUBLE_CLICK_TIME: Duration = Duration::from_millis(500);
const CLICK_DISTANCE: f64 = 4.0; // 논리 픽셀

#[derive(Clone, Copy)]
struct Click {
    at: Instant,
    pos: (f64, f64),
}

impl Click {
    fn near(self, pos: (f64, f64), distance: f64) -> bool {
        (self.pos.0 - pos.0).abs() <= distance && (self.pos.1 - pos.1).abs() <= distance
    }

    fn follows(self, previous: Self, distance: f64) -> bool {
        self.at.duration_since(previous.at) <= DOUBLE_CLICK_TIME && previous.near(self.pos, distance)
    }
}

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

struct App {
    proxy: EventLoopProxy<UserEvent>,
    startup: Startup,
    window: Option<Rc<Window>>,
    surface: Option<softbuffer::Surface<Rc<Window>, Rc<Window>>>,
    src: Source,
    cur: usize,
    generation: u64,
    loader: Option<Loader>,
    viewport: Option<(u32, u32)>,
    /// 맞춤본(cache)은 장 ±1, 원본은 확대 중인 현재 장만
    cache: HashMap<usize, Loaded>,
    /// (장, 요청 ID, 결과). 확대해서 축소본 해상도를 넘으면 요청, 맞춤으로 돌아오거나 장을 넘기면 해제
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
    settings: Settings,
    help: bool,
    text: font::Text,
    cursor: (f64, f64),
    left_button: LeftButton,
    last_click: Option<Click>,
    mods: ModifiersState,
    wheel_acc: f64,
    last_geo: Option<Geo>,
    zoom_anim: Option<ZoomAnim>,
    scroll_anim: Option<ScrollAnim>,
    last_frame: Instant,
    #[cfg(all(unix, not(target_os = "macos")))]
    dnd: Option<dnd::Dnd>,
    status: Option<String>,
}

/// 처음 보일 때 창을 앞으로 가져옴. winit은 숨겨 만든 창을 처음 보일 때 SW_SHOWNOACTIVATE로 띄워서
/// 포커스가 이전 창(탐색기 등)에 남고 키 입력이 안 먹음.
/// winit의 focus_window()는 Alt 키 입력을 흉내 내서 이전 창에 Alt가 들어가므로 직접 호출함.
fn show(win: &Window) {
    win.set_visible(true);
    #[cfg(windows)]
    {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if let Ok(RawWindowHandle::Win32(h)) = win.window_handle().map(|h| h.as_raw()) {
            // SAFETY: 살아 있는 winit 창의 HWND. 새로 실행된 프로세스라 포그라운드 권한이 있음
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(h.hwnd.get() as _) };
        }
    }
}

impl App {
    fn new(proxy: EventLoopProxy<UserEvent>, path: PathBuf) -> Self {
        let settings = Settings::load();
        // 창이 뜨기 전 첫 디코딩용 창 크기 추정: 지난번 크기, 없으면 DPI 200%로 크게 (작으면 화질이 떨어짐)
        let viewport = settings.view_width.zip(settings.view_height).or(Some((
            (settings.window_width * 2.0) as u32,
            (settings.window_height * 2.0) as u32,
        )));
        let mut app = App {
            proxy,
            startup: Startup::Waiting(Instant::now() + STARTUP_WAIT),
            window: None,
            surface: None,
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
            mods: ModifiersState::empty(),
            wheel_acc: 0.0,
            last_geo: None,
            zoom_anim: None,
            scroll_anim: None,
            last_frame: Instant::now(),
            #[cfg(all(unix, not(target_os = "macos")))]
            dnd: None,
            status: None,
        };
        app.open(path);
        app
    }

    fn open(&mut self, path: PathBuf) {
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
        self.loader = None; // 이전 인덱스로 요청한 작업은 더 이상 사용하지 않음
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
        self.scroll_anim = None;
        self.last_click = None;
        self.cur = start;
        self.place = Some(Place::Top);
        self.status = None;
        self.request();
        self.update_title();
    }

    fn request(&mut self) {
        // 대기열을 통째로 바꾸므로 대기 중인 원본 요청도 사라짐 → 필요하면 다음 draw에서 새 ID로 다시 요청
        if let Some((old, ..)) = self.full.take() {
            // 새 장을 기다리며 이전 장을 계속 보여줄 때도 원본 대신 축소본으로
            if let (Some((i, _)), Some(r)) = (&self.shown, self.cache.get(&old)) {
                if *i == old {
                    self.shown = Some((old, r.clone()));
                }
            }
        }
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
        let idx = idx.rem_euclid(n) as usize; // 마지막 다음은 처음으로, 처음 이전은 마지막으로
        if idx == self.cur {
            return;
        }
        self.finish_zoom();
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

    /// ←→: 그림이 창보다 넓으면(확대 시) 먼저 가로 스크롤, 끝에 닿으면 장 넘김. Shift는 바로 10장.
    fn side(&mut self, d: isize) {
        let ww = self.last_geo.map(|g| g.ww as f64).unwrap_or(0.0);
        if d.abs() > 1 || !self.scroll_axis(true, d.signum() as f64 * ww * 0.15, true) {
            self.step(d);
        }
    }

    fn update_title(&self) {
        if let Some(w) = &self.window {
            w.set_title(&format!("{} - rustimgview", self.src.display_name(self.cur)));
        }
    }

    fn redraw(&self) {
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }

    fn set_viewport(&mut self, w: u32, h: u32) {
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

    /// 확대해서 현재 장 축소본의 해상도를 넘으면 원본을 요청, 필요 없어지면 해제
    fn update_full(&mut self, ww: u32, wh: u32) {
        let Some(Ok(d)) = self.cache.get(&self.cur).map(|r| r.as_ref()) else { return };
        if d.pw == d.w {
            return;
        }
        let new_page = self.shown.as_ref().map(|s| s.0) != Some(self.cur);
        let zoom = if new_page && self.place.is_some() && self.settings.reset_zoom_on_navigation { Zoom::Fit } else { self.zoom };
        let target = self.zoom_anim.as_ref().map_or_else(|| scale_for_mode(zoom, d.w, d.h, ww, wh), |z| z.s1);
        if target <= d.pw as f64 / d.w as f64 + 1e-9 {
            self.full = None;
        } else if self.full.is_none() {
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

    /// 화면 좌표 → 스케일된 이미지 좌표 기준 원점 오프셋 (중앙정렬 포함)
    fn view_origin(&self, g: &Geo) -> (f64, f64) {
        let x = if g.sw <= g.ww { -(((g.ww - g.sw) / 2) as f64) } else { self.ox };
        let y = if g.sh <= g.wh { -(((g.wh - g.sh) / 2) as f64) } else { self.oy };
        (x, y)
    }

    fn zoom_by(&mut self, f: f64, anchor: Option<(f64, f64)>) {
        let Some(g) = self.last_geo else { return };
        // 전환 중에 또 누르면 목표 배율에 누적
        let base = self.zoom_anim.as_ref().map(|z| z.s1).unwrap_or(g.s);
        let s1 = (base * f).clamp(0.02, 32.0);
        self.animate_zoom(Zoom::Manual(s1), s1, anchor);
    }

    fn set_zoom(&mut self, z: Zoom) {
        match (self.last_geo, self.current().map(|d| (d.w, d.h))) {
            (Some(g), Some((iw, ih))) => self.animate_zoom(z, scale_for_mode(z, iw, ih, g.ww, g.wh), None),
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
        CLICK_DISTANCE * self.window.as_ref().map_or(1.0, |w| w.scale_factor())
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
            // 한 프레임만큼 앞당겨 시작 → 키를 누른 직후 첫 프레임부터 바로 움직임
            let start = Instant::now() - FRAME_MIN;
            self.zoom_anim = Some(ZoomAnim { s0: g.s, s1, start, p, a, end_mode });
        }
        self.sync_loader_fit();
        self.redraw();
    }

    /// 전환을 진행 (draw 직전 호출). 끝나면 최종 모드로 고정.
    fn step_zoom(&mut self, now: Instant) {
        let Some(z) = &self.zoom_anim else { return };
        let t = (now.duration_since(z.start).as_secs_f64() / ZOOM_DUR.as_secs_f64()).min(1.0);
        let e = ease(t);
        let s = z.s0 * (z.s1 / z.s0).powf(e); // 배율은 로그 공간에서 보간해야 속도가 일정해 보임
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

    /// 전환을 즉시 끝냄 (장 이동, 드래그 시작 등)
    fn finish_zoom(&mut self) {
        if let Some(z) = &self.zoom_anim {
            let start = z.start;
            self.step_zoom(start + ZOOM_DUR);
        }
    }

    /// 세로 스크롤. 움직였으면 true. smooth면 짧게 애니메이션 (연속 입력은 목표에 누적)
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
            let start = Instant::now() - FRAME_MIN; // 첫 프레임부터 바로 움직임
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

    /// 진행 중인 스크롤을 목표 위치로 즉시 끝냄 (다른 축 스크롤 시작 시)
    fn finish_scroll(&mut self) {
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
        // dy_px > 0: 아래로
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

    fn toggle_fullscreen(&self) {
        if let Some(w) = &self.window {
            w.set_fullscreen(if w.fullscreen().is_some() { None } else { Some(Fullscreen::Borderless(None)) });
        }
    }

    fn key(&mut self, el: &ActiveEventLoop, ev: KeyEvent) {
        let shift = self.mods.shift_key();
        let jump = if shift { 10 } else { 1 };
        match ev.logical_key.as_ref() {
            #[cfg(windows)]
            Key::Character("c" | "C") if self.mods.control_key() && !self.mods.alt_key() && !ev.repeat => {
                if let Some(hwnd) = self.hwnd() {
                    if shift {
                        self.copy_file(hwnd, false);
                    } else {
                        self.copy_image(hwnd);
                    }
                }
            }
            #[cfg(windows)]
            Key::Character("x" | "X") if self.mods.control_key() && !self.mods.alt_key() && !ev.repeat => {
                if let Some(hwnd) = self.hwnd() {
                    self.copy_file(hwnd, true);
                }
            }
            #[cfg(windows)]
            Key::Named(NamedKey::Delete) if !self.mods.control_key() && !self.mods.alt_key() && !ev.repeat => {
                if let Some(hwnd) = self.hwnd() {
                    self.delete_image(hwnd, shift);
                }
            }
            // 그림이 창보다 크면 방향키/WASD로 이동, 가로는 끝에 닿으면 장 넘김
            Key::Named(NamedKey::ArrowRight) | Key::Character("d" | "D" | "l" | "n" | "L" | "N") => self.side(jump),
            Key::Named(NamedKey::ArrowLeft) | Key::Character("a" | "A" | "h" | "p" | "H" | "P") => self.side(-jump),
            Key::Named(NamedKey::Backspace) => self.step(-1),
            Key::Named(NamedKey::ArrowDown) | Key::Character("s" | "j") => {
                let wh = self.last_geo.map(|g| g.wh as f64).unwrap_or(0.0);
                self.scroll(wh * 0.15, true);
            }
            Key::Named(NamedKey::ArrowUp) | Key::Character("w" | "k") => {
                let wh = self.last_geo.map(|g| g.wh as f64).unwrap_or(0.0);
                self.scroll(-wh * 0.15, true);
            }
            Key::Named(NamedKey::Space) => self.page(!shift),
            Key::Named(NamedKey::PageDown) => self.page(true),
            Key::Named(NamedKey::PageUp) => self.page(false),
            Key::Named(NamedKey::Home) | Key::Character("g") => self.go(0, Place::Top),
            Key::Named(NamedKey::End) | Key::Character("G") => self.go(self.src.len() as isize - 1, Place::Top),
            Key::Character("+" | "=") => self.zoom_by(1.25, None),
            Key::Character("-" | "_") => self.zoom_by(0.8, None),
            Key::Character("1") => self.set_zoom(Zoom::Manual(1.0)),
            Key::Character("2") => self.set_zoom(Zoom::FitWidth),
            Key::Character("3") => self.set_zoom(Zoom::Fit),
            Key::Character("f") | Key::Named(NamedKey::F11 | NamedKey::Enter) => self.toggle_fullscreen(),
            Key::Character("i") => self.toggle_info(),
            Key::Character("e") => self.toggle_exif(),
            Key::Character("?") | Key::Named(NamedKey::F1) => self.toggle_help(),
            Key::Character(".") => self.toggle_playback(),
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

    #[cfg(windows)]
    fn hwnd(&self) -> Option<HWND> {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let RawWindowHandle::Win32(h) = self.window.as_ref()?.window_handle().ok()?.as_raw() else { return None };
        Some(h.hwnd.get())
    }

    #[cfg(windows)]
    fn active_image(&self) -> Option<&Decoded> {
        // 장을 넘겨 불러오는 중에는 이전 장과 요청한 장을 혼동하지 않도록 함.
        let (i, img) = self.shown.as_ref()?;
        if *i != self.cur {
            return None;
        }
        img.as_ref().as_ref().ok()
    }

    #[cfg(windows)]
    fn active_file(&self) -> Option<PathBuf> {
        self.active_image()?;
        self.src.entry_path(self.cur).filter(|p| win::editable_file(p))
    }

    #[cfg(windows)]
    fn copy_image(&mut self, hwnd: HWND) {
        let Some(d) = self.active_image() else { return };
        let result = if d.pw != d.w {
            // 맞춤 축소본이면 원본을 다시 읽어 복사
            source::Reader::new(&self.src)
                .read(self.cur)
                .and_then(|data| decode::decode(data, &self.src.entries[self.cur].name).map_err(std::io::Error::other))
                .and_then(|full| win::copy_image(hwnd, &full, &full.px))
        } else {
            let (px, _) = self.anim.as_ref().and_then(|p| p.pixels(d.px.len())).unwrap_or((&d.px, 0));
            win::copy_image(hwnd, d, px)
        };
        self.clipboard_result(result);
    }

    #[cfg(windows)]
    fn copy_file(&mut self, hwnd: HWND, cut: bool) {
        let Some(path) = self.active_file() else { return };
        self.clipboard_result(win::copy_file(hwnd, &path, cut));
    }

    #[cfg(windows)]
    fn clipboard_result(&mut self, result: std::io::Result<()>) {
        self.status = result.err().map(|e| format!("클립보드: {e}"));
        self.redraw();
    }

    #[cfg(windows)]
    fn delete_image(&mut self, hwnd: HWND, permanent: bool) {
        let Some(path) = self.active_file() else { return };
        match win::delete_file(hwnd, &path, permanent) {
            Ok(true) => {
                self.src.entries.remove(self.cur);
                self.reload_source(self.cur.min(self.src.len().saturating_sub(1)));
            }
            Ok(false) => return,
            Err(e) => self.status = Some(format!("{}: {e}", path.display())),
        }
        self.redraw();
    }

    #[cfg(windows)]
    fn context_menu(&mut self) {
        use win::MenuCmd::*;
        let Some(hwnd) = self.hwnd() else { return };
        let state = win::MenuState {
            zoom: self.zoom_anim.as_ref().map_or(self.zoom, |z| z.end_mode),
            info: self.settings.show_info,
            exif: self.settings.show_exif,
            help: self.help,
            fullscreen: self.window.as_ref().is_some_and(|w| w.fullscreen().is_some()),
            paused: self.anim.as_ref().map(|p| p.paused),
            image: self.active_image().is_some(),
            editable: self.active_file().is_some(),
            multiple: self.src.len() > 1,
            archive: self.src.kind != source::Kind::Dir,
        };
        match win::context_menu(hwnd, state) {
            Some(View(z)) => self.set_zoom(z),
            Some(ZoomBy(f)) => self.zoom_by(f, None),
            Some(First) => self.go(0, Place::Top),
            Some(Last) => self.go(self.src.len() as isize - 1, Place::Top),
            Some(Step(d)) => self.step(d),
            Some(Archive(d)) => self.sibling(d),
            Some(Fullscreen) => self.toggle_fullscreen(),
            Some(Playback) => self.toggle_playback(),
            Some(Help) => self.toggle_help(),
            Some(ToggleInfo) => self.toggle_info(),
            Some(ToggleExif) => self.toggle_exif(),
            Some(CopyImage) => self.copy_image(hwnd),
            Some(CopyFile) => self.copy_file(hwnd, false),
            Some(Cut) => self.copy_file(hwnd, true),
            Some(Recycle) => self.delete_image(hwnd, false),
            Some(Preferences) => {
                if let Some((wheel_zoom, reset_zoom)) =
                    win::preferences(hwnd, self.settings.wheel_zoom, self.settings.reset_zoom_on_navigation)
                {
                    self.settings.wheel_zoom = wheel_zoom;
                    self.settings.reset_zoom_on_navigation = reset_zoom;
                    self.sync_loader_fit();
                }
            }
            None => {}
        }
    }

    /// 다른 OS는 메뉴 대신 정보 표시만 토글
    #[cfg(not(windows))]
    fn context_menu(&mut self) {
        self.toggle_info();
    }

    fn sibling(&mut self, d: isize) {
        if let Some(p) = self.src.sibling_archive(d) {
            self.open(p);
        }
    }

    // ───────────── 렌더링 ─────────────

    fn draw(&mut self, show_window: bool) -> bool {
        let Some(win) = self.window.clone() else { return false };
        let size = win.inner_size();
        let (Some(nw), Some(nh)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else { return false };
        let (ww, wh) = (size.width, size.height);

        self.update_full(ww, wh);
        // 현재 인덱스가 로드됐으면 표시 이미지 교체 (원본이 와 있으면 원본)
        let full = self.full.as_ref().filter(|f| f.0 == self.cur).and_then(|f| f.2.clone()).filter(|r| r.is_ok());
        if let Some(img) = full.or_else(|| self.cache.get(&self.cur).cloned()) {
            if let Some((_, shown)) = self.shown.as_ref().filter(|(i, _)| *i == self.cur) {
                // 같은 장의 해상도만 바뀜: 배율·위치·애니메이션은 그대로
                if !Arc::ptr_eq(shown, &img) {
                    self.shown = Some((self.cur, img));
                }
            } else {
                self.anim = img.as_ref().as_ref().ok().and_then(|d| d.anim.as_ref()).map(Player::start);
                self.shown = Some((self.cur, img));
                if let Some(p) = self.place.take() {
                    // 새 장이 표시될 때 적용해야 로딩 중인 이전 장의 배율이 바뀌지 않음.
                    if self.settings.reset_zoom_on_navigation {
                        self.zoom = Zoom::Fit;
                        self.zoom_anim = None;
                    }
                    self.ox = 0.0;
                    self.oy = match p {
                        Place::Top => 0.0,
                        Place::Bottom => f64::MAX,
                    };
                }
            }
        }

        let now = Instant::now();
        self.step_zoom(now);
        self.step_scroll(now);
        self.last_frame = now;
        // 확대/축소 전환 중에는 빠른 nearest 샘플링, 끝나면 고품질
        let fast = self.zoom_anim.is_some();
        let mut frame = std::mem::take(&mut self.scaled);
        let geo = self.current().map(|d| (d.w, d.h)).map(|(iw, ih)| self.geometry(iw, ih, ww, wh));
        self.last_geo = geo;
        let (vx, vy) = geo.map(|g| self.view_origin(&g)).unwrap_or_default();

        let Some(surface) = self.surface.as_mut() else { return false };
        if surface.resize(nw, nh).is_err() {
            return false;
        }
        let Ok(mut buf) = surface.buffer_mut() else { return false };
        buf.fill(BG);

        let generation = self.generation;
        if let (Some(g), Some((idx, img))) = (geo, self.shown.as_ref()) {
            if let Ok(d) = img.as_ref() {
                // 애니메이션이면 현재 프레임, 아니면 첫(유일한) 프레임
                let (px, serial) = self.anim.as_ref()
                    .and_then(|p| p.pixels(d.px.len()))
                    .unwrap_or((&d.px, 0));
                let (vx, vy) = (vx as i64, vy as i64);
                // 화면에 그릴 영역
                let dx0 = (-vx).max(0) as usize;
                let dy0 = (-vy).max(0) as usize;
                let sx0 = vx.max(0) as usize;
                let sy0 = vy.max(0) as usize;
                let cw = (g.sw as usize - sx0).min(ww as usize - dx0);
                let ch = (g.sh as usize - sy0).min(wh as usize - dy0);
                let ww = ww as usize;

                let direct = g.sw == d.pw && g.sh == d.ph;
                let cacheable = (g.sw as u64) * (g.sh as u64) <= SCALE_CACHE_MAX_PX;
                // 축소본을 그 해상도 이상으로 확대 중 (원본 대기): 큰 캐시 없이 nearest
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
                    // SVG 아주 큰 확대: 전체를 그리면 메모리가 커서 화면에 보이는 영역만 벡터로 그림
                    let v = decode::render_svg_region(t, g.sw, g.sh, sx0 as u32, sy0 as u32, cw as u32, ch as u32);
                    for y in 0..ch {
                        let t = (dy0 + y) * ww + dx0;
                        buf[t..t + cw].copy_from_slice(&v[y * cw..(y + 1) * cw]);
                    }
                } else {
                    // 아주 큰 확대: nearest 실시간 샘플링 (메모리 절약). 원본 좌표 → 버퍼 좌표
                    let (kx, ky) = (d.pw as f64 / d.w as f64 / g.s, d.ph as f64 / d.h as f64 / g.s);
                    let xmap: Vec<usize> = (0..cw)
                        .map(|i| (((sx0 + i) as f64 + 0.5) * kx).min(d.pw as f64 - 1.0) as usize)
                        .collect();
                    for y in 0..ch {
                        let sy = (((sy0 + y) as f64 + 0.5) * ky).min(d.ph as f64 - 1.0) as usize;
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

        // 오버레이
        let scale = win.scale_factor() as f32;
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
            // 불러오는 중에는 이전 장의 크기가 새 파일명 옆에 보이지 않도록 생략
            match current {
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
        let size = (ww as usize, wh as usize);
        let margin = (10.0 * scale).round() as usize;
        let mut bottom = size.1.saturating_sub(margin);
        let width = box_width(&mut self.text, lines.iter().chain(exif).map(String::as_str), scale);
        if !lines.is_empty() {
            let top = draw_box(&mut self.text, &mut buf, size, &lines, scale, width, Some(bottom));
            bottom = top.saturating_sub((6.0 * scale).round() as usize);
        }
        if !exif.is_empty() {
            draw_box(&mut self.text, &mut buf, size, exif, scale, width, Some(bottom));
        }
        if self.help {
            let width = box_width(&mut self.text, HELP.iter().copied(), scale);
            draw_box(&mut self.text, &mut buf, size, HELP, scale, width, None);
        }
        if show_window {
            show(&win);
        }
        win.pre_present_notify();
        buf.present().is_ok()
    }
}

/// 다음 장을 맞춤 축소본으로 디코딩할지 (확대 유지 이동 시 2회 디코딩 방지)
fn next_page_uses_fit(zoom: Zoom, reset_zoom_on_navigation: bool) -> bool {
    reset_zoom_on_navigation || zoom == Zoom::Fit
}

fn scale_for_mode(zoom: Zoom, iw: u32, ih: u32, ww: u32, wh: u32) -> f64 {
    let (fx, fy) = (ww as f64 / iw as f64, wh as f64 / ih as f64);
    match zoom {
        // 창보다 큰 그림만 줄임 (작은 그림은 원본 크기로 가운데)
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
    #[cfg(windows)]
    "Ctrl+C / Ctrl+X  copy image / cut file",
    #[cfg(windows)]
    "Ctrl+Shift+C     copy file",
    #[cfg(windows)]
    "Del / Shift+Del  recycle / permanently delete",
    "Q / Esc          quit",
];

fn box_width<'a>(text: &mut font::Text, lines: impl Iterator<Item = &'a str>, scale: f32) -> usize {
    let tw = lines.map(|line| text.measure(line)).fold(0.0f32, f32::max);
    (tw + (8.0 * scale).round() * 2.0).ceil() as usize
}

fn draw_box(
    text: &mut font::Text, buf: &mut [u32], (ww, wh): (usize, usize),
    lines: &[impl AsRef<str>], scale: f32, width: usize, bottom: Option<usize>,
) -> usize {
    let pad = (8.0 * scale).round();
    let margin = (10.0 * scale).round() as usize;
    let lh = text.line_height();
    let bh = (lh * lines.len() as f32 + pad * 2.0).ceil() as usize;
    let x0 = margin.min(ww);
    let x1 = x0 + width.min(ww - x0);
    let y0 = bottom.map_or(margin.min(wh), |y| y.saturating_sub(bh));
    let y1 = (y0 + bh).min(bottom.unwrap_or(wh));
    for y in y0..y1 {
        for p in &mut buf[y * ww + x0..y * ww + x1] {
            *p = ((*p >> 2) & 0x3F3F3F) + 0x0A0A0A; // 어둡게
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

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let cfg = &mut self.settings;
        // 저장된 위치가 지금 연결된 모니터 안에 있을 때만 사용 (모니터를 뺀 경우 화면 밖에 뜨지 않게)
        let position = cfg.window_x.zip(cfg.window_y).filter(|&(x, y)| {
            el.available_monitors().any(|m| {
                let (p, s) = (m.position(), m.size());
                let (cx, cy) = (x + 100, y + 20); // 제목줄 근처 한 점
                cx >= p.x && cy >= p.y && cx < p.x + s.width as i32 && cy < p.y + s.height as i32
            })
        });
        let mut attrs = Window::default_attributes()
            .with_title("rustimgview")
            .with_visible(false)
            .with_inner_size(LogicalSize::new(cfg.window_width, cfg.window_height))
            .with_maximized(cfg.maximized)
            .with_fullscreen(cfg.fullscreen.then_some(Fullscreen::Borderless(None)));
        if let Some((x, y)) = position {
            attrs = attrs.with_position(PhysicalPosition::new(x, y));
        } else {
            (cfg.window_x, cfg.window_y) = (None, None);
        }
        // 제목줄/작업표시줄 아이콘: exe에 넣은 리소스 1번 (build.rs)
        #[cfg(windows)]
        let attrs = {
            use winit::platform::windows::IconExtWindows;
            attrs.with_window_icon(winit::window::Icon::from_resource(1, None).ok())
        };
        #[cfg(all(unix, not(target_os = "macos")))]
        let attrs = {
            use winit::platform::wayland::WindowAttributesExtWayland;
            attrs.with_name("rustimgview", "rustimgview")
        };
        let win = Rc::new(el.create_window(attrs).expect("window"));
        let size = win.inner_size();
        self.set_viewport(size.width, size.height);
        let ctx = softbuffer::Context::new(win.clone()).expect("softbuffer context");
        self.surface = Some(softbuffer::Surface::new(&ctx, win.clone()).expect("softbuffer surface"));
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            self.dnd = dnd::Dnd::new(&*win, self.proxy.clone());
        }
        self.window = Some(win);
        self.update_title();
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if let Startup::Waiting(deadline) = self.startup {
            let loading = self.src.len() != 0 && !self.cache.contains_key(&self.cur);
            if loading && Instant::now() < deadline {
                el.set_control_flow(ControlFlow::WaitUntil(deadline));
                return;
            }
            self.startup = if loading { Startup::Loading } else { Startup::Done };
            if !self.draw(true) {
                if let Some(win) = &self.window {
                    show(win);
                    self.redraw();
                }
            }
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        if let Some(d) = &mut self.dnd {
            d.dispatch();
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
        el.set_control_flow(wake.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
        if redraw {
            self.redraw();
        }
    }

    /// 종료 시 창 크기 저장 (전체화면이면 이전 값 유지)
    fn exiting(&mut self, _el: &ActiveEventLoop) {
        let Some(w) = &self.window else { return };
        self.settings.maximized = w.is_maximized();
        self.settings.fullscreen = w.fullscreen().is_some();
        let s = w.inner_size();
        (self.settings.view_width, self.settings.view_height) = (Some(s.width), Some(s.height));
        self.settings.save();
    }

    fn user_event(&mut self, _el: &ActiveEventLoop, ev: UserEvent) {
        let (generation, idx, img) = match ev {
            UserEvent::Loaded { generation, idx, img, full: None } => (generation, idx, img),
            UserEvent::Loaded { generation, idx, img, full: Some(id) } => {
                // 기다리던 원본만 받음 (맞춤 복귀·장 이동·소스 변경 후 도착한 것은 버림)
                if let Some(f) = self.full.as_mut().filter(|f| generation == self.generation && f.0 == idx && f.1 == id) {
                    if let Err(e) = img.as_ref() {
                        self.status = Some(format!("원본: {e}"));
                    }
                    f.2 = Some(img);
                    self.redraw();
                }
                return;
            }
            #[cfg(all(unix, not(target_os = "macos")))]
            UserEvent::Dropped(path, offer) => {
                if let Some(d) = &self.dnd {
                    d.finish(offer);
                }
                if let Some(p) = path {
                    self.open(p);
                }
                return;
            }
        };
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
            WindowEvent::RedrawRequested if !matches!(self.startup, Startup::Waiting(_)) => {
                self.draw(false);
            }
            WindowEvent::Resized(size) => {
                self.set_viewport(size.width, size.height);
                if let Some(w) = self.window.as_ref().filter(|w| !w.is_maximized() && w.fullscreen().is_none()) {
                    let l = size.to_logical::<f64>(w.scale_factor());
                    (self.settings.window_width, self.settings.window_height) = (l.width, l.height);
                }
                self.redraw();
            }
            WindowEvent::Moved(p) => {
                if self.window.as_ref().is_some_and(|w| !w.is_maximized() && w.fullscreen().is_none()) {
                    (self.settings.window_x, self.settings.window_y) = (Some(p.x), Some(p.y));
                }
            }
            WindowEvent::Focused(false) => {
                self.left_button = LeftButton::Up;
                self.last_click = None;
                if let Some(w) = &self.window {
                    w.set_cursor(CursorIcon::Default);
                }
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Right, .. } => {
                self.left_button = LeftButton::Up;
                self.last_click = None;
                self.context_menu();
            }
            WindowEvent::ModifiersChanged(m) => self.mods = m.state(),
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state == ElementState::Pressed {
                    self.key(el, event);
                }
            }
            WindowEvent::DroppedFile(p) => self.open(p),
            WindowEvent::MouseWheel { delta, .. } => {
                self.last_click = None;
                let wh = self.last_geo.map(|g| g.wh as f64).unwrap_or(800.0);
                // 설정에 따라 휠/Ctrl+휠 중 하나는 확대/축소, 다른 하나는 이동
                if self.mods.control_key() != self.settings.wheel_zoom {
                    // 휠 한 칸 = 1.25배, 터치패드는 이동량에 비례
                    let f = match delta {
                        MouseScrollDelta::LineDelta(_, y) => 1.25f64.powf(y as f64),
                        MouseScrollDelta::PixelDelta(PhysicalPosition { y, .. }) => (y * 0.004).exp(),
                    };
                    self.zoom_by(f, Some(self.cursor));
                } else {
                    // 마우스 휠은 부드럽게, 터치패드는 이미 연속 입력이라 즉시
                    match delta {
                        MouseScrollDelta::LineDelta(_, y) => self.wheel(-(y as f64) * wh * 0.15, true),
                        MouseScrollDelta::PixelDelta(PhysicalPosition { y, .. }) => self.wheel(-y, false),
                    }
                }
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                if state == ElementState::Pressed {
                    self.left_button = LeftButton::Pressed(Click { at: Instant::now(), pos: self.cursor });
                } else if let LeftButton::Pressed(click) = std::mem::take(&mut self.left_button) {
                    let previous = self.last_click.take();
                    if click.at.elapsed() <= DOUBLE_CLICK_TIME {
                        if previous.is_some_and(|p| click.follows(p, self.click_distance())) {
                            self.double_click_zoom();
                        } else {
                            self.last_click = Some(click);
                        }
                    }
                }
                if let Some(w) = &self.window {
                    w.set_cursor(if state == ElementState::Pressed { CursorIcon::Grabbing } else { CursorIcon::Default });
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let p = (position.x, position.y);
                let drag_from = match self.left_button {
                    LeftButton::Dragging => Some(self.cursor),
                    LeftButton::Pressed(click) if !click.near(p, self.click_distance()) => {
                        self.left_button = LeftButton::Dragging;
                        self.last_click = None;
                        self.finish_zoom();
                        self.scroll_anim = None;
                        Some(click.pos)
                    }
                    _ => None,
                };
                if let Some((lx, ly)) = drag_from {
                    self.ox -= p.0 - lx;
                    self.oy -= p.1 - ly;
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

#[cfg(test)]
mod tests {
    use super::{CLICK_DISTANCE, Click, DOUBLE_CLICK_TIME, Instant, Zoom, next_page_uses_fit};

    #[test]
    fn next_page_uses_fit_only_when_effective_zoom_is_fit() {
        assert!(next_page_uses_fit(Zoom::Fit, false));
        assert!(!next_page_uses_fit(Zoom::FitWidth, false));
        assert!(!next_page_uses_fit(Zoom::Manual(1.0), false));
        assert!(next_page_uses_fit(Zoom::Fit, true));
        assert!(next_page_uses_fit(Zoom::FitWidth, true));
        assert!(next_page_uses_fit(Zoom::Manual(2.0), true));
    }

    #[test]
    fn double_click_requires_nearby_presses_in_time() {
        let first = Click { at: Instant::now(), pos: (20.0, 30.0) };
        let nearby = Click { at: first.at + DOUBLE_CLICK_TIME, pos: (22.0, 29.0) };
        assert!(nearby.follows(first, CLICK_DISTANCE));
        assert!(!Click { pos: (25.0, 30.0), ..nearby }.follows(first, CLICK_DISTANCE));
        assert!(!Click { at: nearby.at + DOUBLE_CLICK_TIME, ..nearby }.follows(first, CLICK_DISTANCE));
    }

    /// 수동 점검용: PROBE=<경로> cargo test --release probe -- --ignored --nocapture
    #[test]
    #[ignore]
    fn probe() {
        let p = std::env::var("PROBE").expect("PROBE env");
        let (src, _) = crate::source::Source::open(p.as_ref()).unwrap();
        let mut r = crate::source::Reader::new(&src);
        let t0 = Instant::now();
        for (i, e) in src.entries.iter().enumerate() {
            let t = Instant::now();
            // PROBE_FIT=1280x900: 앱처럼 맞춤 보기용으로 디코딩
            let fit = std::env::var("PROBE_FIT").ok().and_then(|v| {
                let (w, h) = v.split_once('x')?;
                Some((w.parse().ok()?, h.parse().ok()?))
            });
            let res = r.read(i).map_err(|e| e.to_string()).and_then(|d| match fit {
                Some(v) => crate::decode::decode_fit(d, &e.name, || Some(v)),
                None => crate::decode::decode(d, &e.name),
            });
            match res {
                Ok(d) => println!(
                    "{:<24} {}x{} ({}x{}) {:<5} {:>8}B anim={} {:?}",
                    e.name,
                    d.w,
                    d.h,
                    d.pw,
                    d.ph,
                    d.format,
                    d.bytes,
                    d.anim.is_some(),
                    t.elapsed()
                ),
                Err(err) => println!("{:<24} ERR {err}", e.name),
            }
        }
        println!("total {:?}", t0.elapsed());
    }
}
