#![cfg_attr(windows, windows_subsystem = "windows")]
#![cfg_attr(all(not(windows), not(test)), allow(dead_code))]

#[cfg(windows)]
mod app;
mod avif;
mod decode;
#[cfg(windows)]
mod font;
mod heic;
mod metadata;
mod orient;
mod raw;
mod settings;
mod source;
#[cfg(windows)]
mod win;
#[cfg(windows)]
mod window;

use std::collections::VecDeque;
use std::time::{Duration, Instant};

type Job = (usize, Option<u64>);

fn neighbor_pages(cur: usize, n: usize) -> Vec<usize> {
    let mut v = vec![cur, (cur + 1) % n];
    if cur > 0 {
        v.push(cur - 1);
    }
    v.dedup();
    v
}

fn replace_fit_jobs(queue: &mut VecDeque<Job>, inflight: Option<Job>, want: &[usize]) -> bool {
    *queue = want.iter().map(|&i| (i, None)).filter(|&j| Some(j) != inflight).collect();
    inflight.is_none_or(|(i, full)| full.is_none() && want.contains(&i))
}

fn enqueue_full_job(queue: &mut VecDeque<Job>, inflight: Option<Job>, idx: usize, id: u64) -> bool {
    queue.retain(|j| j.1.is_none());
    let job = (idx, Some(id));
    if inflight != Some(job) {
        queue.push_front(job);
    }
    inflight.is_none_or(|j| j.1.is_none() || j == job)
}

fn cancel_full_jobs(queue: &mut VecDeque<Job>, inflight: Option<Job>) -> bool {
    queue.retain(|j| j.1.is_none());
    inflight.is_none_or(|j| j.1.is_none())
}

fn fill_outside(buf: &mut [u32], ww: usize, drawn: Option<(usize, usize, usize, usize)>) {
    let Some((x, y, w, h)) = drawn.filter(|&(_, _, w, h)| w > 0 && h > 0) else {
        buf.fill(decode::BG);
        return;
    };
    buf[..y * ww].fill(decode::BG);
    buf[(y + h) * ww..].fill(decode::BG);
    for row in buf[y * ww..(y + h) * ww].chunks_exact_mut(ww) {
        row[..x].fill(decode::BG);
        row[x + w..].fill(decode::BG);
    }
}

fn should_skip_repeat_key(repeat: bool, has_queued_keydown: bool) -> bool {
    repeat && has_queued_keydown
}

const ZOOM_SETTLE: Duration = Duration::from_millis(150);

fn fast_resize_active(
    now: Instant,
    zoom_anim: bool,
    zoom_settle: Option<Instant>,
    resizing: bool,
) -> bool {
    zoom_anim || resizing || zoom_settle.is_some_and(|t| now < t)
}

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
const CLICK_DISTANCE: f64 = 4.0;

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

fn next_page_uses_fit(zoom: Zoom, reset_zoom_on_navigation: bool) -> bool {
    reset_zoom_on_navigation || zoom == Zoom::Fit
}

