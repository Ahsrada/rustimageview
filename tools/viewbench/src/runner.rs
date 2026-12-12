use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;

use crate::core::{
    Args, BenchRow, CONTENT_RANGE_THRESHOLD, ClockAnchor, FIRST_QUIET_MS, FirstDisplayResult,
    FirstDisplayTracker, MemSample, PAGE_MAX_CONSECUTIVE_FAILS, PAGE_SETTLE_QUIET_MS,
    PAGE_TIMEOUT_MS, PATCH_SIDE, PIXEL_DIFF_THRESHOLD, PageTurnTracker, Rect, TARGET_WIN_H,
    TARGET_WIN_W, TARGET_WIN_X, TARGET_WIN_Y, TargetSpec, WIN_SIZE_TOLERANCE_PX, append_csv,
    bgra_mean_abs_diff, bgra_rgb_range, center_patch, default_targets, filter_targets,
    format_summary_table, max_f64, median, resolve_target_path, size_warning, summarize_rows,
};
use crate::win_anim::{AnimGuard, is_cancelled};
use crate::win_dxgi::DesktopDuplicator;
use crate::win_proc::{
    calibrate_clock_anchor, close_viewer_gracefully, enable_dpi_awareness, list_pids_by_exe_name,
    query_qpc, sample_memory_by_exe_name, spawn_viewer,
};
use crate::win_wnd::{
    find_main_window, focus_window, get_client_rect_screen, get_window_rect, is_window_valid,
    place_window, send_right_arrow,
};

const CLOSE_GRACE_MS: u64 = 3000;

struct FirstDisplayCapture {
    result: FirstDisplayResult,
    hwnd: Option<HWND>,
    last_patch: Option<Vec<u8>>,
}

/// Wait for the viewer's client area to render real content and remain stable for 1000ms.
fn wait_first_display(
    dupl: &mut DesktopDuplicator,
    exe_name: &str,
    spawned_pid: u32,
    t0_qpc: i64,
    anchor: &ClockAnchor,
    timeout_ms: u64,
) -> Result<FirstDisplayCapture, String> {
    let mut tracker = FirstDisplayTracker::new(t0_qpc, anchor.qpc_freq, FIRST_QUIET_MS, timeout_ms);
    let mut hwnd: Option<HWND> = None;
    let mut prev_patch: Option<Vec<u8>> = None;
    let mut monitor_checked = false;

    loop {
        if is_cancelled() {
            return Err("cancelled by user".into());
        }
        let now = query_qpc();
        if tracker.is_settled(now) || tracker.is_timed_out(now) {
            break;
        }

        let wait_ms = tracker.next_wait_ms(now);
        let current_output_rect = dupl.output_rect();
        let maybe_frame = dupl.acquire_next(wait_ms)?;

        // Always try to discover the main window if we don't have it yet (or it was recreated).
        if hwnd.is_none_or(|h| !is_window_valid(h)) {
            let mut pids = list_pids_by_exe_name(exe_name);
            if !pids.contains(&spawned_pid) {
                pids.push(spawned_pid);
            }
            hwnd = find_main_window(&pids);
        }

        // If the window opened on a different monitor, switch DXGI duplicator to that monitor.
        if !monitor_checked
            && let Some(h) = hwnd
            && let Some(client) = get_client_rect_screen(h)
        {
            monitor_checked = true;
            let center = client.center();
            if !current_output_rect.contains_point(center.0, center.1) {
                drop(maybe_frame);
                *dupl = DesktopDuplicator::new_for_point(center)?;
                continue;
            }
        }

        if let Some(mut frame) = maybe_frame {
            if !frame.is_desktop_present() {
                continue;
            }
            let present_qpc = frame.last_present_time();
            if present_qpc < t0_qpc {
                continue;
            }
            let Some(h) = hwnd else {
                continue;
            };
            let Some(client) = get_client_rect_screen(h) else {
                continue;
            };
            if !frame.overlaps_screen_rect(client) {
                continue;
            }
            let Some(patch_rect) = center_patch(client, PATCH_SIDE, frame.output_rect()) else {
                continue;
            };
            let Ok(patch) = frame.read_patch_screen_rect(patch_rect) else {
                continue;
            };

            let changed = match &prev_patch {
                None => true,
                Some(prev) => bgra_mean_abs_diff(&patch, prev) > PIXEL_DIFF_THRESHOLD,
            };
            if changed {
                let has_content = bgra_rgb_range(&patch) > CONTENT_RANGE_THRESHOLD;
                tracker.on_change(present_qpc, has_content);
                prev_patch = Some(patch);
            }
        }
    }

    Ok(FirstDisplayCapture {
        result: tracker.finish(),
        hwnd,
        last_patch: prev_patch,
    })
}

