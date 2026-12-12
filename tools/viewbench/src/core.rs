#![cfg_attr(not(windows), allow(dead_code))]

use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Expected warmup window placement and size.
pub const TARGET_WIN_X: i32 = 100;
pub const TARGET_WIN_Y: i32 = 100;
pub const TARGET_WIN_W: i32 = 1280;
pub const TARGET_WIN_H: i32 = 900;
pub const WIN_SIZE_TOLERANCE_PX: i32 = 16;

/// Pixel patch side length for verifying actual client-area changes.
pub const PATCH_SIDE: i32 = 160;
/// Minimum RGB channel range to treat a frame as real image content (not solid loading bg).
pub const CONTENT_RANGE_THRESHOLD: u8 = 40;
/// Mean per-channel absolute difference to treat a client-area patch as visually changed.
pub const PIXEL_DIFF_THRESHOLD: f64 = 2.0;

pub const FIRST_QUIET_MS: u64 = 1000;
pub const PAGE_TIMEOUT_MS: u64 = 3000;
pub const PAGE_SETTLE_QUIET_MS: u64 = 150;
pub const PAGE_MAX_CONSECUTIVE_FAILS: usize = 3;

pub const CSV_HEADER: &str = "viewer,target,run,first_ms,page_median_ms,page_max_ms,page_fail,ws_mb,peak_mb,private_mb,first_change_ms,last_change_ms,change_times_ms,page_settle_median_ms,page_settle_max_ms,first_ws_mb,first_peak_mb,first_private_mb,win_rect,win_size_warn";

// ───────────────────────── CLI Args ─────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Args {
    pub viewer: PathBuf,
    pub data: PathBuf,
    pub runs: usize,
    pub pages: usize,
    pub only: Vec<String>,
    pub csv: PathBuf,
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseOutcome {
    Args(Args),
    Help,
}

pub const USAGE: &str = "\
Usage: viewbench.exe --viewer <exe> [options]

Options:
  --viewer <path>      Path to image viewer executable (required)
  --data <dir>         Benchmark data directory (default: <exe_dir>\\out)
  --runs <n>           Number of measured runs per target, excluding run 0 warmup (default: 5)
  --pages <n>          Default page turns for multi-page targets (default: 30)
  --only <a,b,...>     Comma-separated subset of targets to run (repeatable)
  --csv <path>         Output CSV path, appended (default: <exe_dir>\\result.csv)
  --timeout-ms <ms>    Timeout waiting for first display (default: 30000)
  -h, --help           Show this help";

pub fn parse_args<I, S>(iter: I, exe_dir: &Path) -> Result<ParseOutcome, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut viewer: Option<PathBuf> = None;
    let mut data: Option<PathBuf> = None;
    let mut runs: usize = 5;
    let mut pages: usize = 30;
    let mut only: Vec<String> = Vec::new();
    let mut csv: Option<PathBuf> = None;
    let mut timeout_ms: u64 = 30_000;

    let mut it = iter.into_iter().map(|s| s.as_ref().to_string());
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(ParseOutcome::Help),
            "--viewer" => {
                let v = it.next().ok_or("--viewer requires a path")?;
                viewer = Some(PathBuf::from(v));
            }
            "--data" => {
                let v = it.next().ok_or("--data requires a directory path")?;
                data = Some(PathBuf::from(v));
            }
            "--runs" => {
                let v = it.next().ok_or("--runs requires a number")?;
                runs = v.parse::<usize>().map_err(|_| format!("invalid --runs: {v}"))?;
                if runs == 0 {
                    return Err("--runs must be >= 1".to_string());
                }
            }
            "--pages" => {
                let v = it.next().ok_or("--pages requires a number")?;
                pages = v.parse::<usize>().map_err(|_| format!("invalid --pages: {v}"))?;
            }
            "--only" => {
                let v = it.next().ok_or("--only requires a comma-separated list")?;
                for part in v.split(',') {
                    let trimmed = part.trim();
                    if !trimmed.is_empty() {
                        only.push(trimmed.to_string());
                    }
                }
            }
            "--csv" => {
                let v = it.next().ok_or("--csv requires a file path")?;
                csv = Some(PathBuf::from(v));
            }
            "--timeout-ms" => {
                let v = it.next().ok_or("--timeout-ms requires milliseconds")?;
                timeout_ms = v.parse::<u64>().map_err(|_| format!("invalid --timeout-ms: {v}"))?;
                if timeout_ms < 1000 {
                    return Err("--timeout-ms must be >= 1000".to_string());
                }
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    let viewer = viewer.ok_or("missing required --viewer <exe>")?;
    let data = data.unwrap_or_else(|| exe_dir.join("out"));
    let csv = csv.unwrap_or_else(|| exe_dir.join("result.csv"));

    Ok(ParseOutcome::Args(Args {
        viewer,
        data,
        runs,
        pages,
        only,
        csv,
        timeout_ms,
    }))
}

