//! Win32 창 생성, GDI 출력, 고해상도 대기 타이머, 메시지 루프 및 입력 연동.

use std::cell::{Cell, OnceCell, RefCell};
use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DwmFlush, DwmSetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, BeginPaint,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, EndPaint,
    GdiFlush, GetDC, GetMonitorInfoW, HDC, InvalidateRect, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTONULL, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
    MonitorFromWindow, PAINTSTRUCT, RGBQUAD, ReleaseDC, ScreenToClient, SelectObject,
    SetDIBitsToDevice, ValidateRect,
};
use windows_sys::Win32::System::DataExchange::COPYDATASTRUCT;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, SetWaitableTimer,
    TIMER_ALL_ACCESS,
};
use windows_sys::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem,
    GetDpiForWindow, SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::Input::Ime::ImmAssociateContextEx;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_MENU, VK_SHIFT,
};
use windows_sys::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW,
    GWL_STYLE, SMTO_ABORTIFHUNG, SW_RESTORE, SendMessageTimeoutW, SetForegroundWindow, WM_COPYDATA,
    WM_ENDSESSION,
    GWLP_USERDATA, GetClientRect, GetSystemMetrics, GetWindowLongPtrW, GetWindowPlacement,
    GetWindowRect, HCURSOR, HTCLIENT, HWND_TOP, IDC_ARROW, IDC_SIZEALL, IMAGE_ICON, IsIconic,
    IsZoomed, LR_DEFAULTSIZE, LR_SHARED, LoadCursorW, LoadImageW, MSG, MWMO_INPUTAVAILABLE,
    MsgWaitForMultipleObjectsEx, PM_NOREMOVE, PM_REMOVE, PeekMessageW, PostMessageW,
    PostQuitMessage, QS_ALLINPUT, RegisterClassExW, SIZE_MINIMIZED, SM_CXSMICON, SM_CYSMICON,
    SW_SHOW, SW_SHOWMAXIMIZED, SW_SHOWNA, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SetCursor, SetWindowLongPtrW, SetWindowPlacement,
    SetWindowPos, ShowWindow, ULW_ALPHA, UpdateLayeredWindow, WINDOWPLACEMENT, WM_APP,
    WM_CAPTURECHANGED, WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_DROPFILES, WM_ENTERSIZEMOVE,
    WM_ERASEBKGND, WM_EXITSIZEMOVE, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_MOVE, WM_NCDESTROY, WM_PAINT, WM_QUIT, WM_RBUTTONDOWN,
    WM_SETCURSOR, WM_SETTINGCHANGE, WM_SIZE, WNDCLASSEXW, WS_CLIPCHILDREN, WS_CLIPSIBLINGS,
    WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_EX_WINDOWEDGE, WS_OVERLAPPEDWINDOW, WS_POPUP,
};

use crate::app::{App, EventProxy, TickResult, UserEvent, WinAction};
use crate::{WheelBatch, should_skip_repeat_key, win};

const MAIN_CLASS: &str = "rustimgview_window";
const CURTAIN_CLASS: &str = "rustimgview_curtain";
/// 다른 실행 인스턴스가 "이 파일 열기"를 보낼 때 쓰는 WM_COPYDATA 식별값 ("RIV1")
const COPYDATA_OPEN: usize = 0x5249_5631;
const NORMAL_STYLE: u32 = WS_OVERLAPPEDWINDOW | WS_CLIPSIBLINGS | WS_CLIPCHILDREN;
const NORMAL_EX_STYLE: u32 = WS_EX_WINDOWEDGE | WS_EX_APPWINDOW;

struct WinState {
    app: RefCell<App>,
    rx: RefCell<mpsc::Receiver<UserEvent>>,
    hwnd_wake: Arc<AtomicIsize>,
    hinstance: HINSTANCE,
    cursor_arrow: HCURSOR,
    cursor_grab: HCURSOR,
    dark_titlebar: Cell<Option<bool>>,
    taskbar: OnceCell<Option<win::Taskbar>>,
    /// 2단계 스타일 커밋 중 중간 WM_SIZE가 선렌더 버퍼를 덮어쓰지 않도록 억제
    suppress_size_present: Cell<bool>,
}

/// Win10 1803+ 고해상도 대기 타이머 (~0.5ms). 미지원 환경은 None → ms 대기로 폴백.
struct WaitTimer(HANDLE);

impl WaitTimer {
    fn new() -> Option<Self> {
        // SAFETY: 유효한 플래그로 익명 자동 리셋 고해상도 타이머 생성
        let h = unsafe {
            CreateWaitableTimerExW(
                null(),
                null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            )
        };
        (h != 0).then_some(Self(h))
    }
}

impl Drop for WaitTimer {
    fn drop(&mut self) {
        // SAFETY: WaitTimer가 소유한 유효한 타이머 핸들 해제
        unsafe { CloseHandle(self.0) };
    }
}

pub fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn dpi_scale(hwnd: HWND) -> f64 {
    // SAFETY: 유효한 HWND면 창 DPI, 실패 시 96으로 폴백
    let dpi = if hwnd != 0 { unsafe { GetDpiForWindow(hwnd) } } else { 0 };
    if dpi == 0 { 1.0 } else { dpi as f64 / 96.0 }
}

fn client_size(hwnd: HWND) -> (u32, u32) {
    let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: RECT 포인터는 스택 변수이며 반환값 확인 후 사용
    if unsafe { GetClientRect(hwnd, &mut r) } == 0 {
        return (0, 0);
    }
    ((r.right - r.left).max(0) as u32, (r.bottom - r.top).max(0) as u32)
}

fn monitor_info(hwnd: HWND) -> Option<MONITORINFO> {
    // SAFETY: 가장 가까운 모니터 핸들을 얻어 사각형/작업영역 정보를 읽음
    unsafe {
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if mon == 0 {
            return None;
        }
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        (GetMonitorInfoW(mon, &mut mi) != 0).then_some(mi)
    }
}

fn monitor_rect(hwnd: HWND) -> Option<RECT> {
    monitor_info(hwnd).map(|mi| mi.rcMonitor)
}

/// 큰 이미지 맞춤 축소 목표 크기: 현재 창과 현재 모니터 전체 크기 중 큰 쪽
/// (전체화면 맞춤 보기 진입 시 원본 재디코딩을 피하기 위함)
fn decode_viewport(hwnd: HWND, cw: u32, ch: u32) -> (u32, u32) {
    match monitor_rect(hwnd) {
        Some(r) => (
            cw.max((r.right - r.left).max(0) as u32),
            ch.max((r.bottom - r.top).max(0) as u32),
        ),
        None => (cw, ch),
    }
}

fn primary_monitor_size() -> Option<(u32, u32)> {
    // SAFETY: 기본 모니터 사각형 조회
    unsafe {
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        if mon == 0 {
            return None;
        }
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(mon, &mut mi) == 0 {
            return None;
        }
        let w = (mi.rcMonitor.right - mi.rcMonitor.left).max(0) as u32;
        let h = (mi.rcMonitor.bottom - mi.rcMonitor.top).max(0) as u32;
        (w > 0 && h > 0).then_some((w, h))
    }
}