/// Drain frames for `duration_ms`, updating `baseline_patch` if the client area changes.
fn settle_and_refresh_patch(
    dupl: &mut DesktopDuplicator,
    hwnd: HWND,
    duration_ms: u64,
    baseline_patch: &mut Option<Vec<u8>>,
) {
    let deadline = Instant::now() + Duration::from_millis(duration_ms);
    loop {
        let now = Instant::now();
        let rem = deadline.saturating_duration_since(now).as_millis() as u32;
        let wait = if duration_ms == 0 { 0 } else { rem.min(25) };
        match dupl.acquire_next(wait) {
            Ok(Some(mut frame)) => {
                if frame.is_desktop_present()
                    && let Some(client) = get_client_rect_screen(hwnd)
                    && frame.overlaps_screen_rect(client)
                    && let Some(pr) = center_patch(client, PATCH_SIDE, frame.output_rect())
                    && let Ok(patch) = frame.read_patch_screen_rect(pr)
                {
                    *baseline_patch = Some(patch);
                }
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    break;
                }
            }
            Err(_) => break,
        }
        if duration_ms == 0 || Instant::now() >= deadline {
            break;
        }
    }
}

struct PageRunStats {
    first_latencies: Vec<f64>,
    settle_latencies: Vec<f64>,
    fail_count: usize,
}

fn run_page_turns(
    dupl: &mut DesktopDuplicator,
    hwnd: HWND,
    pages: usize,
    anchor: &ClockAnchor,
    baseline_patch: &mut Option<Vec<u8>>,
    last_click: &mut Option<Instant>,
    label: &str,
) -> Result<PageRunStats, String> {
    let mut stats = PageRunStats {
        first_latencies: Vec::with_capacity(pages),
        settle_latencies: Vec::with_capacity(pages),
        fail_count: 0,
    };
    if pages == 0 {
        return Ok(stats);
    }

    if !focus_window(hwnd, last_click) {
        eprintln!("warning: {label}: could not focus viewer window before page turns");
    }
    settle_and_refresh_patch(dupl, hwnd, 200, baseline_patch);

    let mut consecutive_fails = 0usize;
    for page_idx in 0..pages {
        if is_cancelled() {
            return Err("cancelled by user".into());
        }
        if !is_window_valid(hwnd) {
            eprintln!("warning: {label} page {page_idx}: viewer window closed unexpectedly");
            stats.fail_count += 1;
            break;
        }
        if !focus_window(hwnd, last_click) {
            eprintln!("warning: {label} page {page_idx}: focus lost before SendInput");
        }
        // Drain any stale frames right before SendInput.
        settle_and_refresh_patch(dupl, hwnd, 0, baseline_patch);

        let send_qpc = send_right_arrow()?;
        let mut tracker = PageTurnTracker::new(
            send_qpc,
            anchor.qpc_freq,
            PAGE_TIMEOUT_MS,
            PAGE_SETTLE_QUIET_MS,
        );
        let mut current_patch = baseline_patch.clone();

        loop {
            if is_cancelled() {
                return Err("cancelled by user".into());
            }
            let now = query_qpc();
            if tracker.is_settled(now) || tracker.is_timed_out(now) {
                break;
            }
            let wait_ms = tracker.next_wait_ms(now);
            let Some(mut frame) = dupl.acquire_next(wait_ms)? else {
                continue;
            };
            if !frame.is_desktop_present() {
                continue;
            }
            let present_qpc = frame.last_present_time();
            if present_qpc < send_qpc {
                continue;
            }
            let Some(client) = get_client_rect_screen(hwnd) else {
                continue;
            };
            if !frame.overlaps_screen_rect(client) {
                continue;
            }
            let Some(pr) = center_patch(client, PATCH_SIDE, frame.output_rect()) else {
                continue;
            };
            let Ok(patch) = frame.read_patch_screen_rect(pr) else {
                continue;
            };

            let changed = match &current_patch {
                None => true,
                Some(prev) => bgra_mean_abs_diff(&patch, prev) > PIXEL_DIFF_THRESHOLD,
            };
            if changed {
                tracker.on_change(present_qpc);
                current_patch = Some(patch);
            }
        }

        if let Some(outcome) = tracker.finish() {
            stats.first_latencies.push(outcome.first_ms);
            stats.settle_latencies.push(outcome.settle_ms);
            consecutive_fails = 0;
            *baseline_patch = current_patch;
        } else {
            stats.fail_count += 1;
            consecutive_fails += 1;
            if consecutive_fails >= PAGE_MAX_CONSECUTIVE_FAILS {
                eprintln!(
                    "warning: {label}: {consecutive_fails} consecutive page-turn timeouts, stopping"
                );
                break;
            }
        }
    }

    Ok(stats)
}