// ───────────────────────── Targets ─────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetSpec {
    /// Target identifier in Windows-style relative path (matches bench.ps1 / result.csv).
    pub name: &'static str,
    pub pages: usize,
}

pub fn default_targets(pages: usize) -> Vec<TargetSpec> {
    vec![
        TargetSpec { name: r"photos\001.jpg", pages },
        TargetSpec { name: r"manga\001.jpg", pages },
        TargetSpec { name: r"manga_png\001.png", pages },
        TargetSpec { name: r"avif\000.avif", pages: 10 },
        TargetSpec { name: r"jxl\000.jxl", pages: 10 },
        TargetSpec { name: r"heic\01_iphone.heic", pages: 9 },
        TargetSpec { name: r"heic48\heic_48mp.heic", pages: 0 },
        TargetSpec { name: r"huge\huge_12000x9000.jpg", pages: 0 },
        TargetSpec { name: "manga.cbz", pages },
        TargetSpec { name: "manga.cb7", pages },
        TargetSpec { name: "manga.cbt", pages },
        TargetSpec { name: "manga_png.cbz", pages },
        TargetSpec { name: "photos.zip", pages },
    ]
}

fn normalize_target_key(s: &str) -> String {
    s.replace('/', "\\").to_ascii_lowercase()
}

pub fn filter_targets(all: Vec<TargetSpec>, only: &[String]) -> Vec<TargetSpec> {
    if only.is_empty() {
        return all;
    }
    let want: Vec<String> = only.iter().map(|s| normalize_target_key(s)).collect();
    all.into_iter()
        .filter(|t| {
            let key = normalize_target_key(t.name);
            want.iter().any(|w| w == &key)
        })
        .collect()
}

pub fn resolve_target_path(data_dir: &Path, target_name: &str) -> PathBuf {
    let mut p = data_dir.to_path_buf();
    for seg in target_name.split(['\\', '/']) {
        if !seg.is_empty() {
            p.push(seg);
        }
    }
    p
}

// ───────────────────────── Time Conversion ─────────────────────────

/// Paired (QPC, FILETIME) anchor used to convert GetProcessTimes (100ns FILETIME)
/// onto the QueryPerformanceCounter timeline shared with DXGI LastPresentTime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockAnchor {
    pub qpc: i64,
    pub qpc_freq: i64,
    pub filetime_100ns: u64,
}

impl ClockAnchor {
    /// Convert a FILETIME (100ns ticks since 1601-01-01 UTC) into QPC ticks.
    pub fn filetime_to_qpc(&self, ft_100ns: u64) -> i64 {
        let delta_100ns = ft_100ns as i128 - self.filetime_100ns as i128;
        let delta_qpc = (delta_100ns * self.qpc_freq as i128) / 10_000_000;
        (self.qpc as i128 + delta_qpc).clamp(i64::MIN as i128, i64::MAX as i128) as i64
    }

    /// Resolve t0 on the QPC axis from process creation FILETIME, guarding against
    /// system clock step jumps (>1s away from qpc_before_create).
    pub fn resolve_t0_qpc(&self, creation_ft_100ns: Option<u64>, qpc_before_create: i64) -> i64 {
        let Some(ft) = creation_ft_100ns else {
            return qpc_before_create;
        };
        let converted = self.filetime_to_qpc(ft);
        let max_drift = self.qpc_freq; // 1 second
        if (converted as i128 - qpc_before_create as i128).abs() > max_drift as i128 {
            return qpc_before_create;
        }
        converted
    }
}

pub fn qpc_delta_ms(start_qpc: i64, end_qpc: i64, qpc_freq: i64) -> f64 {
    if qpc_freq <= 0 {
        return 0.0;
    }
    ((end_qpc as i128 - start_qpc as i128) as f64) * 1000.0 / (qpc_freq as f64)
}

pub fn ms_to_qpc_ticks(ms: u64, qpc_freq: i64) -> i64 {
    ((ms as i128 * qpc_freq as i128) / 1000).clamp(0, i64::MAX as i128) as i64
}

pub fn filetime_parts_to_u64(low: u32, high: u32) -> u64 {
    ((high as u64) << 32) | (low as u64)
}