/// 전체화면 전환 동안 layered 팝업 커튼 창으로 모니터를 덮고 그 밑에서 전환 (Drop 시 반드시 파괴)
struct CurtainGuard(HWND);

impl CurtainGuard {
    fn show(state: &WinState, rect: RECT, width: u32, height: u32) -> Option<Self> {
        let count = (width as usize).checked_mul(height as usize)?;
        if width == 0 || height == 0 {
            return None;
        }
        let bmi = bitmap_info(width, height);
        let mut bits: *mut std::ffi::c_void = null_mut();
        // SAFETY: 화면 DC와 호환 메모리 DC·32bpp top-down DIBSection 생성
        let (screen_dc, mem_dc, hbmp) = unsafe {
            let screen_dc = GetDC(0);
            if screen_dc == 0 {
                return None;
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            let hbmp = if mem_dc != 0 {
                CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, 0, 0)
            } else {
                0
            };
            (screen_dc, mem_dc, hbmp)
        };

        let copied = if hbmp != 0 && !bits.is_null() {
            // App 차용은 framebuf → DIB 복사 동안만 짧게 유지
            if let Ok(app) = state.app.try_borrow() {
                if app.framebuf.len() >= count {
                    // SAFETY: CreateDIBSection이 할당한 width*height u32 버퍼에 알파 0xFF를 채워 복사
                    let dst = unsafe { std::slice::from_raw_parts_mut(bits.cast::<u32>(), count) };
                    for (o, &px) in dst.iter_mut().zip(&app.framebuf[..count]) {
                        *o = px | 0xFF00_0000;
                    }
                    true
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            false
        };

        let class_name = w(CURTAIN_CLASS);
        let ex_style = WS_EX_LAYERED
            | WS_EX_TOPMOST
            | WS_EX_TOOLWINDOW
            | WS_EX_NOACTIVATE
            | WS_EX_TRANSPARENT;
        // SAFETY: 차용 해제 상태에서 별도 DefWindowProcW 커튼 창 생성 및 ULW 원자적 커밋
        let curtain = unsafe {
            let mut curtain = 0;
            if copied {
                curtain = CreateWindowExW(
                    ex_style,
                    class_name.as_ptr(),
                    null(),
                    WS_POPUP,
                    rect.left,
                    rect.top,
                    width as i32,
                    height as i32,
                    0,
                    0,
                    state.hinstance,
                    null_mut(),
                );
                if curtain != 0 {
                    let old = SelectObject(mem_dc, hbmp);
                    let pt_dst = POINT { x: rect.left, y: rect.top };
                    let sz = SIZE { cx: width as i32, cy: height as i32 };
                    let pt_src = POINT { x: 0, y: 0 };
                    let blend = BLENDFUNCTION {
                        BlendOp: AC_SRC_OVER as u8,
                        BlendFlags: 0,
                        SourceConstantAlpha: 255,
                        AlphaFormat: AC_SRC_ALPHA as u8,
                    };
                    let ok = UpdateLayeredWindow(
                        curtain,
                        screen_dc,
                        &pt_dst,
                        &sz,
                        mem_dc,
                        &pt_src,
                        0,
                        &blend,
                        ULW_ALPHA,
                    );
                    SelectObject(mem_dc, old);
                    if ok == 0 {
                        DestroyWindow(curtain);
                        curtain = 0;
                    }
                }
            }
            if hbmp != 0 {
                DeleteObject(hbmp);
            }
            if mem_dc != 0 {
                DeleteDC(mem_dc);
            }
            ReleaseDC(0, screen_dc);
            curtain
        };
        if curtain == 0 {
            return None;
        }
        // SAFETY: 포커스를 빼앗지 않고 커튼 표시 후 DWM 합성 1회 보장
        unsafe {
            ShowWindow(curtain, SW_SHOWNA);
            DwmFlush();
        }
        Some(Self(curtain))
    }
}

impl Drop for CurtainGuard {
    fn drop(&mut self) {
        // SAFETY: 본 창의 GDI 커밋과 DWM 합성 반영 후 커튼 파괴
        unsafe {
            GdiFlush();
            DwmFlush();
            DestroyWindow(self.0);
        }
    }
}

/// 제목줄 다크/라이트 적용. 상태가 실제로 바뀐 경우 true 반환.
fn apply_titlebar_theme(hwnd: HWND, theme: u8, prev: Option<&Cell<Option<bool>>>) -> bool {
    let dark = win::is_dark_theme(theme);
    if let Some(cell) = prev {
        if cell.get() == Some(dark) {
            return false;
        }
        cell.set(Some(dark));
    }
    let val: i32 = i32::from(dark);
    // SAFETY: BOOL(i32) 4바이트로 제목줄 다크/라이트 모드 설정 (미지원 버전 실패는 무시)
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&val as *const i32).cast(),
            size_of::<i32>() as u32,
        );
    }
    true
}

