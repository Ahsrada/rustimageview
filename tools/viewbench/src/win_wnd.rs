use std::mem::size_of;
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT, SendInput, SetFocus,
    VK_RIGHT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GW_OWNER, GWL_EXSTYLE, GetClientRect, GetCursorPos,
    GetForegroundWindow, GetWindow, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId,
    IsIconic, IsWindow, IsWindowVisible, IsZoomed, SW_RESTORE, SWP_NOACTIVATE, SWP_NOZORDER,
    SetCursorPos, SetForegroundWindow, SetWindowPos, ShowWindow, WS_EX_TOOLWINDOW,
    WS_EX_TRANSPARENT,
};
use windows::core::BOOL;

use crate::core::Rect;
use crate::win_proc::query_qpc;

struct FindState<'a> {
    pids: &'a [u32],
    found: Option<HWND>,
}

unsafe extern "system" fn enum_find_main(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let state = unsafe { &mut *(lparam.0 as *mut FindState<'_>) };
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if !state.pids.contains(&pid) {
        return BOOL::from(true);
    }
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return BOOL::from(true);
        }
        if let Ok(owner) = GetWindow(hwnd, GW_OWNER)
            && !owner.0.is_null()
        {
            return BOOL::from(true);
        }
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if (ex & (WS_EX_TOOLWINDOW.0 | WS_EX_TRANSPARENT.0)) != 0 {
            return BOOL::from(true);
        }
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r).is_err() {
            return BOOL::from(true);
        }
        if r.right - r.left < 50 || r.bottom - r.top < 50 {
            return BOOL::from(true);
        }
    }
    state.found = Some(hwnd);
    BOOL::from(false)
}

/// Find the main visible top-level viewer window, skipping hidden 0x0 or transparent
/// windows (e.g. the fullscreen curtain), tool windows, and owned popups.
pub fn find_main_window(pids: &[u32]) -> Option<HWND> {
    if pids.is_empty() {
        return None;
    }
    let mut state = FindState { pids, found: None };
    unsafe {
        let _ = EnumWindows(Some(enum_find_main), LPARAM(&mut state as *mut _ as isize));
    }
    state.found
}

struct AllState<'a> {
    pids: &'a [u32],
    windows: Vec<HWND>,
}