// ───────────────────────── Rect Geometry ─────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self { left, top, right, bottom }
    }

    pub const fn width(&self) -> i32 {
        self.right.saturating_sub(self.left)
    }

    pub const fn height(&self) -> i32 {
        self.bottom.saturating_sub(self.top)
    }

    pub const fn is_empty(&self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }

    pub const fn intersects(&self, other: &Rect) -> bool {
        !self.is_empty()
            && !other.is_empty()
            && self.left < other.right
            && self.right > other.left
            && self.top < other.bottom
            && self.bottom > other.top
    }

    pub fn intersection(&self, other: &Rect) -> Option<Rect> {
        let r = Rect {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        };
        if r.is_empty() { None } else { Some(r) }
    }

    pub const fn translate(&self, dx: i32, dy: i32) -> Rect {
        Rect {
            left: self.left.saturating_add(dx),
            top: self.top.saturating_add(dy),
            right: self.right.saturating_add(dx),
            bottom: self.bottom.saturating_add(dy),
        }
    }

    pub const fn center(&self) -> (i32, i32) {
        (self.left + self.width() / 2, self.top + self.height() / 2)
    }

    pub const fn contains_point(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    pub fn format_compact(&self) -> String {
        format!("{}x{}@({};{})", self.width(), self.height(), self.left, self.top)
    }
}

pub fn overlaps_any(target: Rect, dirty: &[Rect], move_dst: &[Rect]) -> bool {
    dirty.iter().any(|r| target.intersects(r)) || move_dst.iter().any(|r| target.intersects(r))
}

/// Centered patch of at most `max_side x max_side` inside `client`, clipped to `bounds`.
pub fn center_patch(client: Rect, max_side: i32, bounds: Rect) -> Option<Rect> {
    if max_side <= 0 {
        return None;
    }
    let clipped = client.intersection(&bounds)?;
    let w = clipped.width().min(max_side);
    let h = clipped.height().min(max_side);
    if w <= 0 || h <= 0 {
        return None;
    }
    let left = clipped.left + (clipped.width() - w) / 2;
    let top = clipped.top + (clipped.height() - h) / 2;
    Some(Rect::new(left, top, left + w, top + h))
}

pub fn size_warning(actual: Rect, expected_w: i32, expected_h: i32, tolerance: i32) -> Option<String> {
    let dw = (actual.width() - expected_w).abs();
    let dh = (actual.height() - expected_h).abs();
    if dw > tolerance || dh > tolerance {
        Some(format!("got_{}x{}_exp_{}x{}", actual.width(), actual.height(), expected_w, expected_h))
    } else {
        None
    }
}

// ───────────────────────── Pixel Metrics ─────────────────────────

/// Max minus min across B, G, R bytes of a BGRA8 buffer (alpha ignored).
pub fn bgra_rgb_range(bgra: &[u8]) -> u8 {
    let mut lo = 255u8;
    let mut hi = 0u8;
    for px in bgra.as_chunks::<4>().0 {
        for &c in &px[..3] {
            if c < lo {
                lo = c;
            }
            if c > hi {
                hi = c;
            }
        }
    }
    hi.saturating_sub(lo)
}

/// Mean absolute difference across B, G, R channels between two BGRA8 buffers.
/// Returns 255.0 if buffer lengths differ (e.g. patch resized).
pub fn bgra_mean_abs_diff(a: &[u8], b: &[u8]) -> f64 {
    if a.len() != b.len() {
        return 255.0;
    }
    let n_pixels = a.len() / 4;
    if n_pixels == 0 {
        return 0.0;
    }
    let mut sum: u64 = 0;
    for (pa, pb) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0) {
        sum += pa[0].abs_diff(pb[0]) as u64;
        sum += pa[1].abs_diff(pb[1]) as u64;
        sum += pa[2].abs_diff(pb[2]) as u64;
    }
    sum as f64 / (n_pixels as f64 * 3.0)
}

// ───────────────────────── Stability Trackers ─────────────────────────

const MAX_RECORDED_CHANGES: usize = 64;

#[derive(Debug, Clone, PartialEq)]
pub struct FirstDisplayResult {
    /// Final stable display time from t0 (None if timed out before content appeared).
    pub first_ms: Option<f64>,
    /// Earliest client-area change from t0 (may be initial blank/loading frame).
    pub first_change_ms: Option<f64>,
    /// Most recent client-area change from t0.
    pub last_change_ms: Option<f64>,
    /// All intermediate change timestamps (ms from t0).
    pub change_times_ms: Vec<f64>,
}

#[derive(Debug, Clone)]
pub struct FirstDisplayTracker {
    t0_qpc: i64,
    qpc_freq: i64,
    quiet_ticks: i64,
    timeout_ticks: i64,
    content_seen: bool,
    first_change_qpc: Option<i64>,
    last_change_qpc: Option<i64>,
    change_times_ms: Vec<f64>,
}

