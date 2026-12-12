#![cfg_attr(windows, windows_subsystem = "windows")]
// Linux는 테스트(cargo test / probe) 전용이라 비-테스트 스텁 빌드에서만 dead_code 억제
#![cfg_attr(all(not(windows), not(test)), allow(dead_code))]

#[cfg(windows)]
mod app;
mod avif;
mod decode;
#[cfg(windows)]
mod font;
mod heic;
mod metadata;
mod settings;
mod source;
#[cfg(windows)]
mod win;
#[cfg(windows)]
mod window;

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// 로더 작업: (장 번호, 원본 요청 ID). ID가 없으면 맞춤 보기용(큰 이미지는 축소본)
type Job = (usize, Option<u64>);

/// 미리 읽어 둘 장: 현재, 다음, 이전 순서. 마지막 장에서는 처음 장을 다음으로 미리 읽음.
/// 첫 장에서 마지막 장은 읽지 않음: 솔리드 7z는 마지막 장을 꺼내려면 블록 전체를 풀어야 함
fn neighbor_pages(cur: usize, n: usize) -> Vec<usize> {
    let mut v = vec![cur, (cur + 1) % n];
    if cur > 0 {
        v.push(cur - 1);
    }
    v.dedup(); // 1~2장일 때 같은 장이 겹침
    v
}

fn replace_fit_jobs(queue: &mut VecDeque<Job>, inflight: Option<Job>, want: &[usize]) {
    *queue = want.iter().map(|&i| (i, None)).filter(|&j| Some(j) != inflight).collect();
}

fn enqueue_full_job(queue: &mut VecDeque<Job>, inflight: Option<Job>, idx: usize, id: u64) {
    // 이전 원본 요청이 쌓이지 않도록 대기열의 기존 원본 작업을 지우고 최신 1건만 유지
    queue.retain(|j| j.1.is_none());
    let job = (idx, Some(id));
    if inflight != Some(job) {
        queue.push_front(job);
    }
}

fn cancel_full_jobs(queue: &mut VecDeque<Job>) {
    queue.retain(|j| j.1.is_none());
}

fn should_skip_repeat_key(repeat: bool, has_queued_keydown: bool) -> bool {
    repeat && has_queued_keydown
}

/// 마지막 줌 입력 후 고품질 리사이즈·원본 요청을 실행하기까지의 대기 시간
const ZOOM_SETTLE: Duration = Duration::from_millis(150);

/// 줌 디바운스·전환·드래그 리사이즈 중에는 고품질 리사이즈 대신 nearest 유지
fn fast_resize_active(
    now: Instant,
    zoom_anim: bool,
    zoom_settle: Option<Instant>,
    resizing: bool,
) -> bool {
    zoom_anim || resizing || zoom_settle.is_some_and(|t| now < t)
}

/// 줌 애니메이션이 끝난 뒤 디바운스 마감에 따른 다음 동작 판정:
/// (지금 고품질 재렌더가 필요한지, 다음 타이머 마감 시각)
fn zoom_settle_tick(
    now: Instant,
    zoom_anim: bool,
    zoom_settle: Option<Instant>,
) -> (bool, Option<Instant>) {
    if zoom_anim {
        return (false, None);
    }
    match zoom_settle {
        Some(deadline) if now >= deadline => (true, None),
        Some(deadline) => (false, Some(deadline)),
        None => (false, None),
    }
}

/// 같은 Ctrl 상태의 연속 WM_MOUSEWHEEL을 한 번에 합산
struct WheelBatch {
    ctrl: bool,
    delta: i32,
    smooth: bool,
}

impl WheelBatch {
    fn new(delta: i16, ctrl: bool) -> Self {
        Self { ctrl, delta: i32::from(delta), smooth: delta % 120 == 0 }
    }