fn refresh_titlebar(hwnd: HWND) {
    // SAFETY: 차용 해제 상태에서 SWP_FRAMECHANGED로 제목줄 색을 즉시 다시 그림
    unsafe {
        SetWindowPos(
            hwnd,
            0,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

fn lparam_eq_wide(lparam: LPARAM, expected: &str) -> bool {
    if lparam == 0 {
        return false;
    }
    let ptr = lparam as *const u16;
    // SAFETY: WM_SETTINGCHANGE의 non-null lParam은 NUL 종료 UTF-16 문자열 포인터
    unsafe {
        for (i, ch) in expected.encode_utf16().enumerate() {
            if *ptr.add(i) != ch {
                return false;
            }
        }
        *ptr.add(expected.len()) == 0
    }
}

/// 전체화면 해제 후 예상 클라이언트 크기 (선렌더용, 미세 오차 시 WM_SIZE에서 자동 재렌더)
fn restore_client_size(hwnd: HWND, saved: Option<&WINDOWPLACEMENT>) -> Option<(u32, u32)> {
    let wp = saved?;
    let dpi = (dpi_scale(hwnd) * 96.0).round() as u32;
    let mut adj = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: 일반 창 스타일의 비클라이언트 프레임 크기 계산
    unsafe { AdjustWindowRectExForDpi(&mut adj, NORMAL_STYLE, 0, NORMAL_EX_STYLE, dpi) };
    if wp.showCmd == SW_SHOWMAXIMIZED as u32 {
        let work = monitor_info(hwnd)?.rcWork;
        // 최대화 창은 외곽 리사이즈 테두리가 작업영역 밖으로 나가고 상단 제목줄만 안쪽에 남음
        let caption = (-adj.top - adj.bottom).max(0);
        let cw = (work.right - work.left).max(0) as u32;
        let ch = ((work.bottom - work.top) - caption).max(0) as u32;
        (cw > 0 && ch > 0).then_some((cw, ch))
    } else {
        let r = wp.rcNormalPosition;
        let frame_w = adj.right - adj.left;
        let frame_h = adj.bottom - adj.top;
        let cw = ((r.right - r.left) - frame_w).max(0) as u32;
        let ch = ((r.bottom - r.top) - frame_h).max(0) as u32;
        (cw > 0 && ch > 0).then_some((cw, ch))
    }
}

fn key_down(vk: u16) -> bool {
    // SAFETY: GetKeyState는 현재 스레드 메시지 큐의 키 상태만 읽음
    (unsafe { GetKeyState(vk as i32) } as u16 & 0x8000) != 0
}

fn lparam_pos(lparam: LPARAM) -> (f64, f64) {
    // 창 밖 드래그 시 음수 좌표가 오므로 부호 있는 i16으로 변환
    let x = (lparam & 0xFFFF) as i16 as f64;
    let y = ((lparam >> 16) & 0xFFFF) as i16 as f64;
    (x, y)
}

fn apply_cursor(state: &WinState, grabbing: bool) {
    // SAFETY: 시스템 공유 커서 핸들로 현재 커서 모양 즉시 갱신
    unsafe { SetCursor(if grabbing { state.cursor_grab } else { state.cursor_arrow }) };
}

pub fn bitmap_info(ww: u32, wh: u32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: ww as i32,
            biHeight: -(wh as i32), // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        bmiColors: [RGBQUAD { rgbBlue: 0, rgbGreen: 0, rgbRed: 0, rgbReserved: 0 }],
    }
}

fn present_dc(hdc: HDC, ww: u32, wh: u32, pixels: &[u32]) {
    if ww == 0 || wh == 0 || pixels.len() < (ww as usize).saturating_mul(wh as usize) {
        return;
    }
    let bmi = bitmap_info(ww, wh);
    // SAFETY: pixels 크기가 ww * wh 이상임을 위에서 확인했고 32bpp BI_RGB top-down과 일치함
    unsafe {
        SetDIBitsToDevice(
            hdc,
            0,
            0,
            ww,
            wh,
            0,
            0,
            0,
            wh,
            pixels.as_ptr().cast(),
            &bmi,
            DIB_RGB_COLORS,
        );
    }
}

/// 즉시 동기 렌더 + GDI 출력 (WM_SIZE, 최초 표시, 전체화면 해제, DPI 변경용)
fn present_now(hwnd: HWND, app: &mut App, cw: u32, ch: u32) {
    if cw == 0 || ch == 0 {
        return;
    }
    // 선렌더된 최신 framebuf가 크기까지 일치하면 재렌더 없이 즉시 출력
    if app.dirty || app.fb_size != (cw, ch) {
        let scale = dpi_scale(hwnd) as f32;
        if !app.render(cw, ch, scale) {
            return;
        }
    }
    // SAFETY: GetDC로 얻은 DC는 같은 함수 안에서 ReleaseDC로 반환함
    unsafe {
        let hdc = GetDC(hwnd);
        if hdc != 0 {
            present_dc(hdc, cw, ch, &app.framebuf);
            ReleaseDC(hwnd, hdc);
        }
        ValidateRect(hwnd, null());
    }
}

fn drain_events(state: &WinState) {
    // App 차용을 먼저 확보해 실패 시 채널의 로더 결과를 꺼내 버리지 않도록 함
    let Ok(mut app) = state.app.try_borrow_mut() else { return };
    let Ok(rx) = state.rx.try_borrow() else { return };
    while let Ok(ev) = rx.try_recv() {
        app.user_event(ev);
    }
}

fn taskbar_mark_fullscreen(state: &WinState, hwnd: HWND, fullscreen: bool) {
    if let Some(tb) = state.taskbar.get_or_init(win::Taskbar::new) {
        tb.mark_fullscreen(hwnd, fullscreen);
    }
}

/// Borderless 전체화면 전환. 반드시 App 차용이 해제된 상태에서 호출해야 함
/// (layered 팝업 커튼으로 모니터를 덮고 그 밑에서 스타일 커밋·셸 알림·크기 전환 후 커튼 파괴).
fn toggle_fullscreen(hwnd: HWND, state: &WinState) {
    let entering = state.app.try_borrow().is_ok_and(|a| !a.fullscreen);

    if entering {
        let Some(r) = monitor_rect(hwnd) else { return };
        let (tw, th) = ((r.right - r.left).max(0) as u32, (r.bottom - r.top).max(0) as u32);
        {
            let Ok(mut app) = state.app.try_borrow_mut() else { return };
            // SAFETY: Win32 C 구조체 WINDOWPLACEMENT는 0 초기화가 유효함
            let mut wp: WINDOWPLACEMENT = unsafe { std::mem::zeroed() };
            wp.length = size_of::<WINDOWPLACEMENT>() as u32;
            // SAFETY: length가 초기화된 WINDOWPLACEMENT를 유효한 HWND에 전달
            if unsafe { GetWindowPlacement(hwnd, &mut wp) } != 0 {
                app.saved_placement = Some(wp);
            }
            // 전환 전 모니터 크기로 선렌더 (커튼 내용이자 WM_SIZE 즉시 출력용)
            if tw > 0 && th > 0 && !app.is_waiting() {
                app.render(tw, th, dpi_scale(hwnd) as f32);
            }
            // SetWindowPos 중 동기 재진입되는 WM_SIZE/WM_MOVE가 일반 크기를 덮어쓰지 않게 먼저 표시
            app.fullscreen = true;
        }
        let curtain = CurtainGuard::show(state, r, tw, th);
        // 스타일 변경을 SWP_FRAMECHANGED로 커널에 먼저 커밋한 뒤 MarkFullscreenWindow → 모니터 크기 적용
        state.suppress_size_present.set(true);
        // SAFETY: 스타일에서 창 프레임을 빼고 SWP_FRAMECHANGED로 커널에 커밋
        unsafe {
            let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
            SetWindowLongPtrW(hwnd, GWL_STYLE, style & !(WS_OVERLAPPEDWINDOW as isize));
            SetWindowPos(
                hwnd,
                0,
                0,
                0,
                0,
                0,
                SWP_NOZORDER | SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED,
            );
        }
        taskbar_mark_fullscreen(state, hwnd, true);
        state.suppress_size_present.set(false);
        // SAFETY: 스타일 커밋 및 셸 알림 후 모니터 사각형으로 이동/리사이즈
        unsafe {
            SetWindowPos(hwnd, 0, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER);
        }
        drop(curtain);
    } else {
        // 커튼에 현재 전체화면 그림을 먼저 그려 모니터를 덮은 뒤 밑에서 복원
        let curtain = monitor_rect(hwnd).and_then(|r| {
            let (mw, mh) = ((r.right - r.left).max(0) as u32, (r.bottom - r.top).max(0) as u32);
            if let Ok(mut app) = state.app.try_borrow_mut() {
                if !app.is_waiting() && (app.dirty || app.fb_size != (mw, mh)) {
                    app.render(mw, mh, dpi_scale(hwnd) as f32);
                }
            }
            CurtainGuard::show(state, r, mw, mh)
        });
        let saved = {
            let Ok(mut app) = state.app.try_borrow_mut() else { return };
            let saved = app.saved_placement.take();
            if let Some((tw, th)) = restore_client_size(hwnd, saved.as_ref()) {
                if !app.is_waiting() {
                    app.render(tw, th, dpi_scale(hwnd) as f32);
                }
            }
            app.fullscreen = false;
            saved
        };
        let prev_size = client_size(hwnd);
        state.suppress_size_present.set(true);
        // SAFETY: 창 프레임 스타일 복원 후 SWP_FRAMECHANGED 커밋
        unsafe {
            let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
            SetWindowLongPtrW(hwnd, GWL_STYLE, style | (WS_OVERLAPPEDWINDOW as isize));
            SetWindowPos(
                hwnd,
                0,
                0,
                0,
                0,
                0,
                SWP_NOZORDER | SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED | SWP_NOACTIVATE,
            );
        }
        taskbar_mark_fullscreen(state, hwnd, false);
        state.suppress_size_present.set(false);
        // SAFETY: 이전 위치/크기(최대화 포함) 복원
        unsafe {
            if let Some(wp) = saved {
                SetWindowPlacement(hwnd, &wp);
            }
        }
        // 복원 크기가 전체화면 크기와 같아 WM_SIZE가 오지 않은 경우에만 커튼 해제 전 출력 보장
        let cur_size = client_size(hwnd);
        if cur_size == prev_size {
            if let Ok(mut app) = state.app.try_borrow_mut() {
                present_now(hwnd, &mut app, cur_size.0, cur_size.1);
            }
        }
        drop(curtain);
    }
}

fn run_action(hwnd: HWND, state: &WinState, mut action: Option<WinAction>) {
    while let Some(act) = action.take() {
        match act {
            WinAction::ToggleFullscreen => toggle_fullscreen(hwnd, state),
            WinAction::Close => {
                // SAFETY: App 차용 해제 상태에서 파괴 요청 (WM_DESTROY 재진입 안전)
                unsafe { DestroyWindow(hwnd) };
            }
            WinAction::Delete { permanent } => {
                let path = state.app.try_borrow().ok().and_then(|a| a.active_file());
                let Some(path) = path else { continue };
                // 모달 대화상자/IFileOperation 동안 메인 창 메시지가 재진입하므로 차용 밖에서 호출
                let result = win::delete_file(hwnd, &path, permanent);
                if let Ok(mut app) = state.app.try_borrow_mut() {
                    app.finish_delete(&path, result);
                }
            }
            WinAction::ContextMenu => {
                let menu_state = state.app.try_borrow().ok().map(|a| a.menu_state());
                let Some(menu_state) = menu_state else { continue };
                // TrackPopupMenu 모달 루프 중 WM_PAINT/WM_APP 재진입 안전을 위해 차용 밖에서 호출
                if let Some(cmd) = win::context_menu(hwnd, menu_state) {
                    action = state
                        .app
                        .try_borrow_mut()
                        .ok()
                        .and_then(|mut a| a.apply_menu_cmd(cmd));
                }
            }
            WinAction::Preferences => {
                let Some(prefs) = state.app.try_borrow().ok().map(|a| a.prefs()) else { continue };
                // DialogBoxParamW 모달 대화상자 중 재진입 안전을 위해 차용 밖에서 호출
                if let Some(p) = win::preferences(hwnd, prefs) {
                    let is_fs = state
                        .app
                        .try_borrow_mut()
                        .ok()
                        .map(|mut app| {
                            app.apply_preferences(p);
                            app.fullscreen
                        })
                        .unwrap_or(false);
                    if apply_titlebar_theme(hwnd, p.theme, Some(&state.dark_titlebar)) && !is_fs {
                        refresh_titlebar(hwnd);
                    }
                }
            }
        }
    }
}

/// 처음 보일 때 첫 그림을 그린 상태로 띄움 (SW_SHOW/SW_SHOWMAXIMIZED가 직접 활성화).
fn show_initial(hwnd: HWND, state: &WinState) {
    let (maximized, fullscreen) = {
        let Ok(mut app) = state.app.try_borrow_mut() else { return };
        let (maximized, fullscreen) = (app.settings.maximized, app.fullscreen);
        if !maximized || fullscreen {
            let (cw, ch) = client_size(hwnd);
            let scale = dpi_scale(hwnd) as f32;
            app.render(cw, ch, scale);
        }
        (maximized, fullscreen)
    };

    let cmd = if maximized && !fullscreen { SW_SHOWMAXIMIZED } else { SW_SHOW };
    // SAFETY: 숨겨둔 창을 표시하고 활성화함
    unsafe { ShowWindow(hwnd, cmd) };
    if fullscreen {
        // 시작부터 전체화면인 경우 창이 표시된 뒤 셸에 전체화면 창임을 알려 작업표시줄 아래로 내림
        taskbar_mark_fullscreen(state, hwnd, true);
    }
    if !maximized || fullscreen {
        if let Ok(app) = state.app.try_borrow() {
            let (cw, ch) = client_size(hwnd);
            if app.fb_size == (cw, ch) {
                // SAFETY: 미리 렌더한 첫 프레임을 즉시 출력해 흰 창 깜빡임 방지
                unsafe {
                    let hdc = GetDC(hwnd);
                    if hdc != 0 {
                        present_dc(hdc, cw, ch, &app.framebuf);
                        ReleaseDC(hwnd, hdc);
                    }
                    ValidateRect(hwnd, null());
                }
            }
        }
    }
}

fn wait_for_messages(timer: Option<&WaitTimer>, wake: Option<Instant>) {
    let Some(deadline) = wake else {
        // SAFETY: 대기 마감 시각이 없으면 INFINITE로 절전 대기 (유휴 CPU 0%)
        unsafe {
            MsgWaitForMultipleObjectsEx(0, null(), u32::MAX, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
        return;
    };
    let rem = deadline.saturating_duration_since(Instant::now());
    if rem.is_zero() {
        return;
    }
    if let Some(t) = timer {
        // 100ns 단위 음수 상대 시간 (최대 1시간으로 클램핑해 오버플로 방지)
        let intervals = (rem.min(Duration::from_secs(3600)).as_nanos() / 100).max(1) as i64;
        let due = -intervals;
        // SAFETY: 고해상도 대기 타이머 설정 후 입력 또는 타이머 만료까지 절전 대기
        unsafe {
            if SetWaitableTimer(t.0, &due, 0, None, null(), 0) != 0 {
                MsgWaitForMultipleObjectsEx(1, &t.0, u32::MAX, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                return;
            }
        }
    }
    let timeout_ms = (rem.as_millis() as u32).max(1);
    // SAFETY: 고해상도 타이머 미지원/실패 시 ms 타임아웃으로 폴백
    unsafe {
        MsgWaitForMultipleObjectsEx(0, null(), timeout_ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_ERASEBKGND {
        // 배경 브러시로 덮어쓰지 않아 깜빡임 방지
        return 1;
    }
    // SAFETY: GWLP_USERDATA는 창 초기화 완료 후 설정되고 WM_NCDESTROY에서 0으로 지워짐
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const WinState;
    if ptr.is_null() {
        // SAFETY: 초기화 전/파괴 후 메시지는 기본 처리기로 넘김
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    // SAFETY: WM_NCDESTROY 이전까지 메인 스레드에 살아 있는 WinState
    let state = unsafe { &*ptr };

    match msg {
        WM_PAINT => {
            // SAFETY: Win32 C 구조체 PAINTSTRUCT는 0 초기화가 유효함
            let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
            // SAFETY: BeginPaint와 EndPaint를 반드시 쌍으로 호출
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            let mut need_retry = false;
            if hdc != 0 {
                if let Ok(mut app) = state.app.try_borrow_mut() {
                    if !app.is_waiting() {
                        let (cw, ch) = client_size(hwnd);
                        if app.dirty || app.fb_size != (cw, ch) {
                            let scale = dpi_scale(hwnd) as f32;
                            app.render(cw, ch, scale);
                        }
                        if app.fb_size == (cw, ch) {
                            present_dc(hdc, cw, ch, &app.framebuf);
                        }
                    }
                } else {
                    debug_assert!(false, "re-entrant borrow in WM_PAINT");
                    need_retry = true;
                }
                // SAFETY: 위 BeginPaint에 대응하는 EndPaint
                unsafe { EndPaint(hwnd, &ps) };
                if need_retry {
                    // EndPaint 이후 무효화해야 다음 루프에서 누락 없이 다시 그림
                    // SAFETY: 유효한 HWND의 클라이언트 영역을 다시 무효화
                    unsafe { InvalidateRect(hwnd, null(), 0) };
                }
            }
            0
        }
        WM_ENTERSIZEMOVE => {
            if let Ok(mut app) = state.app.try_borrow_mut() {
                app.resizing = true;
                app.resized_during_drag = false;
            }
            0
        }
        WM_EXITSIZEMOVE => {
            if let Ok(mut app) = state.app.try_borrow_mut() {
                app.resizing = false;
                if app.resized_during_drag && !app.is_waiting() {
                    app.resized_during_drag = false;
                    app.dirty = true;
                    let (cw, ch) = client_size(hwnd);
                    present_now(hwnd, &mut app, cw, ch);
                }
            }
            0
        }
        WM_SIZE => {
            if wparam as u32 == SIZE_MINIMIZED {
                // 최소화 상태에서 전환 타이머가 0×0 화면을 반복 무효화하지 않도록 종료
                if let Ok(mut app) = state.app.try_borrow_mut() {
                    app.finish_zoom();
                    app.zoom_settle = None;
                    app.finish_scroll();
                }
            } else {
                let cw = (lparam & 0xFFFF) as u32;
                let ch = ((lparam >> 16) & 0xFFFF) as u32;
                if cw > 0 && ch > 0 {
                    if let Ok(mut app) = state.app.try_borrow_mut() {
                        let (vw, vh) = decode_viewport(hwnd, cw, ch);
                        app.set_viewport(vw, vh);
                        if app.resizing {
                            app.resized_during_drag = true;
                        }
                        // SAFETY: 유효한 HWND의 최대화/최소화 여부 확인
                        let normal = !app.fullscreen
                            && unsafe { IsZoomed(hwnd) == 0 && IsIconic(hwnd) == 0 };
                        if normal {
                            let scale = dpi_scale(hwnd);
                            app.settings.window_width = cw as f64 / scale;
                            app.settings.window_height = ch as f64 / scale;
                        }
                        if !app.is_waiting() && !state.suppress_size_present.get() {
                            // 새 크기의 첫 합성 프레임부터 올바른 그림이 나오도록 즉시 동기 출력
                            present_now(hwnd, &mut app, cw, ch);
                        }
                    } else {
                        debug_assert!(false, "re-entrant borrow in WM_SIZE");
                        // SAFETY: 차용 실패 시 다음 WM_PAINT에서 새 크기로 다시 그리도록 무효화
                        unsafe { InvalidateRect(hwnd, null(), 0) };
                    }
                }
            }
            0
        }
        WM_MOVE => {
            if let Ok(mut app) = state.app.try_borrow_mut() {
                let (cw, ch) = client_size(hwnd);
                let (vw, vh) = decode_viewport(hwnd, cw, ch);
                app.set_viewport(vw, vh);
                // SAFETY: 유효한 HWND의 최대화/최소화 여부 조회
                let normal =
                    !app.fullscreen && unsafe { IsZoomed(hwnd) == 0 && IsIconic(hwnd) == 0 };
                if normal {
                    let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
                    // SAFETY: 스택 RECT에 외곽 창 사각형을 기록
                    if unsafe { GetWindowRect(hwnd, &mut r) } != 0 {
                        app.settings.window_x = Some(r.left);
                        app.settings.window_y = Some(r.top);
                    }
                }
            }
            0
        }
        WM_DPICHANGED => {
            // SAFETY: WM_DPICHANGED의 lparam은 Windows가 계산한 제안 외곽 사각형 RECT 포인터
            let r = unsafe { *(lparam as *const RECT) };
            let prev_size = client_size(hwnd);
            let is_fs = if let Ok(mut app) = state.app.try_borrow_mut() {
                // 크기가 같아도 새 DPI로 오버레이가 다시 그려지도록 표시
                app.dirty = true;
                app.fullscreen
            } else {
                false
            };
            if !is_fs {
                // SAFETY: 차용 해제 상태에서 제안 사각형 적용 (동기 WM_SIZE 재진입 안전)
                unsafe {
                    SetWindowPos(
                        hwnd,
                        0,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            // 크기가 변하지 않아 WM_SIZE가 오지 않은 경우에만 여기서 직접 출력
            let cur_size = client_size(hwnd);
            if let Ok(mut app) = state.app.try_borrow_mut() {
                let (vw, vh) = decode_viewport(hwnd, cur_size.0, cur_size.1);
                app.set_viewport(vw, vh);
                if cur_size == prev_size && !app.is_waiting() {
                    present_now(hwnd, &mut app, cur_size.0, cur_size.1);
                }
            } else {
                debug_assert!(false, "re-entrant borrow in WM_DPICHANGED");
                // SAFETY: 차용 실패 시 다음 WM_PAINT에서 새 DPI로 다시 그리도록 무효화
                unsafe { InvalidateRect(hwnd, null(), 0) };
            }
            0
        }
        WM_SETTINGCHANGE => {
            if lparam_eq_wide(lparam, "ImmersiveColorSet") {
                let apply_sys = state
                    .app
                    .try_borrow()
                    .ok()
                    .filter(|a| a.settings.theme == 0)
                    .map(|a| a.fullscreen);
                if let Some(is_fs) = apply_sys {
                    if apply_titlebar_theme(hwnd, 0, Some(&state.dark_titlebar)) && !is_fs {
                        refresh_titlebar(hwnd);
                    }
                }
            }
            0
        }
        WM_APP => {
            drain_events(state);
            0
        }
        WM_KEYDOWN => {
            let repeat = (lparam & (1 << 30)) != 0;
            // SAFETY: Win32 C 구조체 MSG는 0 초기화가 유효함
            let mut next: MSG = unsafe { std::mem::zeroed() };
            // SAFETY: 반복 키 처리 중 큐에 다음 WM_KEYDOWN이 이미 밀려 있으면 건너뜀
            let queued = repeat
                && unsafe { PeekMessageW(&mut next, hwnd, WM_KEYDOWN, WM_KEYDOWN, PM_NOREMOVE) }
                    != 0;
            if should_skip_repeat_key(repeat, queued) {
                return 0;
            }
            let vk = wparam as u16;
            let shift = key_down(VK_SHIFT);
            let ctrl = key_down(VK_CONTROL);
            let alt = key_down(VK_MENU);
            let action = state
                .app
                .try_borrow_mut()
                .ok()
                .and_then(|mut app| app.on_key(vk, shift, ctrl, alt, repeat));
            run_action(hwnd, state, action);
            0
        }
        WM_LBUTTONDOWN => {
            let pos = lparam_pos(lparam);
            if let Ok(mut app) = state.app.try_borrow_mut() {
                app.on_left_down(pos);
            }
            // 차용 밖에서 캡처 설정 (WM_CAPTURECHANGED 동기 재진입 안전)
            // SAFETY: 창 밖 드래그 중에도 마우스 이벤트를 계속 받기 위해 캡처 설정
            unsafe { SetCapture(hwnd) };
            apply_cursor(state, true);
            0
        }
        WM_LBUTTONUP => {
            // ReleaseCapture가 WM_CAPTURECHANGED를 동기 전송하므로 먼저 클릭/더블클릭을 확정
            if let Ok(mut app) = state.app.try_borrow_mut() {
                app.on_left_up();
            }
            // SAFETY: 드래그/클릭 종료 후 마우스 캡처 해제
            unsafe { ReleaseCapture() };
            apply_cursor(state, false);
            0
        }
        WM_MOUSEMOVE => {
            let pos = lparam_pos(lparam);
            if let Ok(mut app) = state.app.try_borrow_mut() {
                app.on_mouse_move(pos);
            }
            0
        }
        WM_RBUTTONDOWN => {
            if let Ok(mut app) = state.app.try_borrow_mut() {
                app.reset_pointer();
            }
            // SAFETY: 좌클릭 드래그 중 우클릭했을 때 캡처가 남지 않게 해제
            unsafe { ReleaseCapture() };
            apply_cursor(state, false);
            run_action(hwnd, state, Some(WinAction::ContextMenu));
            0
        }
        WM_MOUSEWHEEL => {
            const MK_CONTROL: usize = 0x0008;
            let mut batch = WheelBatch::new((wparam >> 16) as i16, (wparam & MK_CONTROL) != 0);
            let mut last_lp = lparam;
            // 큐에 밀린 같은 Ctrl 상태의 WM_MOUSEWHEEL을 한 번에 합산해 백로그 방지
            // SAFETY: Win32 C 구조체 MSG는 0 초기화가 유효함
            let mut next: MSG = unsafe { std::mem::zeroed() };
            loop {
                // SAFETY: 다음 WM_MOUSEWHEEL을 먼저 확인해 같은 Ctrl 상태일 때만 꺼냄
                if unsafe {
                    PeekMessageW(&mut next, hwnd, WM_MOUSEWHEEL, WM_MOUSEWHEEL, PM_NOREMOVE)
                } == 0
                {
                    break;
                }
                let next_delta = (next.wParam >> 16) as i16;
                let next_ctrl = (next.wParam & MK_CONTROL) != 0;
                if !batch.try_push(next_delta, next_ctrl) {
                    break;
                }
                // SAFETY: 위에서 확인한 같은 Ctrl 상태의 WM_MOUSEWHEEL 1건을 큐에서 제거
                if unsafe {
                    PeekMessageW(&mut next, hwnd, WM_MOUSEWHEEL, WM_MOUSEWHEEL, PM_REMOVE)
                } == 0
                {
                    break;
                }
                last_lp = next.lParam;
            }
            let mut pt = POINT {
                x: (last_lp & 0xFFFF) as i16 as i32,
                y: ((last_lp >> 16) & 0xFFFF) as i16 as i32,
            };
            // SAFETY: 마지막 WM_MOUSEWHEEL의 화면 좌표를 클라이언트 좌표로 변환
            unsafe { ScreenToClient(hwnd, &mut pt) };
            if let Ok(mut app) = state.app.try_borrow_mut() {
                app.on_wheel((pt.x as f64, pt.y as f64), batch.delta, batch.smooth, batch.ctrl);
            }
            0
        }
        WM_SETCURSOR => {
            if (lparam & 0xFFFF) as u32 == HTCLIENT {
                let grabbing = state.app.try_borrow().is_ok_and(|a| a.is_grabbing());
                apply_cursor(state, grabbing);
                1
            } else {
                // 창 테두리 리사이즈 커서 등은 Windows 기본 처리기에 맡김
                // SAFETY: 클라이언트 영역 밖 커서 처리 위임
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        WM_CAPTURECHANGED => {
            // 정상 WM_LBUTTONUP에서는 이미 left_button == Up이므로 last_click을 건드리지 않음
            if let Ok(mut app) = state.app.try_borrow_mut() {
                if app.is_grabbing() {
                    app.reset_pointer();
                }
            }
            apply_cursor(state, false);
            0
        }
        WM_KILLFOCUS => {
            if let Ok(mut app) = state.app.try_borrow_mut() {
                app.reset_pointer();
            }
            // SAFETY: 포커스 상실 시 남아 있을 수 있는 마우스 캡처 해제
            unsafe { ReleaseCapture() };
            apply_cursor(state, false);
            0
        }
        WM_DROPFILES => {
            let hdrop = wparam as HDROP;
            // SAFETY: WM_DROPFILES의 wparam은 유효한 HDROP이며 조회 후 반드시 DragFinish로 해제함
            let path = unsafe {
                let len = DragQueryFileW(hdrop, 0, null_mut(), 0) as usize;
                let path = if len > 0 {
                    let mut buf = vec![0u16; len + 1];
                    let copied =
                        DragQueryFileW(hdrop, 0, buf.as_mut_ptr(), (len + 1) as u32) as usize;
                    (copied > 0).then(|| PathBuf::from(OsString::from_wide(&buf[..copied])))
                } else {
                    None
                };
                DragFinish(hdrop);
                path
            };
            if let Some(p) = path {
                if let Ok(mut app) = state.app.try_borrow_mut() {
                    app.open(p);
                }
            }
            0
        }
        WM_COPYDATA => {
            // SAFETY: WM_COPYDATA의 lparam은 이 메시지 처리 중에만 유효한 COPYDATASTRUCT
            let cds = unsafe { &*(lparam as *const COPYDATASTRUCT) };
            if cds.dwData != COPYDATA_OPEN || cds.lpData.is_null() {
                return 0;
            }
            // SAFETY: lpData는 cbData 바이트. 정렬을 가정하지 않고 바이트로 읽음
            let bytes = unsafe { std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize) };
            let wide: Vec<u16> = bytes.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
            let path = PathBuf::from(OsString::from_wide(&wide));
            match state.app.try_borrow_mut() {
                Ok(mut app) => {
                    app.open(path);
                    1
                }
                Err(_) => 0,
            }
        }
        WM_ENDSESSION => {
            // 시스템 종료·로그오프 땐 WM_DESTROY 없이 프로세스가 끝나므로 여기서 설정 저장
            if wparam != 0 {
                if let Ok(mut app) = state.app.try_borrow_mut() {
                    // SAFETY: 유효한 HWND의 최대화 여부 조회
                    let is_zoomed = unsafe { IsZoomed(hwnd) != 0 };
                    app.exiting(is_zoomed, client_size(hwnd));
                }
            }
            0
        }
        WM_CLOSE => {
            // SAFETY: App 차용 없이 창 파괴 요청 → WM_DESTROY에서 설정 저장 및 종료
            unsafe { DestroyWindow(hwnd) };
            0
        }
        WM_DESTROY => {
            state.hwnd_wake.store(0, Ordering::Release);
            if let Ok(mut app) = state.app.try_borrow_mut() {
                // SAFETY: WM_DESTROY 시점의 유효한 HWND 상태 조회
                let is_zoomed = unsafe { IsZoomed(hwnd) != 0 };
                app.exiting(is_zoomed, client_size(hwnd));
                app.hwnd = 0;
            }
            // SAFETY: 메인 메시지 루프 종료 요청
            unsafe { PostQuitMessage(0) };
            0
        }
        WM_NCDESTROY => {
            // SAFETY: 파괴 완료 후 댕글링 포인터 접근 차단
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
            0
        }
        _ => {
            // SAFETY: 처리하지 않는 메시지(WM_SYSKEYDOWN, WM_SETTEXT 등)는 기본 처리기로 전달
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

/// 이미 떠 있는 뷰어 창에 파일을 넘기고 앞으로 가져옴. 넘겼으면 true (이 프로세스는 창 없이 종료).
// shortcut: 동시에 여러 개가 처음 실행되면 각자 창을 띄움, 문제되면 named mutex로 첫 인스턴스를 정함
fn send_to_running(path: &Path) -> bool {
    let class = w(MAIN_CLASS);
    // SAFETY: 클래스 이름으로 최상위 창만 찾음
    let hwnd = unsafe { FindWindowW(class.as_ptr(), null()) };
    if hwnd == 0 {
        return false;
    }
    // 받는 프로세스의 현재 폴더가 다르므로 절대 경로로 보냄
    let Ok(abs) = std::path::absolute(path) else { return false };
    let wide: Vec<u16> = abs.as_os_str().encode_wide().collect();
    let cds = COPYDATASTRUCT {
        dwData: COPYDATA_OPEN,
        cbData: (wide.len() * 2) as u32,
        lpData: wide.as_ptr() as *mut _,
    };
    let mut result = 0usize;
    // SAFETY: cds와 wide는 동기 전송이 끝날 때까지 살아 있음. 멈춘 창이면 3초 뒤 포기
    let sent = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_COPYDATA,
            0,
            &cds as *const COPYDATASTRUCT as LPARAM,
            SMTO_ABORTIFHUNG,
            3000,
            &mut result,
        )
    };
    // 시작 중이라 아직 받을 준비가 안 된 창 등은 0을 돌려줌 → 새 창으로 엶
    if sent == 0 || result == 0 {
        return false;
    }
    // SAFETY: 최소화돼 있으면 복원하고, 사용자가 방금 실행한 프로세스의 권한으로 앞으로 가져옴
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        SetForegroundWindow(hwnd);
    }
    true
}

pub fn run() {
    // SAFETY: 창 생성 전 Per-Monitor V2 DPI 인식 활성화 (구버전 Windows 실패는 무시)
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };

    let arg = std::env::args_os().nth(1).map(PathBuf::from);
    if let Some(p) = &arg {
        if !crate::settings::Settings::load().open_in_new_window && send_to_running(p) {
            return;
        }
    }
    let path = arg.unwrap_or_else(|| PathBuf::from("."));
    let (tx, rx) = mpsc::channel();
    let hwnd_wake = Arc::new(AtomicIsize::new(0));
    let proxy = EventProxy { tx, hwnd: hwnd_wake.clone() };
    let app = App::new(proxy, path, primary_monitor_size());

    // SAFETY: 현재 exe 모듈 핸들 조회
    let hinstance = unsafe { GetModuleHandleW(null()) };
    let class_name = w(MAIN_CLASS);

    // SAFETY: 리소스 1번(build.rs)에서 큰/작은 아이콘과 시스템 커서 로드
    let (icon_big, icon_sm, cursor_arrow, cursor_grab) = unsafe {
        let big = LoadImageW(hinstance, 1 as *const u16, IMAGE_ICON, 0, 0, LR_DEFAULTSIZE | LR_SHARED);
        let sm = LoadImageW(
            hinstance,
            1 as *const u16,
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_SHARED,
        );
        (big, sm, LoadCursorW(0, IDC_ARROW), LoadCursorW(0, IDC_SIZEALL))
    };

    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: 0, // 자체 더블클릭 판정 유지(CS_DBLCLKS 미사용), WM_SIZE에서 직접 전체 렌더
        lpfnWndProc: Some(wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: icon_big,
        hCursor: cursor_arrow,
        hbrBackground: 0, // 배경 브러시 없음 (깜빡임 방지)
        lpszMenuName: null(),
        lpszClassName: class_name.as_ptr(),
        hIconSm: icon_sm,
    };
    // SAFETY: 유효한 WNDCLASSEXW로 메인 창 클래스 등록
    assert_ne!(unsafe { RegisterClassExW(&wc) }, 0, "RegisterClassExW failed");

    // 전체화면 전환 커튼 창용 클래스 1회 등록 (App 차용과 무관한 DefWindowProcW 전용)
    let curtain_name = w(CURTAIN_CLASS);
    let curtain_wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(DefWindowProcW),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: 0,
        hCursor: 0,
        hbrBackground: 0,
        lpszMenuName: null(),
        lpszClassName: curtain_name.as_ptr(),
        hIconSm: 0,
    };
    // SAFETY: 유효한 WNDCLASSEXW로 커튼 창 클래스 등록 (실패 시 커튼 생성이 None으로 폴백)
    unsafe { RegisterClassExW(&curtain_wc) };

    let state = Box::new(WinState {
        app: RefCell::new(app),
        rx: RefCell::new(rx),
        hwnd_wake: hwnd_wake.clone(),
        hinstance,
        cursor_arrow,
        cursor_grab,
        dark_titlebar: Cell::new(None),
        taskbar: OnceCell::new(),
        suppress_size_present: Cell::new(false),
    });

    let (init_x, init_y, win_w, win_h, want_max, want_fs, init_theme) = {
        let mut app = state.app.borrow_mut();
        let cfg = &mut app.settings;
        // 저장된 위치가 현재 연결된 모니터 안에 있을 때만 사용 (모니터를 뺀 경우 화면 밖에 뜨지 않게)
        let pos = cfg.window_x.zip(cfg.window_y).filter(|&(x, y)| {
            let pt = POINT { x: x + 100, y: y + 20 }; // 제목줄 근처 한 점
            // SAFETY: 화면 좌표에 해당하는 모니터 존재 여부만 조회
            unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONULL) != 0 }
        });
        let (ix, iy) = match pos {
            Some((x, y)) => (x, y),
            None => {
                (cfg.window_x, cfg.window_y) = (None, None);
                (CW_USEDEFAULT, CW_USEDEFAULT)
            }
        };
        (ix, iy, cfg.window_width, cfg.window_height, cfg.maximized, cfg.fullscreen, cfg.theme)
    };

    // 초기 생성 시 대략적인 외곽 크기 (생성 직후 창 DPI로 정확히 맞춤)
    // SAFETY: 시스템 DPI 조회
    let sys_dpi = unsafe { GetDpiForSystem() }.max(96);
    let title = w("rustimgview");
    let mut init_rect = RECT {
        left: 0,
        top: 0,
        right: (win_w * sys_dpi as f64 / 96.0).round() as i32,
        bottom: (win_h * sys_dpi as f64 / 96.0).round() as i32,
    };
    // SAFETY: WS_OVERLAPPEDWINDOW의 외곽 사각형 계산
    unsafe { AdjustWindowRectExForDpi(&mut init_rect, NORMAL_STYLE, 0, NORMAL_EX_STYLE, sys_dpi) };

    // SAFETY: 숨김 상태(WS_VISIBLE 없음)로 창 생성. GWLP_USERDATA는 초기 배치 후 연결
    let hwnd = unsafe {
        CreateWindowExW(
            NORMAL_EX_STYLE,
            class_name.as_ptr(),
            title.as_ptr(),
            NORMAL_STYLE,
            init_x,
            init_y,
            init_rect.right - init_rect.left,
            init_rect.bottom - init_rect.top,
            0,
            0,
            hinstance,
            null_mut(),
        )
    };
    assert_ne!(hwnd, 0, "CreateWindowExW failed");

    // SAFETY: 창에서 IME 연결 해제해 한글 모드에서도 조합 창이 뜨지 않게 함
    unsafe { ImmAssociateContextEx(hwnd, 0, 0) };
    // SAFETY: 탐색기 등에서 창으로 파일 드래그앤드롭 허용
    unsafe { DragAcceptFiles(hwnd, 1) };
    // 첫 표시 전 제목줄 테마 적용
    apply_titlebar_theme(hwnd, init_theme, Some(&state.dark_titlebar));

    // 실제 배치된 모니터의 DPI에 맞춰 클라이언트 크기 정확히 조정
    let scale = dpi_scale(hwnd);
    let dpi = (scale * 96.0).round() as u32;
    let mut exact_rect = RECT {
        left: 0,
        top: 0,
        right: (win_w * scale).round() as i32,
        bottom: (win_h * scale).round() as i32,
    };
    // SAFETY: 창의 실제 DPI로 클라이언트 크기에 맞는 외곽 크기 계산 후 적용
    unsafe {
        AdjustWindowRectExForDpi(&mut exact_rect, NORMAL_STYLE, 0, NORMAL_EX_STYLE, dpi);
        let mut flags = SWP_NOZORDER | SWP_NOACTIVATE;
        if init_x == CW_USEDEFAULT {
            flags |= SWP_NOMOVE;
        }
        SetWindowPos(
            hwnd,
            0,
            init_x,
            init_y,
            exact_rect.right - exact_rect.left,
            exact_rect.bottom - exact_rect.top,
            flags,
        );
    }

    // 시작부터 전체화면이면 일반 상태 placement를 먼저 저장한 뒤 숨긴 채로 borderless 전환
    if want_fs {
        // SAFETY: Win32 C 구조체 WINDOWPLACEMENT는 0 초기화가 유효함
        let mut wp: WINDOWPLACEMENT = unsafe { std::mem::zeroed() };
        wp.length = size_of::<WINDOWPLACEMENT>() as u32;
        // SAFETY: 일반 상태 위치/크기를 저장하고 maximized였으면 복원 시 최대화되도록 기록
        if unsafe { GetWindowPlacement(hwnd, &mut wp) } != 0 {
            if want_max {
                wp.showCmd = SW_SHOWMAXIMIZED as u32;
            }
            let mut app = state.app.borrow_mut();
            app.saved_placement = Some(wp);
            app.fullscreen = true;
        }
        if let Some(r) = monitor_rect(hwnd) {
            // SAFETY: 숨김 상태에서 borderless 스타일 적용 후 SWP_FRAMECHANGED 커밋
            unsafe {
                let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
                SetWindowLongPtrW(hwnd, GWL_STYLE, style & !(WS_OVERLAPPEDWINDOW as isize));
                SetWindowPos(
                    hwnd,
                    0,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOZORDER | SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED | SWP_NOACTIVATE,
                );
            }
            taskbar_mark_fullscreen(&state, hwnd, true);
            // SAFETY: 숨김 상태에서 모니터 사각형 적용
            unsafe {
                SetWindowPos(
                    hwnd,
                    HWND_TOP,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOOWNERZORDER | SWP_NOACTIVATE,
                );
            }
        }
    }

    // 초기 배치 완료 후 state 연결 및 뷰포트·제목 동기화
    {
        let mut app = state.app.borrow_mut();
        app.hwnd = hwnd;
        let (cw, ch) = client_size(hwnd);
        let (vw, vh) = decode_viewport(hwnd, cw, ch);
        app.set_viewport(vw, vh);
        app.update_title();
    }
    let state_ptr = Box::into_raw(state);
    // SAFETY: state_ptr은 이벤트 루프가 끝날 때까지 살아 있으며 WM_NCDESTROY에서 0으로 해제됨
    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize) };
    hwnd_wake.store(hwnd, Ordering::Release);
    // 창 생성 전 이미 채널에 도착한 로더 결과를 깨움
    // SAFETY: 유효한 HWND에 빈 깨우기 메시지 게시
    unsafe { PostMessageW(hwnd, WM_APP, 0, 0) };

    // ───────────── 이벤트 루프 ─────────────
    let timer = WaitTimer::new();
    // SAFETY: state_ptr은 루프 종료 후 아래에서 Box::from_raw로 회수할 때까지 유효함
    let state_ref = unsafe { &*state_ptr };
    // SAFETY: Win32 C 구조체 MSG는 0 초기화가 유효함
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    'main: loop {
        // SAFETY: 현재 스레드 메시지 큐의 대기 메시지를 모두 처리
        while unsafe { PeekMessageW(&mut msg, 0, 0, 0, PM_REMOVE) } != 0 {
            if msg.message == WM_QUIT {
                break 'main;
            }
            // SAFETY: WM_CHAR를 쓰지 않으므로 TranslateMessage 없이 바로 분배
            unsafe { DispatchMessageW(&msg) };
        }

        drain_events(state_ref);

        let tick = state_ref.app.borrow_mut().tick();
        match tick {
            TickResult::ShowInitial => show_initial(hwnd, state_ref),
            TickResult::Wait(wake) => wait_for_messages(timer.as_ref(), wake),
        }
    }

    drop(timer);
    // SAFETY: WM_QUIT 이후 창은 파괴됐으며 GWLP_USERDATA도 0이므로 소유권 회수 안전
    drop(unsafe { Box::from_raw(state_ptr) });
}
