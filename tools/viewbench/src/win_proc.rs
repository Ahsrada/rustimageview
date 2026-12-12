use std::ffi::OsStr;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE, LPARAM, WPARAM};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
use windows::Win32::System::Threading::{
    CREATE_DEFAULT_ERROR_MODE, CreateProcessW, GetProcessTimes, OpenProcess,
    PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, PROCESS_VM_READ,
    STARTUPINFOW, TerminateProcess,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, SetProcessDPIAware, WM_CLOSE};
use windows::core::{PCWSTR, PWSTR};

use crate::core::{ClockAnchor, MemSample, filetime_parts_to_u64};
use crate::win_wnd;

pub fn enable_dpi_awareness() {
    unsafe {
        if SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).is_err() {
            let _ = SetProcessDPIAware();
        }
    }
}

pub fn query_qpc() -> i64 {
    let mut v = 0i64;
    unsafe {
        let _ = QueryPerformanceCounter(&mut v);
    }
    v
}

pub fn query_qpc_freq() -> i64 {
    let mut f = 1i64;
    unsafe {
        let _ = QueryPerformanceFrequency(&mut f);
    }
    f.max(1)
}

/// Calibrate QPC against GetSystemTimePreciseAsFileTime by bracketing multiple samples
/// and choosing the tightest QPC interval.
pub fn calibrate_clock_anchor() -> ClockAnchor {
    let qpc_freq = query_qpc_freq();
    let mut best_span = i64::MAX;
    let mut best_qpc = 0i64;
    let mut best_ft = 0u64;

    for _ in 0..7 {
        let q0 = query_qpc();
        let ft = unsafe { GetSystemTimePreciseAsFileTime() };
        let q1 = query_qpc();
        let span = q1.saturating_sub(q0);
        if span < best_span {
            best_span = span;
            best_qpc = q0 + span / 2;
            best_ft = filetime_parts_to_u64(ft.dwLowDateTime, ft.dwHighDateTime);
        }
    }

    ClockAnchor {
        qpc: best_qpc,
        qpc_freq,
        filetime_100ns: best_ft,
    }
}

fn to_wide_null(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

fn quote_win_arg(s: &OsStr) -> Vec<u16> {
    let wide: Vec<u16> = s.encode_wide().collect();
    let mut out = Vec::with_capacity(wide.len() + 2);
    out.push(b'"' as u16);
    let mut backslashes = 0usize;
    for &ch in &wide {
        if ch == b'\\' as u16 {
            backslashes += 1;
        } else if ch == b'"' as u16 {
            for _ in 0..(backslashes * 2 + 1) {
                out.push(b'\\' as u16);
            }
            out.push(b'"' as u16);
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push(b'\\' as u16);
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push(b'\\' as u16);
    }
    out.push(b'"' as u16);
    out
}

pub struct SpawnedViewer {
    pub pid: u32,
    pub t0_qpc: i64,
    handle: HANDLE,
}

impl Drop for SpawnedViewer {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.handle);
            }
            self.handle = HANDLE::default();
        }
    }
}