    fn try_push(&mut self, delta: i16, ctrl: bool) -> bool {
        if ctrl != self.ctrl {
            return false;
        }
        self.delta = self.delta.saturating_add(i32::from(delta));
        self.smooth &= delta % 120 == 0;
        true
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Zoom {
    Fit,
    FitWidth,
    Manual(f64),
}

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

/// 다음 장을 맞춤 축소본으로 디코딩할지 (확대 유지 이동 시 2회 디코딩 방지)
fn next_page_uses_fit(zoom: Zoom, reset_zoom_on_navigation: bool) -> bool {
    reset_zoom_on_navigation || zoom == Zoom::Fit
}

#[cfg(not(windows))]
fn main() {
    eprintln!("rustimgview는 Windows 전용입니다.");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    window::run();
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::{
        CLICK_DISTANCE, Click, DOUBLE_CLICK_TIME, Instant, WheelBatch, ZOOM_SETTLE, Zoom,
        cancel_full_jobs, enqueue_full_job, fast_resize_active, neighbor_pages, next_page_uses_fit,
        replace_fit_jobs, should_skip_repeat_key, zoom_settle_tick,
    };

    #[test]
    fn zoom_settle_keeps_nearest_until_deadline_then_triggers_hq_once() {
        let t0 = Instant::now();
        let settle = Some(t0 + ZOOM_SETTLE);

        // 전환 중이나 마감 전에는 nearest 유지, 전환 종료 후에는 마감 시각을 wake로 반환
        assert!(fast_resize_active(t0, true, settle, false));
        assert_eq!(zoom_settle_tick(t0, true, settle), (false, None));
        assert!(fast_resize_active(t0 + std::time::Duration::from_millis(120), false, settle, false));
        assert_eq!(
            zoom_settle_tick(t0 + std::time::Duration::from_millis(120), false, settle),
            (false, settle)
        );

        // 마감 도래 시 고품질 리사이즈 1회 트리거
        assert!(!fast_resize_active(t0 + ZOOM_SETTLE, false, settle, false));
        assert_eq!(zoom_settle_tick(t0 + ZOOM_SETTLE, false, settle), (true, None));
        assert!(!fast_resize_active(t0 + ZOOM_SETTLE, false, None, false));
        assert!(fast_resize_active(t0 + ZOOM_SETTLE, false, None, true));
    }

    #[test]
    fn wheel_batch_coalesces_matching_ctrl_and_tracks_precision_deltas() {
        let mut b = WheelBatch::new(120, false);
        assert!(b.try_push(120, false));
        assert!(b.try_push(-120, false));
        assert_eq!((b.delta, b.smooth), (120, true));
        // Ctrl 상태가 달라지면 합산 중단
        assert!(!b.try_push(120, true));
        assert_eq!(b.delta, 120);
        // 정밀 터치패드(120 미만)가 섞이면 smooth 해제
        assert!(b.try_push(30, false));
        assert_eq!((b.delta, b.smooth), (150, false));
    }

    #[test]
    fn loader_queue_dedupes_and_cancels_full_requests() {
        let mut q = VecDeque::new();
        replace_fit_jobs(&mut q, Some((0, None)), &[0, 1, 2]);
        assert_eq!(q, VecDeque::from([(1, None), (2, None)]));

        // 원본 요청을 여러 번 넣어도 최신 1건만 맨 앞에 남고 맞춤 요청은 유지됨
        enqueue_full_job(&mut q, None, 0, 1);
        enqueue_full_job(&mut q, None, 0, 2);
        enqueue_full_job(&mut q, None, 0, 3);
        assert_eq!(q, VecDeque::from([(0, Some(3)), (1, None), (2, None)]));

        // 원본이 필요 없어지면 대기열의 원본 요청만 제거
        cancel_full_jobs(&mut q);
        assert_eq!(q, VecDeque::from([(1, None), (2, None)]));
    }

    #[test]
    fn repeat_keydown_skips_only_when_queued_and_repeated() {
        assert!(!should_skip_repeat_key(false, false));
        assert!(!should_skip_repeat_key(false, true));
        assert!(!should_skip_repeat_key(true, false));
        assert!(should_skip_repeat_key(true, true));
    }

    #[test]
    fn neighbor_pages_wrap_and_skip_duplicates() {
        assert_eq!(neighbor_pages(0, 5), [0, 1]);
        assert_eq!(neighbor_pages(2, 5), [2, 3, 1]);
        assert_eq!(neighbor_pages(4, 5), [4, 0, 3]);
        assert_eq!(neighbor_pages(1, 2), [1, 0]);
        assert_eq!(neighbor_pages(0, 1), [0]);
    }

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