fn validate_targets(data_dir: &Path, targets: &[TargetSpec]) -> Result<(), String> {
    if targets.is_empty() {
        return Err("no targets matched (--only filter yielded 0 targets)".into());
    }
    let mut missing = Vec::new();
    for t in targets {
        let p = resolve_target_path(data_dir, t.name);
        if !p.exists() {
            missing.push(p.display().to_string());
        }
    }
    if !missing.is_empty() {
        return Err(format!(
            "missing benchmark data file(s):\n  {}",
            missing.join("\n  ")
        ));
    }
    Ok(())
}

pub fn run_benchmark(args: &Args) -> Result<(), String> {
    enable_dpi_awareness();

    let viewer_abs = std::path::absolute(&args.viewer)
        .map_err(|e| format!("cannot resolve viewer path {}: {e}", args.viewer.display()))?;
    if !viewer_abs.exists() {
        return Err(format!("viewer executable not found: {}", viewer_abs.display()));
    }
    let data_abs = std::path::absolute(&args.data)
        .map_err(|e| format!("cannot resolve data path {}: {e}", args.data.display()))?;
    let viewer_exe_name = viewer_abs
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("invalid --viewer filename")?
        .to_string();
    let viewer_stem = viewer_abs
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(&viewer_exe_name)
        .to_string();

    let targets = filter_targets(default_targets(args.pages), &args.only);
    validate_targets(&data_abs, &targets)?;

    // Disable Windows window animations for the entire benchmark; restored on Drop/Ctrl+C/panic.
    let _anim_guard = AnimGuard::disable_for_benchmark()?;
    let mut dupl = DesktopDuplicator::new_for_point((TARGET_WIN_X, TARGET_WIN_Y))?;
    let mut last_click: Option<Instant> = None;

    println!(
        "viewbench: viewer={} runs={} pages={} targets={} csv={}",
        viewer_stem,
        args.runs,
        args.pages,
        targets.len(),
        args.csv.display()
    );
    println!("(window animations disabled; do not move mouse or press keys during measurement)");

    let mut all_rows: Vec<BenchRow> = Vec::new();

    for target in &targets {
        let target_path = resolve_target_path(&data_abs, target.name);

        for run in 0..=args.runs {
            if is_cancelled() {
                break;
            }

            close_viewer_gracefully(&viewer_exe_name, CLOSE_GRACE_MS);
            thread::sleep(Duration::from_millis(250));
            dupl.drain();

            // Re-calibrate clock anchor per run to prevent any long-run NTP/QPC drift.
            let anchor = calibrate_clock_anchor();
            let spawned = spawn_viewer(&viewer_abs, &target_path, &anchor)?;
            let mut capture = wait_first_display(
                &mut dupl,
                &viewer_exe_name,
                spawned.pid,
                spawned.t0_qpc,
                &anchor,
                args.timeout_ms,
            )?;

            if run == 0 {
                // Warmup run: place window to (100,100) 1280x900, let viewer absorb resize,
                // warm page cache, then close gracefully with WM_CLOSE so viewer saves size.
                if let Some(h) = capture.hwnd {
                    place_window(h, TARGET_WIN_X, TARGET_WIN_Y, TARGET_WIN_W, TARGET_WIN_H);
                    if !dupl.output_rect().contains_point(TARGET_WIN_X + 100, TARGET_WIN_Y + 100) {
                        dupl = DesktopDuplicator::new_for_point((TARGET_WIN_X, TARGET_WIN_Y))?;
                    }
                    settle_and_refresh_patch(&mut dupl, h, 350, &mut capture.last_patch);
                    if target.pages > 0 && capture.result.first_ms.is_some() {
                        let label = format!("{} run 0 (warmup)", target.name);
                        let _ = run_page_turns(
                            &mut dupl,
                            h,
                            target.pages,
                            &anchor,
                            &mut capture.last_patch,
                            &mut last_click,
                            &label,
                        )?;
                    }
                }
                close_viewer_gracefully(&viewer_exe_name, CLOSE_GRACE_MS);
                continue;
            }

            // Measured run (1..=runs): NEVER force-resize; inspect actual window geometry only.
            let win_rect: Option<Rect> = capture.hwnd.and_then(get_window_rect);
            let win_size_warn = win_rect.and_then(|r| {
                size_warning(r, TARGET_WIN_W, TARGET_WIN_H, WIN_SIZE_TOLERANCE_PX)
            });
            if let Some(w) = &win_size_warn {
                eprintln!(
                    "warning: {} run {}: window size mismatch ({w})",
                    target.name, run
                );
            }

            let first_mem: MemSample = sample_memory_by_exe_name(&viewer_exe_name);

            let page_stats = if let (Some(h), Some(_)) = (capture.hwnd, capture.result.first_ms) {
                let label = format!("{} run {}", target.name, run);
                run_page_turns(
                    &mut dupl,
                    h,
                    target.pages,
                    &anchor,
                    &mut capture.last_patch,
                    &mut last_click,
                    &label,
                )?
            } else {
                PageRunStats {
                    first_latencies: Vec::new(),
                    settle_latencies: Vec::new(),
                    fail_count: 0,
                }
            };

            let after_mem: MemSample = sample_memory_by_exe_name(&viewer_exe_name);
            close_viewer_gracefully(&viewer_exe_name, CLOSE_GRACE_MS);

            let row = BenchRow {
                viewer: viewer_stem.clone(),
                target: target.name.to_string(),
                run,
                first_ms: capture.result.first_ms,
                page_median_ms: median(&page_stats.first_latencies),
                page_max_ms: max_f64(&page_stats.first_latencies),
                page_fail: page_stats.fail_count,
                after_mem,
                first_change_ms: capture.result.first_change_ms,
                last_change_ms: capture.result.last_change_ms,
                change_times_ms: capture.result.change_times_ms,
                page_settle_median_ms: median(&page_stats.settle_latencies),
                page_settle_max_ms: max_f64(&page_stats.settle_latencies),
                first_mem,
                win_rect,
                win_size_warn,
            };

            println!(
                "{:<24} r{}  first={:>7}ms  p_med={:>6}ms  p_settle={:>6}ms  fail={}  1st_peak={:>5.1}MB  peak={:>5.1}MB  priv={:>5.1}MB{}",
                row.target,
                row.run,
                row.first_ms.map(|v| format!("{v:.1}")).unwrap_or_else(|| "-".into()),
                row.page_median_ms.map(|v| format!("{v:.1}")).unwrap_or_else(|| "-".into()),
                row.page_settle_median_ms
                    .map(|v| format!("{v:.1}"))
                    .unwrap_or_else(|| "-".into()),
                row.page_fail,
                row.first_mem.peak_mb,
                row.after_mem.peak_mb,
                row.after_mem.private_mb,
                row.win_size_warn
                    .as_deref()
                    .map(|w| format!("  [WARN: {w}]"))
                    .unwrap_or_default(),
            );

            all_rows.push(row);
        }

        if is_cancelled() {
            break;
        }
    }

    close_viewer_gracefully(&viewer_exe_name, CLOSE_GRACE_MS);

    if !all_rows.is_empty() {
        append_csv(&args.csv, &all_rows)
            .map_err(|e| format!("failed to write {}: {e}", args.csv.display()))?;
        println!();
        let summary = summarize_rows(&all_rows);
        print!("{}", format_summary_table(&summary));
        println!(
            "appended {} row(s) to {} (blank first_ms = failed or timed out)",
            all_rows.len(),
            args.csv.display()
        );
    }

    if is_cancelled() {
        return Err("interrupted by Ctrl+C (partial rows saved if any)".into());
    }
    Ok(())
}