impl FirstDisplayTracker {
    pub fn new(t0_qpc: i64, qpc_freq: i64, quiet_ms: u64, timeout_ms: u64) -> Self {
        Self {
            t0_qpc,
            qpc_freq,
            quiet_ticks: ms_to_qpc_ticks(quiet_ms, qpc_freq),
            timeout_ticks: ms_to_qpc_ticks(timeout_ms, qpc_freq),
            content_seen: false,
            first_change_qpc: None,
            last_change_qpc: None,
            change_times_ms: Vec::new(),
        }
    }

    pub fn on_change(&mut self, event_qpc: i64, has_content: bool) {
        let clamped = event_qpc.max(self.t0_qpc);
        if self.first_change_qpc.is_none() {
            self.first_change_qpc = Some(clamped);
        }
        if has_content {
            self.content_seen = true;
        }
        self.last_change_qpc = Some(clamped);
        if self.change_times_ms.len() < MAX_RECORDED_CHANGES {
            let ms = qpc_delta_ms(self.t0_qpc, clamped, self.qpc_freq).max(0.0);
            self.change_times_ms.push(ms);
        }
    }

    pub fn is_settled(&self, now_qpc: i64) -> bool {
        if !self.content_seen {
            return false;
        }
        match self.last_change_qpc {
            Some(last) => now_qpc.saturating_sub(last) >= self.quiet_ticks,
            None => false,
        }
    }

    pub fn is_timed_out(&self, now_qpc: i64) -> bool {
        now_qpc.saturating_sub(self.t0_qpc) >= self.timeout_ticks
    }

    /// Suggested AcquireNextFrame wait timeout in milliseconds.
    pub fn next_wait_ms(&self, now_qpc: i64) -> u32 {
        let timeout_rem = self
            .t0_qpc
            .saturating_add(self.timeout_ticks)
            .saturating_sub(now_qpc)
            .max(0);
        let mut wait_ticks = timeout_rem;
        if self.content_seen
            && let Some(last) = self.last_change_qpc
        {
            let quiet_rem = last.saturating_add(self.quiet_ticks).saturating_sub(now_qpc).max(0);
            wait_ticks = wait_ticks.min(quiet_rem);
        }
        let ms = qpc_delta_ms(0, wait_ticks, self.qpc_freq).ceil() as i64;
        ms.clamp(1, 50) as u32
    }