fn format_label(format: &str, name: &str) -> String {
    let ext = source::ext_of(name).to_uppercase();
    if ext.is_empty() || format == ext || (format == "JPEG" && ext == "JPG") || format.starts_with("RAW ") {
        format.to_string()
    } else {
        format!("{format} ({ext})")
    }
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
        cancel_full_jobs, enqueue_full_job, fast_resize_active, fill_outside, format_label, neighbor_pages,
        next_page_uses_fit, replace_fit_jobs, should_skip_repeat_key, zoom_settle_tick,
    };

    #[test]
    fn zoom_settle_keeps_nearest_until_deadline_then_triggers_hq_once() {
        let t0 = Instant::now();
        let settle = Some(t0 + ZOOM_SETTLE);

        assert!(fast_resize_active(t0, true, settle, false));
        assert_eq!(zoom_settle_tick(t0, true, settle), (false, None));
        assert!(fast_resize_active(t0 + std::time::Duration::from_millis(120), false, settle, false));
        assert_eq!(
            zoom_settle_tick(t0 + std::time::Duration::from_millis(120), false, settle),
            (false, settle)
        );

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
        assert!(!b.try_push(120, true));
        assert_eq!(b.delta, 120);
        assert!(b.try_push(30, false));
        assert_eq!((b.delta, b.smooth), (150, false));
    }

    #[test]
    fn loader_queue_dedupes_and_cancels_full_requests() {
        let mut q = VecDeque::new();
        assert!(replace_fit_jobs(&mut q, Some((0, None)), &[0, 1, 2]));
        assert_eq!(q, VecDeque::from([(1, None), (2, None)]));

        enqueue_full_job(&mut q, None, 0, 1);
        enqueue_full_job(&mut q, None, 0, 2);
        enqueue_full_job(&mut q, None, 0, 3);
        assert_eq!(q, VecDeque::from([(0, Some(3)), (1, None), (2, None)]));

        assert!(cancel_full_jobs(&mut q, Some((1, None))));
        assert_eq!(q, VecDeque::from([(1, None), (2, None)]));
    }

    #[test]
    fn loader_drops_inflight_jobs_nobody_wants_anymore() {
        let mut q = VecDeque::new();
        assert!(!replace_fit_jobs(&mut q, Some((0, None)), &[5, 6, 4]));
        assert!(!replace_fit_jobs(&mut q, Some((0, Some(7))), &[0, 1]));
        assert!(enqueue_full_job(&mut q, Some((0, Some(7))), 0, 7));
        assert!(!enqueue_full_job(&mut q, Some((0, Some(7))), 3, 8));
        assert!(enqueue_full_job(&mut q, Some((3, None)), 3, 8));
        assert!(!cancel_full_jobs(&mut q, Some((3, Some(8)))));
        assert!(replace_fit_jobs(&mut q, None, &[1]));
    }

    #[test]
    fn fill_outside_keeps_only_the_drawn_rect() {
        let mut buf = [7u32; 20];
        fill_outside(&mut buf, 5, Some((1, 1, 2, 2)));
        let kept: Vec<usize> = (0..20).filter(|&i| buf[i] == 7).collect();
        assert_eq!(kept, [6, 7, 11, 12]);
        assert!(buf.iter().all(|&p| p == 7 || p == crate::decode::BG));
        fill_outside(&mut buf, 5, None);
        assert!(buf.iter().all(|&p| p == crate::decode::BG));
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

    #[test]
    fn format_label_avoids_duplicate_raw_and_empty_ext() {
        assert_eq!(format_label("RAW CR3", "IMG_0001.CR3"), "RAW CR3");
        assert_eq!(format_label("JPEG", "photo.jpg"), "JPEG");
        assert_eq!(format_label("JPEG", "photo"), "JPEG");
        assert_eq!(format_label("JPEG", "misnamed.png"), "JPEG (PNG)");
    }

    #[test]
    #[ignore]
    fn probe() {
        let p = std::env::var("PROBE").expect("PROBE env");
        let (src, _) = crate::source::Source::open(p.as_ref()).unwrap();
        let mut r = crate::source::Reader::new(&src);
        let t0 = Instant::now();
        for (i, e) in src.entries.iter().enumerate() {
            let t = Instant::now();
            let fit = std::env::var("PROBE_FIT").ok().and_then(|v| {
                let (w, h) = v.split_once('x')?;
                Some((w.parse().ok()?, h.parse().ok()?))
            });
            let res = r.read_sized(i).map_err(|e| e.to_string()).and_then(|(d, size)| {
                let mut img = match fit {
                    Some(v) => crate::decode::decode_fit(d, &e.name, || Some(v)),
                    None => crate::decode::decode(d, &e.name),
                }?;
                img.bytes = size;
                Ok(img)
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
