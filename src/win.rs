//! Windows 전용: 우클릭 메뉴, 환경설정 대화상자(파일 연결), 압축파일 선택 창.
//! 모두 Win32 기본 컨트롤(windows-sys, winit이 이미 쓰는 0.52)만 사용.

use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey,
    RegCreateKeyExW, RegDeleteKeyValueW, RegDeleteTreeW, RegGetValueW, RegSetValueExW,
};
use windows_sys::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows_sys::Win32::UI::Controls::{BST_CHECKED, BST_UNCHECKED, CheckDlgButton, IsDlgButtonChecked};
use windows_sys::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify, ShellExecuteW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, DialogBoxParamW, EndDialog, GetCursorPos, MB_ICONINFORMATION, MB_OK,
    MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MessageBoxW, SW_SHOWNORMAL, SetForegroundWindow,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_COMMAND, WM_INITDIALOG,
};

use crate::source::ASSOC_GROUPS;

fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

// ───────────── 우클릭 메뉴 ─────────────

pub enum MenuCmd {
    ToggleInfo,
    OpenArchive,
    Preferences,
}

/// 커서 위치에 메뉴를 띄우고 고른 항목을 돌려줌. archive: 탐색기가 풀어준 파일이면 원래 압축파일 이름
pub fn context_menu(hwnd: HWND, info: bool, archive: Option<&str>) -> Option<MenuCmd> {
    // SAFETY: 메뉴 핸들은 이 함수 안에서 만들고 해제함
    unsafe {
        let m = CreatePopupMenu();
        let check = if info { MF_CHECKED } else { MF_UNCHECKED };
        AppendMenuW(m, MF_STRING | check, 1, w("정보 표시\tI").as_ptr());
        if let Some(a) = archive {
            AppendMenuW(m, MF_STRING, 2, w(&format!("압축파일 열기 ({a})")).as_ptr());
        }
        AppendMenuW(m, MF_SEPARATOR, 0, null());
        AppendMenuW(m, MF_STRING, 3, w("환경설정...").as_ptr());
        let mut p = POINT { x: 0, y: 0 };
        GetCursorPos(&mut p);
        SetForegroundWindow(hwnd); // 없으면 메뉴 밖을 눌러도 안 닫힘
        let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, 0, hwnd, null());
        DestroyMenu(m);
        match cmd {
            1 => Some(MenuCmd::ToggleInfo),
            2 => Some(MenuCmd::OpenArchive),
            3 => Some(MenuCmd::Preferences),
            _ => None,
        }
    }
}

// ───────────── 압축파일 선택 창 ─────────────

/// 파일 열기 창 (이름 미리 입력). 취소하면 None
pub fn pick_archive(hwnd: HWND, name: &str, dir: Option<&Path>) -> Option<PathBuf> {
    let mut buf = vec![0u16; 32768];
    for (d, s) in buf.iter_mut().zip(name.encode_utf16()) {
        *d = s;
    }
    let filter = w("압축파일\0*.zip;*.cbz;*.7z;*.cb7;*.tar;*.cbt\0모든 파일\0*.*\0");
    let title = w(&format!("{name} 위치 선택"));
    let dir = dir.map(|d| w(&d.to_string_lossy()));
    // SAFETY: 구조체는 0으로 초기화 후 필요한 필드만 채움, 버퍼는 호출 동안 유효
    unsafe {
        let mut ofn: OPENFILENAMEW = std::mem::zeroed();
        ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        ofn.hwndOwner = hwnd;
        ofn.lpstrFilter = filter.as_ptr();
        ofn.lpstrFile = buf.as_mut_ptr();
        ofn.nMaxFile = buf.len() as u32;
        ofn.lpstrTitle = title.as_ptr();
        ofn.lpstrInitialDir = dir.as_ref().map_or(null(), |d| d.as_ptr());
        ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
        if GetOpenFileNameW(&mut ofn) == 0 {
            return None;
        }
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..len])))
}

// ───────────── 환경설정: 파일 연결 (HKCU\Software\Classes, 관리자 권한 불필요) ─────────────

const CLASSES: &str = "Software\\Classes\\";
const ID_FIRST: i32 = 1000;
const ID_ALL: i32 = 900;
const ID_NONE: i32 = 901;
const ID_DEFAULT_APPS: i32 = 902;

fn progid(ext: &str) -> String {
    format!("lustimgview.{ext}")
}

fn reg_set(sub: &str, name: Option<&str>, val: &str) {
    let (sub, val, name) = (w(&format!("{CLASSES}{sub}")), w(val), name.map(w));
    // SAFETY: 키는 열고 바로 닫음, 문자열은 호출 동안 유효
    unsafe {
        let mut k: HKEY = 0;
        let r = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            sub.as_ptr(),
            0,
            null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            null(),
            &mut k,
            null_mut(),
        );
        if r == 0 {
            let n = name.as_ref().map_or(null(), |n| n.as_ptr());
            RegSetValueExW(k, n, 0, REG_SZ, val.as_ptr().cast(), (val.len() * 2) as u32);
            RegCloseKey(k);
        }
    }
}