    pub fn finish(&self) -> FirstDisplayResult {
        let to_ms = |q: i64| qpc_delta_ms(self.t0_qpc, q, self.qpc_freq).max(0.0);
        FirstDisplayResult {
            first_ms: if self.content_seen { self.last_change_qpc.map(to_ms) } else { None },
            first_change_ms: self.first_change_qpc.map(to_ms),
            last_change_ms: self.last_change_qpc.map(to_ms),
            change_times_ms: self.change_times_ms.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageTurnOutcome {
    pub first_ms: f64,
    pub settle_ms: f64,
}

#[derive(Debug, Clone)]
pub struct PageTurnTracker {
    send_qpc: i64,
    qpc_freq: i64,
    timeout_ticks: i64,
    settle_quiet_ticks: i64,
    first_change_qpc: Option<i64>,
    last_change_qpc: Option<i64>,
}

impl PageTurnTracker {
    pub fn new(send_qpc: i64, qpc_freq: i64, timeout_ms: u64, settle_quiet_ms: u64) -> Self {
        Self {
            send_qpc,
            qpc_freq,
            timeout_ticks: ms_to_qpc_ticks(timeout_ms, qpc_freq),
            settle_quiet_ticks: ms_to_qpc_ticks(settle_quiet_ms, qpc_freq),
            first_change_qpc: None,
            last_change_qpc: None,
        }
    }

    pub fn on_change(&mut self, event_qpc: i64) {
        let clamped = event_qpc.max(self.send_qpc);
        if self.first_change_qpc.is_none() {
            self.first_change_qpc = Some(clamped);
        }
        self.last_change_qpc = Some(clamped);
    }

    pub fn is_settled(&self, now_qpc: i64) -> bool {
        match self.last_change_qpc {
            Some(last) => now_qpc.saturating_sub(last) >= self.settle_quiet_ticks,
            None => false,
        }
    }

    pub fn is_timed_out(&self, now_qpc: i64) -> bool {
        now_qpc.saturating_sub(self.send_qpc) >= self.timeout_ticks
    }

    pub fn next_wait_ms(&self, now_qpc: i64) -> u32 {
        let timeout_rem = self
            .send_qpc
            .saturating_add(self.timeout_ticks)
            .saturating_sub(now_qpc)
            .max(0);
        let mut wait_ticks = timeout_rem;
        if let Some(last) = self.last_change_qpc {
            let quiet_rem = last.saturating_add(self.settle_quiet_ticks).saturating_sub(now_qpc).max(0);
            wait_ticks = wait_ticks.min(quiet_rem);
        }
        let ms = qpc_delta_ms(0, wait_ticks, self.qpc_freq).ceil() as i64;
        ms.clamp(1, 50) as u32
    }

    pub fn finish(&self) -> Option<PageTurnOutcome> {
        let first = self.first_change_qpc?;
        let last = self.last_change_qpc.unwrap_or(first);
        Some(PageTurnOutcome {
            first_ms: qpc_delta_ms(self.send_qpc, first, self.qpc_freq).max(0.0),
            settle_ms: qpc_delta_ms(self.send_qpc, last, self.qpc_freq).max(0.0),
        })
    }
}

// ───────────────────────── Memory & Results / CSV ─────────────────────────

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MemSample {
    pub ws_mb: f64,
    pub peak_mb: f64,
    pub private_mb: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BenchRow {
    pub viewer: String,
    pub target: String,
    pub run: usize,
    pub first_ms: Option<f64>,
    pub page_median_ms: Option<f64>,
    pub page_max_ms: Option<f64>,
    pub page_fail: usize,
    pub after_mem: MemSample,
    pub first_change_ms: Option<f64>,
    pub last_change_ms: Option<f64>,
    pub change_times_ms: Vec<f64>,
    pub page_settle_median_ms: Option<f64>,
    pub page_settle_max_ms: Option<f64>,
    pub first_mem: MemSample,
    pub win_rect: Option<Rect>,
    pub win_size_warn: Option<String>,
}

pub fn median(vals: &[f64]) -> Option<f64> {
    if vals.is_empty() {
        return None;
    }
    let mut s = vals.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    let n = s.len();
    if n % 2 == 1 {
        Some(s[n / 2])
    } else {
        Some((s[n / 2 - 1] + s[n / 2]) * 0.5)
    }
}

pub fn max_f64(vals: &[f64]) -> Option<f64> {
    vals.iter().copied().reduce(f64::max)
}

fn fmt_opt_f64(v: Option<f64>) -> String {
    match v {
        Some(x) => format!("{x:.1}"),
        None => String::new(),
    }
}

fn fmt_change_times(times: &[f64]) -> String {
    let mut out = String::new();
    for (i, t) in times.iter().enumerate() {
        if i > 0 {
            out.push(';');
        }
        let _ = write!(out, "{t:.1}");
    }
    out
}

pub fn csv_escape(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) {
        let mut s = String::with_capacity(field.len() + 2);
        s.push('"');
        for ch in field.chars() {
            if ch == '"' {
                s.push('"');
            }
            s.push(ch);
        }
        s.push('"');
        s
    } else {
        field.to_string()
    }
}

pub fn format_csv_row(row: &BenchRow) -> String {
    let fields = [
        row.viewer.clone(),
        row.target.clone(),
        row.run.to_string(),
        fmt_opt_f64(row.first_ms),
        fmt_opt_f64(row.page_median_ms),
        fmt_opt_f64(row.page_max_ms),
        row.page_fail.to_string(),
        format!("{:.1}", row.after_mem.ws_mb),
        format!("{:.1}", row.after_mem.peak_mb),
        format!("{:.1}", row.after_mem.private_mb),
        fmt_opt_f64(row.first_change_ms),
        fmt_opt_f64(row.last_change_ms),
        fmt_change_times(&row.change_times_ms),
        fmt_opt_f64(row.page_settle_median_ms),
        fmt_opt_f64(row.page_settle_max_ms),
        format!("{:.1}", row.first_mem.ws_mb),
        format!("{:.1}", row.first_mem.peak_mb),
        format!("{:.1}", row.first_mem.private_mb),
        row.win_rect.map(|r| r.format_compact()).unwrap_or_default(),
        row.win_size_warn.clone().unwrap_or_default(),
    ];
    fields.iter().map(|f| csv_escape(f)).collect::<Vec<_>>().join(",")
}

pub fn append_csv(path: &Path, rows: &[BenchRow]) -> io::Result<()> {
    let need_header = match File::open(path) {
        Ok(f) => f.metadata()?.len() == 0,
        Err(e) if e.kind() == io::ErrorKind::NotFound => true,
        Err(e) => return Err(e),
    };
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    if need_header {
        writeln!(f, "{CSV_HEADER}")?;
    }
    for row in rows {
        writeln!(f, "{}", format_csv_row(row))?;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
pub struct SummaryRow {
    pub target: String,
    pub first_ms: Option<f64>,
    pub page_median_ms: Option<f64>,
    pub page_max_ms: Option<f64>,
    pub page_settle_median_ms: Option<f64>,
    pub page_fail_sum: usize,
    pub first_peak_mb: Option<f64>,
    pub peak_mb: Option<f64>,
    pub private_mb: Option<f64>,
}

pub fn summarize_rows(rows: &[BenchRow]) -> Vec<SummaryRow> {
    let mut order: Vec<String> = Vec::new();
    for r in rows {
        if !order.iter().any(|t| t == &r.target) {
            order.push(r.target.clone());
        }
    }
    order
        .into_iter()
        .map(|target| {
            let group: Vec<&BenchRow> = rows.iter().filter(|r| r.target == target).collect();
            let firsts: Vec<f64> = group.iter().filter_map(|r| r.first_ms).collect();
            let page_meds: Vec<f64> = group.iter().filter_map(|r| r.page_median_ms).collect();
            let page_maxs: Vec<f64> = group.iter().filter_map(|r| r.page_max_ms).collect();
            let settle_meds: Vec<f64> = group.iter().filter_map(|r| r.page_settle_median_ms).collect();
            let first_peaks: Vec<f64> = group.iter().map(|r| r.first_mem.peak_mb).collect();
            let peaks: Vec<f64> = group.iter().map(|r| r.after_mem.peak_mb).collect();
            let privs: Vec<f64> = group.iter().map(|r| r.after_mem.private_mb).collect();
            SummaryRow {
                target,
                first_ms: median(&firsts),
                page_median_ms: median(&page_meds),
                page_max_ms: max_f64(&page_maxs),
                page_settle_median_ms: median(&settle_meds),
                page_fail_sum: group.iter().map(|r| r.page_fail).sum(),
                first_peak_mb: median(&first_peaks),
                peak_mb: median(&peaks),
                private_mb: median(&privs),
            }
        })
        .collect()
}

pub fn format_summary_table(rows: &[SummaryRow]) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<26} {:>9} {:>9} {:>9} {:>9} {:>5} {:>9} {:>9} {:>9}",
        "target", "first_ms", "page_med", "page_max", "settle", "fail", "1st_peak", "peak_mb", "priv_mb"
    );
    let _ = writeln!(out, "{}", "-".repeat(103));
    for s in rows {
        let _ = writeln!(
            out,
            "{:<26} {:>9} {:>9} {:>9} {:>9} {:>5} {:>9} {:>9} {:>9}",
            s.target,
            fmt_opt_f64(s.first_ms),
            fmt_opt_f64(s.page_median_ms),
            fmt_opt_f64(s.page_max_ms),
            fmt_opt_f64(s.page_settle_median_ms),
            s.page_fail_sum,
            fmt_opt_f64(s.first_peak_mb),
            fmt_opt_f64(s.peak_mb),
            fmt_opt_f64(s.private_mb),
        );
    }
    out
}

// ───────────────────────── Unit Tests ─────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_defaults_and_overrides() {
        let exe_dir = Path::new("/bench");
        let parsed = parse_args(["--viewer", "rustimgview.exe"], exe_dir).unwrap();
        let ParseOutcome::Args(a) = parsed else { panic!("expected args") };
        assert_eq!(a.viewer, PathBuf::from("rustimgview.exe"));
        assert_eq!(a.data, PathBuf::from("/bench/out"));
        assert_eq!(a.csv, PathBuf::from("/bench/result.csv"));
        assert_eq!(a.runs, 5);
        assert_eq!(a.pages, 30);
        assert!(a.only.is_empty());

        let parsed = parse_args(
            [
                "--viewer",
                "v.exe",
                "--data",
                "D:\\data",
                "--runs",
                "3",
                "--pages",
                "12",
                "--only",
                "manga.cbz,heic\\01_iphone.heic",
                "--only",
                "huge/huge_12000x9000.jpg",
                "--csv",
                "custom.csv",
            ],
            exe_dir,
        )
        .unwrap();
        let ParseOutcome::Args(a) = parsed else { panic!("expected args") };
        assert_eq!(a.runs, 3);
        assert_eq!(a.pages, 12);
        assert_eq!(a.only, vec!["manga.cbz", r"heic\01_iphone.heic", "huge/huge_12000x9000.jpg"]);
        assert_eq!(a.csv, PathBuf::from("custom.csv"));
    }