unsafe extern "system" fn enum_all_top(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let state = unsafe { &mut *(lparam.0 as *mut AllState<'_>) };
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if state.pids.contains(&pid) {
        let is_owned = unsafe { GetWindow(hwnd, GW_OWNER).map(|o| !o.0.is_null()).unwrap_or(false) };
        if !is_owned {
            state.windows.push(hwnd);
        }
    }
    BOOL::from(true)
}

pub fn find_all_top_windows(pids: &[u32]) -> Vec<HWND> {
    if pids.is_empty() {
        return Vec::new();
    }
    let mut state = AllState { pids, windows: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(enum_all_top), LPARAM(&mut state as *mut _ as isize));
    }
    state.windows
}

pub fn find_visible_top_windows(pids: &[u32]) -> Vec<HWND> {
    find_all_top_windows(pids)
        .into_iter()
        .filter(|&h| unsafe {
            if !IsWindowVisible(h).as_bool() {
                return false;
            }
            let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
            (ex & (WS_EX_TOOLWINDOW.0 | WS_EX_TRANSPARENT.0)) == 0
        })
        .collect()
}

pub fn is_window_valid(hwnd: HWND) -> bool {
    unsafe { IsWindow(Some(hwnd)).as_bool() }
}

pub fn get_window_rect(hwnd: HWND) -> Option<Rect> {
    let mut r = RECT::default();
    unsafe {
        GetWindowRect(hwnd, &mut r).ok()?;
    }
    let rect = Rect::new(r.left, r.top, r.right, r.bottom);
    if rect.is_empty() { None } else { Some(rect) }
}

/// Client area in physical screen coordinates.
pub fn get_client_rect_screen(hwnd: HWND) -> Option<Rect> {
    let mut r = RECT::default();
    unsafe {
        GetClientRect(hwnd, &mut r).ok()?;
    }
    let mut tl = POINT { x: r.left, y: r.top };
    let mut br = POINT { x: r.right, y: r.bottom };
    unsafe {
        if !ClientToScreen(hwnd, &mut tl).as_bool() || !ClientToScreen(hwnd, &mut br).as_bool() {
            return None;
        }
    }
    let rect = Rect::new(tl.x.min(br.x), tl.y.min(br.y), tl.x.max(br.x), tl.y.max(br.y));
    if rect.is_empty() { None } else { Some(rect) }
}

/// Only used during warmup (run 0) so the viewer saves this position/size on WM_CLOSE.
pub fn place_window(hwnd: HWND, x: i32, y: i32, w: i32, h: i32) {
    unsafe {
        if IsZoomed(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            thread::sleep(Duration::from_millis(50));
        }
        let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

/// Bring the viewer window to foreground without ever synthesizing Alt keys.
/// 1. AttachThreadInput + BringWindowToTop + SetForegroundWindow (+ SetFocus)
/// 2. Fallback: click the title bar via SendInput (spaced >= 700ms to avoid double-click maximize).
pub fn focus_window(hwnd: HWND, last_click: &mut Option<Instant>) -> bool {
    unsafe {
        if GetForegroundWindow() == hwnd {
            return true;
        }
        let me = GetCurrentThreadId();
        let fg_hwnd = GetForegroundWindow();
        let fg_tid = if !fg_hwnd.0.is_null() {
            GetWindowThreadProcessId(fg_hwnd, None)
        } else {
            0
        };
        let target_tid = GetWindowThreadProcessId(hwnd, None);

        let attached_fg = fg_tid != 0 && fg_tid != me && AttachThreadInput(me, fg_tid, true).as_bool();
        let attached_target = target_tid != 0
            && target_tid != me
            && target_tid != fg_tid
            && AttachThreadInput(me, target_tid, true).as_bool();

        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        if attached_target || target_tid == me {
            let _ = SetFocus(Some(hwnd));
        }

        if attached_target {
            let _ = AttachThreadInput(me, target_tid, false);
        }
        if attached_fg {
            let _ = AttachThreadInput(me, fg_tid, false);
        }
    }

    thread::sleep(Duration::from_millis(50));
    if unsafe { GetForegroundWindow() } == hwnd {
        return true;
    }

    // Fallback: click title bar center. Keep >= 700ms gap to prevent double-click maximize.
    if let Some(prev) = *last_click {
        let elapsed = prev.elapsed();
        if elapsed < Duration::from_millis(700) {
            thread::sleep(Duration::from_millis(700) - elapsed);
        }
    }

    let Some(r) = get_window_rect(hwnd) else {
        return false;
    };
    let mut old_cursor = POINT::default();
    let had_cursor = unsafe { GetCursorPos(&mut old_cursor).is_ok() };

    let click_x = (r.left + r.right) / 2;
    let click_y = r.top + 15;
    unsafe {
        let _ = SetCursorPos(click_x, click_y);
        let inputs = [
            INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dwFlags: MOUSEEVENTF_LEFTDOWN,
                        ..Default::default()
                    },
                },
            },
            INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dwFlags: MOUSEEVENTF_LEFTUP,
                        ..Default::default()
                    },
                },
            },
        ];
        let _ = SendInput(&inputs, size_of::<INPUT>() as i32);
    }

    *last_click = Some(Instant::now());
    thread::sleep(Duration::from_millis(100));
    if had_cursor {
        unsafe {
            let _ = SetCursorPos(old_cursor.x, old_cursor.y);
        }
    }

    unsafe { GetForegroundWindow() == hwnd }
}

/// Send Right Arrow key press/release via SendInput and return QPC captured right before SendInput.
pub fn send_right_arrow() -> Result<i64, String> {
    let inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_RIGHT,
                    wScan: 0x4D,
                    dwFlags: KEYEVENTF_EXTENDEDKEY,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_RIGHT,
                    wScan: 0x4D,
                    dwFlags: KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
    ];

    let qpc_before = query_qpc();
    let sent = unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
    if sent != inputs.len() as u32 {
        return Err(format!("SendInput sent {sent}/{} events", inputs.len()));
    }
    Ok(qpc_before)
}