fn reg_get(sub: &str) -> Option<String> {
    let sub = w(&format!("{CLASSES}{sub}"));
    let mut buf = [0u16; 512];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: 버퍼 크기를 바이트로 전달
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, sub.as_ptr(), null(), RRF_RT_REG_SZ, null_mut(), buf.as_mut_ptr().cast(), &mut size)
    };
    (r == 0).then(|| String::from_utf16_lossy(&buf[..(size as usize / 2).saturating_sub(1)]))
}

fn is_registered(ext: &str) -> bool {
    reg_get(&progid(ext)).is_some()
}

fn register(ext: &str, label: &str, icon_id: usize, exe: &str) {
    let id = progid(ext);
    reg_set(&id, None, &format!("{label} ({ext})"));
    reg_set(&format!("{id}\\DefaultIcon"), None, &format!("\"{exe}\",-{icon_id}"));
    reg_set(&format!("{id}\\shell\\open\\command"), None, &format!("\"{exe}\" \"%1\""));
    reg_set(&format!(".{ext}\\OpenWithProgids"), Some(&id), "");
    // 사용자가 Windows에서 직접 고른 기본 앱(UserChoice)이 있으면 그쪽이 우선함
    reg_set(&format!(".{ext}"), None, &id);
}

fn unregister(ext: &str) {
    let id = progid(ext);
    let wid = w(&id);
    // SAFETY: 없는 키/값 삭제는 오류 코드만 돌려줌
    unsafe {
        RegDeleteTreeW(HKEY_CURRENT_USER, w(&format!("{CLASSES}{id}")).as_ptr());
        RegDeleteKeyValueW(HKEY_CURRENT_USER, w(&format!("{CLASSES}.{ext}\\OpenWithProgids")).as_ptr(), wid.as_ptr());
        if reg_get(&format!(".{ext}")).as_deref() == Some(id.as_str()) {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, w(&format!("{CLASSES}.{ext}")).as_ptr(), null());
        }
    }
}

/// 환경설정 대화상자 (assets/lustimgview.rc의 100번)
pub fn preferences(hwnd: HWND) {
    // SAFETY: 리소스는 exe에 포함됨 (build.rs), 대화상자는 닫힐 때까지 모달
    unsafe {
        DialogBoxParamW(GetModuleHandleW(null()), 100 as _, hwnd, Some(dlg_proc), 0);
    }
}

unsafe extern "system" fn dlg_proc(h: HWND, msg: u32, wp: WPARAM, _: LPARAM) -> isize {
    let set_all = |f: &dyn Fn(usize) -> bool| {
        for i in 0..ASSOC_GROUPS.len() {
            let state = if f(i) { BST_CHECKED } else { BST_UNCHECKED };
            // SAFETY: h는 이 대화상자
            unsafe { CheckDlgButton(h, ID_FIRST + i as i32, state) };
        }
    };
    match msg {
        WM_INITDIALOG => {
            set_all(&|i| is_registered(ASSOC_GROUPS[i].1[0]));
            1
        }
        WM_COMMAND => {
            match (wp & 0xFFFF) as i32 {
                1 => {
                    apply(h);
                    // SAFETY: 모달 대화상자 종료
                    unsafe { EndDialog(h, 1) };
                }
                2 => unsafe {
                    EndDialog(h, 0);
                },
                ID_ALL => set_all(&|_| true),
                ID_NONE => set_all(&|_| false),
                ID_DEFAULT_APPS => unsafe {
                    ShellExecuteW(h, w("open").as_ptr(), w("ms-settings:defaultapps").as_ptr(), null(), null(), SW_SHOWNORMAL);
                },
                _ => return 0,
            }
            1
        }
        _ => 0,
    }
}

fn apply(h: HWND) {
    let Some(exe) = std::env::current_exe().ok().map(|p| p.display().to_string()) else { return };
    let mut added = false;
    for (i, (label, exts)) in ASSOC_GROUPS.iter().enumerate() {
        // SAFETY: h는 이 대화상자
        let on = unsafe { IsDlgButtonChecked(h, ID_FIRST + i as i32) } == BST_CHECKED;
        let was = is_registered(exts[0]);
        for ext in *exts {
            // 체크된 것은 매번 다시 씀: exe를 옮긴 뒤 적용하면 경로가 갱신됨
            if on {
                register(ext, label, i + 2, &exe);
            } else if was {
                unregister(ext);
            }
        }
        added |= on && !was;
    }
    // SAFETY: 탐색기에 연결 변경 알림
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, null(), null()) };
    if added {
        let text = w("파일 형식을 연결했습니다.\n\n\
            Windows에 다른 앱이 기본으로 지정돼 있으면, 해당 파일을 처음 열 때 앱을 고르라는 창이 뜨거나 \
            '기본 앱 설정'에서 lustimgview로 바꿔야 합니다.\n\n\
            exe 파일을 다른 곳으로 옮기면 환경설정에서 다시 '적용'을 눌러 주세요.");
        // SAFETY: 단순 메시지 상자
        unsafe { MessageBoxW(h, text.as_ptr(), w("lustimgview").as_ptr(), MB_OK | MB_ICONINFORMATION) };
    }
}