    #[test]
    fn target_filtering_normalizes_separators_and_case() {
        let all = default_targets(30);
        let filtered = filter_targets(
            all,
            &[
                "MANGA.CBZ".to_string(),
                "huge/huge_12000x9000.jpg".to_string(),
                r"heic48\heic_48mp.heic".to_string(),
            ],
        );
        let names: Vec<&str> = filtered.iter().map(|t| t.name).collect();
        assert_eq!(names, vec![r"heic48\heic_48mp.heic", r"huge\huge_12000x9000.jpg", "manga.cbz"]);
    }

    #[test]
    fn clock_anchor_filetime_to_qpc_conversion() {
        // 10 MHz QPC frequency (exact 1:1 with 100ns FILETIME ticks)
        let anchor = ClockAnchor {
            qpc: 1_000_000_000,
            qpc_freq: 10_000_000,
            filetime_100ns: 133_500_000_000_000_000,
        };
        // +25.5 ms = +255_000 ticks (100ns)
        let creation_ft = anchor.filetime_100ns + 255_000;
        let t0 = anchor.filetime_to_qpc(creation_ft);
        assert_eq!(t0, anchor.qpc + 255_000);
        assert!((qpc_delta_ms(anchor.qpc, t0, anchor.qpc_freq) - 25.5).abs() < 1e-6);

        // Negative offset (-12.5 ms)
        let earlier = anchor.filetime_to_qpc(anchor.filetime_100ns - 125_000);
        assert!((qpc_delta_ms(earlier, anchor.qpc, anchor.qpc_freq) - 12.5).abs() < 1e-6);

        // Guard against clock jump (>1s drift falls back to qpc_before_create)
        let jumped_ft = anchor.filetime_100ns + 50_000_000; // +5s
        let resolved = anchor.resolve_t0_qpc(Some(jumped_ft), anchor.qpc);
        assert_eq!(resolved, anchor.qpc);

        // Normal small delta within 1s uses converted GetProcessTimes
        let normal_ft = anchor.filetime_100ns + 30_000; // +3ms
        let resolved_ok = anchor.resolve_t0_qpc(Some(normal_ft), anchor.qpc);
        assert_eq!(resolved_ok, anchor.qpc + 30_000);
    }