/// Launch viewer via CreateProcessW and compute t0 on the QPC timeline from GetProcessTimes.
pub fn spawn_viewer(
    viewer_exe: &Path,
    target_path: &Path,
    anchor: &ClockAnchor,
) -> Result<SpawnedViewer, String> {
    let app_wide = to_wide_null(viewer_exe.as_os_str());
    let mut cmdline = quote_win_arg(viewer_exe.as_os_str());
    cmdline.push(b' ' as u16);
    cmdline.extend_from_slice(&quote_win_arg(target_path.as_os_str()));
    cmdline.push(0);

    let si = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();

    let qpc_before = query_qpc();
    unsafe {
        CreateProcessW(
            PCWSTR(app_wide.as_ptr()),
            Some(PWSTR(cmdline.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_DEFAULT_ERROR_MODE,
            None,
            PCWSTR::null(),
            &si,
            &mut pi,
        )
        .map_err(|e| format!("CreateProcessW failed for {}: {e}", viewer_exe.display()))?;
    }

    if !pi.hThread.is_invalid() {
        unsafe {
            let _ = CloseHandle(pi.hThread);
        }
    }

    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let creation_ft = unsafe {
        if GetProcessTimes(pi.hProcess, &mut creation, &mut exit, &mut kernel, &mut user).is_ok() {
            Some(filetime_parts_to_u64(creation.dwLowDateTime, creation.dwHighDateTime))
        } else {
            None
        }
    };

    let t0_qpc = anchor.resolve_t0_qpc(creation_ft, qpc_before);
    Ok(SpawnedViewer {
        pid: pi.dwProcessId,
        t0_qpc,
        handle: pi.hProcess,
    })
}

/// Enumerate all PIDs whose executable filename matches `exe_name` (case-insensitive).
pub fn list_pids_by_exe_name(exe_name: &str) -> Vec<u32> {
    let target_lower = exe_name.to_ascii_lowercase();
    let mut pids = Vec::new();
    let snap = match unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) } {
        Ok(h) if h != INVALID_HANDLE_VALUE => h,
        _ => return pids,
    };

    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut ok = unsafe { Process32FirstW(snap, &mut entry).is_ok() };
    while ok {
        let len = entry
            .szExeFile
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
        if name.to_ascii_lowercase() == target_lower {
            pids.push(entry.th32ProcessID);
        }
        ok = unsafe { Process32NextW(snap, &mut entry).is_ok() };
    }

    unsafe {
        let _ = CloseHandle(snap);
    }
    pids
}

/// Sum WorkingSet, PeakWorkingSet, and PrivateUsage (PROCESS_MEMORY_COUNTERS_EX) across all
/// processes sharing `exe_name`.
pub fn sample_memory_by_exe_name(exe_name: &str) -> MemSample {
    const MIB: f64 = 1024.0 * 1024.0;
    let mut ws: u64 = 0;
    let mut peak: u64 = 0;
    let mut priv_bytes: u64 = 0;

    for pid in list_pids_by_exe_name(exe_name) {
        let handle = unsafe {
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, false, pid)
                .or_else(|_| OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid))
        };
        let Ok(h) = handle else { continue };

        let mut pmc = PROCESS_MEMORY_COUNTERS_EX {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        let ok = unsafe {
            GetProcessMemoryInfo(
                h,
                &mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS,
                size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            )
            .is_ok()
        };
        if ok {
            ws = ws.saturating_add(pmc.WorkingSetSize as u64);
            peak = peak.saturating_add(pmc.PeakWorkingSetSize as u64);
            priv_bytes = priv_bytes.saturating_add(pmc.PrivateUsage as u64);
        }
        unsafe {
            let _ = CloseHandle(h);
        }
    }

    MemSample {
        ws_mb: ws as f64 / MIB,
        peak_mb: peak as f64 / MIB,
        private_mb: priv_bytes as f64 / MIB,
    }
}

/// Gracefully close all windows of processes matching `exe_name` with WM_CLOSE.
/// If any process remains alive after `grace_ms` (default 3000ms), force-terminate them.
pub fn close_viewer_gracefully(exe_name: &str, grace_ms: u64) {
    let pids = list_pids_by_exe_name(exe_name);
    if pids.is_empty() {
        return;
    }

    let visible_windows = win_wnd::find_visible_top_windows(&pids);
    let close_targets = if visible_windows.is_empty() {
        win_wnd::find_all_top_windows(&pids)
    } else {
        visible_windows
    };
    for hwnd in close_targets {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }

    let deadline = Instant::now() + Duration::from_millis(grace_ms);
    while Instant::now() < deadline {
        if list_pids_by_exe_name(exe_name).is_empty() {
            return;
        }
        thread::sleep(Duration::from_millis(25));
    }

    // Force terminate any stubborn remaining processes.
    for pid in list_pids_by_exe_name(exe_name) {
        if let Ok(h) = unsafe { OpenProcess(PROCESS_TERMINATE, false, pid) } {
            unsafe {
                let _ = TerminateProcess(h, 1);
                let _ = CloseHandle(h);
            }
        }
    }

    let kill_deadline = Instant::now() + Duration::from_millis(1000);
    while Instant::now() < kill_deadline {
        if list_pids_by_exe_name(exe_name).is_empty() {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
}