    #[test]
    fn rect_intersection_and_center_patch() {
        let client = Rect::new(108, 131, 1372, 992);
        let titlebar = Rect::new(100, 100, 1380, 131);
        let right_edge = Rect::new(1372, 100, 1380, 1000);
        let inner_dirty = Rect::new(200, 200, 220, 220);

        // Non-client titlebar and edge touching boundary must NOT intersect client area
        assert!(!client.intersects(&titlebar));
        assert!(!client.intersects(&right_edge));
        assert!(client.intersects(&inner_dirty));
        assert!(!overlaps_any(client, &[titlebar, right_edge], &[]));
        assert!(overlaps_any(client, &[titlebar], &[inner_dirty]));

        let bounds = Rect::new(0, 0, 1920, 1080);
        let patch = center_patch(client, 160, bounds).unwrap();
        assert_eq!(patch.width(), 160);
        assert_eq!(patch.height(), 160);
        assert!(client.intersects(&patch));

        // Clipped near monitor edge
        let partial = Rect::new(1850, 100, 2100, 300);
        let patch2 = center_patch(partial, 160, bounds).unwrap();
        assert_eq!(patch2.width(), 70);
        assert_eq!(patch2.height(), 160);
        assert_eq!(patch2.left, 1850);
        assert_eq!(patch2.right, 1920);
    }

    #[test]
    fn pixel_range_and_diff_ignore_alpha() {
        let solid_a = [30, 30, 30, 255, 30, 30, 30, 0];
        let solid_b = [30, 30, 30, 0, 30, 30, 30, 255];
        assert_eq!(bgra_rgb_range(&solid_a), 0);
        assert_eq!(bgra_mean_abs_diff(&solid_a, &solid_b), 0.0);

        let varied = [10, 20, 30, 255, 100, 120, 150, 255];
        assert_eq!(bgra_rgb_range(&varied), 140);
        assert!(bgra_mean_abs_diff(&solid_a, &varied) > 40.0);
    }

    #[test]
    fn first_display_tracker_ignores_solid_loading_screen_and_tracks_last_change() {
        let freq = 10_000_000i64; // 10 MHz -> 10_000 ticks/ms
        let t0 = 100_000i64;
        let mut tr = FirstDisplayTracker::new(t0, freq, 1000, 30_000);

        // Blank dark loading window at 40ms -> recorded as first_change, NOT content
        tr.on_change(t0 + 40 * 10_000, false);
        // Even 2 seconds later, must NOT settle because no real content appeared yet!
        assert!(!tr.is_settled(t0 + 2040 * 10_000));

        // Blurry preview at 2200ms
        tr.on_change(t0 + 2200 * 10_000, true);
        assert!(!tr.is_settled(t0 + 2800 * 10_000));

        // Final crisp image at 2600ms
        tr.on_change(t0 + 2600 * 10_000, true);
        assert!(!tr.is_settled(t0 + 3599 * 10_000));
        assert!(tr.is_settled(t0 + 3600 * 10_000));

        let res = tr.finish();
        assert!((res.first_ms.unwrap() - 2600.0).abs() < 1e-6);
        assert!((res.first_change_ms.unwrap() - 40.0).abs() < 1e-6);
        assert!((res.last_change_ms.unwrap() - 2600.0).abs() < 1e-6);
        assert_eq!(res.change_times_ms.len(), 3);
    }

    #[test]
    fn page_turn_tracker_records_first_and_settle() {
        let freq = 10_000_000i64;
        let send = 500_000i64;
        let mut tr = PageTurnTracker::new(send, freq, 3000, 150);

        // First frame (nearest preview) at 16ms
        tr.on_change(send + 16 * 10_000);
        assert!(tr.finish().is_some());
        assert!(!tr.is_settled(send + 100 * 10_000));

        // Crisp resized frame at 64ms
        tr.on_change(send + 64 * 10_000);
        assert!(!tr.is_settled(send + 200 * 10_000));
        assert!(tr.is_settled(send + 214 * 10_000));

        let out = tr.finish().unwrap();
        assert!((out.first_ms - 16.0).abs() < 1e-6);
        assert!((out.settle_ms - 64.0).abs() < 1e-6);
    }

    #[test]
    fn csv_header_columns_and_summary() {
        let cols: Vec<&str> = CSV_HEADER.split(',').collect();
        // First 10 columns match legacy bench.ps1 result.csv
        assert_eq!(
            &cols[..10],
            &[
                "viewer",
                "target",
                "run",
                "first_ms",
                "page_median_ms",
                "page_max_ms",
                "page_fail",
                "ws_mb",
                "peak_mb",
                "private_mb",
            ]
        );

        let r1 = BenchRow {
            viewer: "rustimgview".into(),
            target: r"photos\001.jpg".into(),
            run: 1,
            first_ms: Some(120.4),
            page_median_ms: Some(16.7),
            page_max_ms: Some(33.3),
            page_fail: 0,
            after_mem: MemSample { ws_mb: 80.1, peak_mb: 95.2, private_mb: 65.0 },
            first_change_ms: Some(45.2),
            last_change_ms: Some(120.4),
            change_times_ms: vec![45.2, 120.4],
            page_settle_median_ms: Some(24.0),
            page_settle_max_ms: Some(48.0),
            first_mem: MemSample { ws_mb: 70.0, peak_mb: 75.0, private_mb: 55.0 },
            win_rect: Some(Rect::new(100, 100, 1380, 1000)),
            win_size_warn: None,
        };
        let mut r2 = r1.clone();
        r2.run = 2;
        r2.first_ms = Some(100.0);
        r2.after_mem.peak_mb = 99.0;

        let line = format_csv_row(&r1);
        assert_eq!(line.split(',').count(), cols.len());
        assert!(line.contains("45.2;120.4"));
        assert!(line.contains("1280x900@(100;100)"));

        let summary = summarize_rows(&[r1, r2]);
        assert_eq!(summary.len(), 1);
        assert!((summary[0].first_ms.unwrap() - 110.2).abs() < 1e-6);
        assert!((summary[0].peak_mb.unwrap() - 97.1).abs() < 1e-6);

        let table = format_summary_table(&summary);
        assert!(table.contains(r"photos\001.jpg"));
    }

    #[test]
    fn size_warning_detects_mismatch() {
        assert_eq!(size_warning(Rect::new(100, 100, 1380, 1000), 1280, 900, 16), None);
        assert_eq!(size_warning(Rect::new(100, 100, 1384, 1002), 1280, 900, 16), None);
        let warn = size_warning(Rect::new(0, 0, 1024, 768), 1280, 900, 16);
        assert_eq!(warn.as_deref(), Some("got_1024x768_exp_1280x900"));
    }

    #[test]
    fn append_csv_writes_header_once() {
        let dir = std::env::temp_dir().join(format!("viewbench_test_{}", std::process::id()));
        let path = dir.join("result.csv");
        let _ = std::fs::remove_dir_all(&dir);

        let row = BenchRow {
            viewer: "v".into(),
            target: "manga.cbz".into(),
            run: 1,
            first_ms: Some(50.0),
            page_median_ms: None,
            page_max_ms: None,
            page_fail: 0,
            after_mem: MemSample::default(),
            first_change_ms: Some(50.0),
            last_change_ms: Some(50.0),
            change_times_ms: vec![50.0],
            page_settle_median_ms: None,
            page_settle_max_ms: None,
            first_mem: MemSample::default(),
            win_rect: None,
            win_size_warn: None,
        };
        append_csv(&path, std::slice::from_ref(&row)).unwrap();
        append_csv(&path, std::slice::from_ref(&row)).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], CSV_HEADER);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
