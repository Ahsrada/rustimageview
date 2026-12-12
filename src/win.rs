use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{GlobalFree, HANDLE, HWND, LPARAM, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CBM_INIT, CreateDIBitmap, DIB_RGB_COLORS, DeleteObject, GetDC,
    ReleaseDC,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::Win32::System::Ole::{CF_BITMAP, CF_DIB, CF_HDROP, DROPEFFECT_COPY, DROPEFFECT_MOVE};
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegDeleteKeyValueW,
    RegDeleteTreeW, RegGetValueW, RegSetKeyValueW,
};
use windows_sys::Win32::UI::Controls::{BST_CHECKED, BST_UNCHECKED, CheckDlgButton, IsDlgButtonChecked};
use windows_sys::Win32::UI::Shell::{
    CFSTR_PREFERREDDROPEFFECT, DROPFILES, SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify,
    ShellExecuteW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, DialogBoxParamW, EndDialog, GetCursorPos, MB_ICONINFORMATION, MB_OK,
    IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, HMENU,
    MessageBoxW, SW_SHOWNORMAL, SetDlgItemTextW, SetForegroundWindow,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_COMMAND, WM_INITDIALOG,
};

use crate::orient::Op;
use crate::source::ASSOC_GROUPS;
use crate::window::{bitmap_info, w};
use crate::{Zoom, decode::Decoded};

#[derive(Clone, Copy)]
pub enum MenuCmd {
    View(Zoom),
    ZoomBy(f64),
    First,
    Last,
    Step(isize),
    Archive(isize),
    Fullscreen,
    Playback,
    Help,
    ToggleInfo,
    ToggleExif,
    CopyImage,
    CopyFile,
    Cut,
    Recycle,
    Preferences,
    Transform(Op),
}

pub struct MenuState {
    pub zoom: Zoom,
    pub info: bool,
    pub exif: bool,
    pub help: bool,
    pub fullscreen: bool,
    pub paused: Option<bool>,
    pub image: bool,
    pub editable: bool,
    pub multiple: bool,
    pub archive: bool,
    pub rotatable: bool,
}

enum Item {
    Cmd(MenuCmd, &'static str, u32),
    Sep,
    Sub(&'static str, Vec<Item>),
}

pub fn context_menu(hwnd: HWND, state: MenuState) -> Option<MenuCmd> {
    use Item::{Cmd, Sep, Sub};
    use MenuCmd::*;
    let enabled = |on| if on { 0 } else { MF_GRAYED };
    let checked = |on| if on { MF_CHECKED } else { 0 };
    let orig = Zoom::Manual(1.0);
    let fullscreen = if state.fullscreen { "전체화면 해제\tF11" } else { "전체화면\tF11" };
    let playback = if state.paused == Some(true) { "애니메이션 재생\t." } else { "애니메이션 일시정지\t." };
    let mut items = vec![
        Sub("보기", vec![
            Cmd(View(orig), "원본 크기\t1", checked(state.zoom == orig)),
            Cmd(View(Zoom::FitWidth), "너비에 맞춤\t2", checked(state.zoom == Zoom::FitWidth)),
            Cmd(View(Zoom::Fit), "창에 맞춤\t3", checked(state.zoom == Zoom::Fit)),
            Sep,
            Cmd(ZoomBy(1.25), "확대\t+", enabled(state.image)),
            Cmd(ZoomBy(0.8), "축소\t-", enabled(state.image)),
            Sep,
            Cmd(Fullscreen, fullscreen, 0),
            Cmd(Playback, playback, enabled(state.paused.is_some())),
        ]),
        Sub("이동", vec![
            Cmd(First, "처음 장\tHome", enabled(state.multiple)),
            Cmd(Step(-1), "이전 장\t←", enabled(state.multiple)),
            Cmd(Step(1), "다음 장\t→", enabled(state.multiple)),
            Cmd(Last, "마지막 장\tEnd", enabled(state.multiple)),
            Sep,
            Cmd(Archive(-1), "이전 압축파일\t[", enabled(state.archive)),
            Cmd(Archive(1), "다음 압축파일\t]", enabled(state.archive)),
        ]),
    ];
    if state.rotatable {
        items.push(Sub("회전/반전", vec![
            Cmd(Transform(Op::Rotate), "시계 방향 90° 회전", 0),
            Cmd(Transform(Op::FlipH), "좌우 반전", 0),
            Cmd(Transform(Op::FlipV), "상하 반전", 0),
        ]));
    }
    items.extend([
        Sub("파일", vec![
            Cmd(CopyImage, "이미지 복사\tCtrl+C", enabled(state.image)),
            Cmd(CopyFile, "파일 복사\tCtrl+Shift+C", enabled(state.editable)),
            Cmd(Cut, "파일 잘라내기\tCtrl+X", enabled(state.editable)),
            Sep,
            Cmd(Recycle, "휴지통으로 이동\tDelete", enabled(state.editable)),
        ]),
        Sep,
        Cmd(ToggleInfo, "정보 표시\tI", checked(state.info)),
        Cmd(ToggleExif, "EXIF 정보 표시\tE", checked(state.exif)),
        Cmd(Help, "도움말\tF1", checked(state.help)),
        Sep,
        Cmd(Preferences, "환경설정...", 0),
    ]);
    fn build(m: HMENU, items: &[Item], cmds: &mut Vec<MenuCmd>) {
        for item in items {
            // SAFETY: m은 살아있는 메뉴이고 하위 메뉴는 부모에 붙어 함께 해제됨
            unsafe {
                match item {
                    Item::Cmd(cmd, label, flags) => {
                        cmds.push(*cmd);
                        AppendMenuW(m, MF_STRING | flags, cmds.len(), w(label).as_ptr())
                    }
                    Item::Sep => AppendMenuW(m, MF_SEPARATOR, 0, null()),
                    Item::Sub(label, sub) => {
                        let s = CreatePopupMenu();
                        build(s, sub, cmds);
                        AppendMenuW(m, MF_POPUP, s as usize, w(label).as_ptr())
                    }
                };
            }
        }
    }
    let mut cmds = Vec::new();
    // SAFETY: 메뉴 핸들은 이 함수 안에서 만들고 해제함
    unsafe {
        let m = CreatePopupMenu();
        if m == 0 {
            return None;
        }
        build(m, &items, &mut cmds);
        let mut p = POINT { x: 0, y: 0 };
        GetCursorPos(&mut p);
        SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, 0, hwnd, null());
        DestroyMenu(m);
        cmds.get((cmd as usize).checked_sub(1)?).copied()
    }
}

struct ClipboardBlock {
    format: u32,
    handle: HANDLE,
}

impl ClipboardBlock {
    fn new<T: Copy>(format: u32, header: T, data: &[u8]) -> io::Result<Self> {
        let head_size = size_of::<T>();
        let size = head_size.checked_add(data.len()).ok_or_else(|| io::Error::other("클립보드 데이터가 너무 큼"))?;
        // SAFETY: 쓰기 범위는 할당 크기 이내이며 복사 후 잠금을 해제함
        unsafe {
            let memory = GlobalAlloc(GMEM_MOVEABLE, size);
            if memory.is_null() {
                return Err(io::Error::last_os_error());
            }
            let block = Self { format, handle: memory as HANDLE };
            let ptr = GlobalLock(memory).cast::<u8>();
            if ptr.is_null() {
                return Err(io::Error::last_os_error());
            }
            ptr.cast::<T>().write_unaligned(header);
            std::ptr::copy_nonoverlapping(data.as_ptr(), ptr.add(head_size), data.len());
            GlobalUnlock(memory);
            Ok(block)
        }
    }

}

impl Drop for ClipboardBlock {
    fn drop(&mut self) {
        if self.handle != 0 {
            // SAFETY: 클립보드가 가져가지 않은 핸들만 할당 방식에 맞춰 해제함.
            unsafe {
                if self.format == u32::from(CF_BITMAP) {
                    DeleteObject(self.handle);
                } else {
                    GlobalFree(self.handle as _);
                }
            }
        }
    }
}

fn write_clipboard(hwnd: HWND, blocks: &mut [ClipboardBlock]) -> io::Result<()> {
    // SAFETY: 창이 열린 동안만 접근하며 성공한 블록의 소유권을 Windows로 넘김
    unsafe {
        if OpenClipboard(hwnd) == 0 {
            return Err(io::Error::last_os_error());
        }
        let result = (|| {
            if EmptyClipboard() == 0 {
                return Err(io::Error::last_os_error());
            }
            for block in blocks {
                if SetClipboardData(block.format, block.handle) == 0 {
                    let err = io::Error::last_os_error();
                    EmptyClipboard();
                    return Err(err);
                }
                block.handle = 0;
            }
            Ok(())
        })();
        CloseClipboard();
        result
    }
}

fn shell_path(path: &Path) -> io::Result<Vec<u16>> {
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::VerbatimDisk(_) => { wide.drain(..4); }
            Prefix::VerbatimUNC(..) => { wide.splice(..8, [b'\\' as u16; 2]); }
            Prefix::Disk(_) | Prefix::UNC(..) => {}
            _ => return Err(io::Error::other("Windows 탐색기에서 사용할 수 없는 경로")),
        },
        _ => return Err(io::Error::other("절대 경로가 아님")),
    }
    let normal = PathBuf::from(OsString::from_wide(&wide));
    if !normal.is_absolute() || normal.canonicalize()? != path.canonicalize()? {
        return Err(io::Error::other("Windows 탐색기 경로가 원본 파일과 일치하지 않음"));
    }
    Ok(wide)
}

fn file_clipboard(path: &Path, effect: u32) -> io::Result<[ClipboardBlock; 2]> {
    let mut name = shell_path(path)?;
    name.extend([0, 0]);
    let header = DROPFILES { pFiles: size_of::<DROPFILES>() as u32, pt: POINT { x: 0, y: 0 }, fNC: 0, fWide: 1 };
    // SAFETY: 형식 이름은 Windows가 제공한 NUL 종료 상수임
    let format = unsafe { RegisterClipboardFormatW(CFSTR_PREFERREDDROPEFFECT) };
    if format == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok([
        ClipboardBlock::new(format, effect, &[])?,
        ClipboardBlock::new(CF_HDROP.into(), header, bytemuck::cast_slice(&name))?,
    ])
}

fn image_clipboard(hwnd: HWND, w: u32, h: u32, pixels: &[u32]) -> io::Result<ClipboardBlock> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "invalid clipboard bitmap dimensions");
    if w == 0 || h == 0 || w > i32::MAX as u32 || h > i32::MAX as u32 || u64::from(w) * u64::from(h) != pixels.len() as u64 {
        return Err(invalid());
    }
    let info = bitmap_info(w, h);
    // SAFETY: 각 줄은 32비트 픽셀이며 위에서 버퍼가 헤더의 크기와 일치하는지 확인함.
    let bitmap = unsafe {
        let dc = GetDC(hwnd);
        if dc == 0 {
            0
        } else {
            let bitmap = CreateDIBitmap(dc, &info.bmiHeader, CBM_INIT as u32, pixels.as_ptr().cast(), &info, DIB_RGB_COLORS);
            ReleaseDC(hwnd, dc);
            bitmap
        }
    };
    if bitmap == 0 {
        ClipboardBlock::new(CF_DIB.into(), info.bmiHeader, bytemuck::cast_slice(pixels))
    } else {
        Ok(ClipboardBlock { format: CF_BITMAP.into(), handle: bitmap })
    }
}

pub fn copy_image(hwnd: HWND, image: &Decoded, pixels: &[u32]) -> io::Result<()> {
    write_clipboard(hwnd, &mut [image_clipboard(hwnd, image.pw, image.ph, pixels)?])
}

pub fn copy_file(hwnd: HWND, path: &Path, cut: bool) -> io::Result<()> {
    let effect = if cut { DROPEFFECT_MOVE } else { DROPEFFECT_COPY };
    write_clipboard(hwnd, &mut file_clipboard(path, effect)?)
}

#[cfg(test)]
#[test]
fn native_clipboard_bitmap_preserves_rows_and_colors() {
    use windows_sys::Win32::Graphics::Gdi::GetDIBits;

    let pixels = [0xff0000, 0x0000ff, 0x00ff00, 0xffffff];
    let block = image_clipboard(0, 2, 2, &pixels).unwrap();
    assert_eq!(block.format, u32::from(CF_BITMAP));
    let mut result = [0u32; 4];
    let mut info = bitmap_info(2, 2);
    // SAFETY: 2×2 32비트 비트맵을 같은 크기의 버퍼로 읽음.
    let lines = unsafe {
        let dc = GetDC(0);
        assert_ne!(dc, 0);
        let lines = GetDIBits(dc, block.handle, 0, 2, result.as_mut_ptr().cast(), &mut info, DIB_RGB_COLORS);
        ReleaseDC(0, dc);
        lines
    };
    assert_eq!(lines, 2);
    assert_eq!(result.map(|pixel| pixel & 0xffffff), pixels);
}

pub fn editable_file(path: &Path) -> bool {
    path.file_name().is_some_and(|name| !name.to_string_lossy().contains(':'))
        && path.symlink_metadata().is_ok_and(|md| md.is_file())
        && path.canonicalize().is_ok_and(|file| {
            let temp = std::env::temp_dir();
            !file.starts_with(temp.canonicalize().unwrap_or(temp))
        })
}

pub fn delete_file(hwnd: HWND, path: &Path, permanent: bool) -> io::Result<bool> {
    if !editable_file(path) {
        return Ok(false);
    }
    if !permanent {
        return recycle_file(hwnd, path).map(|()| true);
    }
    let prompt = w(&format!("이 파일을 완전히 삭제할까요?\n\n{}", path.display()));
    // SAFETY: 대화상자가 열려 있는 동안 문자열과 소유 창이 유효함
    let answer = unsafe {
        MessageBoxW(hwnd, prompt.as_ptr(), w("이미지 완전 삭제").as_ptr(), MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2)
    };
    if answer != IDYES {
        return Ok(false);
    }
    std::fs::remove_file(path)?;
    Ok(true)
}

fn recycle_file(hwnd: HWND, path: &Path) -> io::Result<()> {
    use winsafe::{self as shell, co, prelude::*};

    let name = String::from_utf16(&shell_path(path)?).map_err(io::Error::other)?;
    let hresult = |err: co::HRESULT| io::Error::other(err.to_string());
    let _com = shell::CoInitializeEx(co::COINIT::APARTMENTTHREADED).map_err(hresult)?;
    let item = shell::SHCreateItemFromParsingName::<shell::IShellItem>(&name, None::<&shell::IBindCtx>).map_err(hresult)?;
    let op = shell::CoCreateInstance::<shell::IFileOperation>(
        &co::CLSID::FileOperation, None::<&shell::IUnknown>, co::CLSCTX::INPROC_SERVER,
    ).map_err(hresult)?;
    // SAFETY: 앱이 소유하고 있는 창의 HWND를 빌림
    op.SetOwnerWindow(&unsafe { shell::HWND::from_ptr(hwnd as _) }).map_err(hresult)?;
    op.SetOperationFlags(
        co::FOF::ALLOWUNDO | co::FOF::WANTNUKEWARNING | co::FOF::NORECURSION | co::FOF::NO_CONNECTED_ELEMENTS,
    ).map_err(hresult)?;
    let sink = shell::IFileOperationProgressSink::new_impl();
    sink.PreDeleteItem(|flags, _| {
        if flags.has(co::TSF::DELETE_RECYCLE_IF_POSSIBLE) {
            Ok(())
        } else {
            Err(co::HRESULT::E_ABORT.into())
        }
    });
    op.DeleteItem(&item, Some(&sink)).map_err(hresult)?;
    op.PerformOperations().map_err(hresult)?;
    if op.GetAnyOperationsAborted().map_err(hresult)? {
        return Err(io::Error::other("휴지통 이동이 취소됨"));
    }
    match path.symlink_metadata() {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err(io::Error::other("파일이 휴지통으로 이동하지 않음")),
    }
}

pub struct Taskbar {
    list: winsafe::ITaskbarList2,
    _com: winsafe::guard::CoUninitializeGuard,
}

impl Taskbar {
    pub fn new() -> Option<Self> {
        use winsafe::{self as shell, co, prelude::*};
        let com = shell::CoInitializeEx(co::COINIT::APARTMENTTHREADED).ok()?;
        let list = shell::CoCreateInstance::<shell::ITaskbarList2>(
            &co::CLSID::TaskbarList,
            None::<&shell::IUnknown>,
            co::CLSCTX::ALL,
        )
        .ok()?;
        list.HrInit().ok()?;
        Some(Self { list, _com: com })
    }

    pub fn mark_fullscreen(&self, hwnd: HWND, fullscreen: bool) {
        use winsafe::{self as shell, prelude::*};
        // SAFETY: 앱이 소유하고 있는 유효한 창의 HWND를 빌림
        let h = unsafe { shell::HWND::from_ptr(hwnd as _) };
        let _ = self.list.MarkFullscreenWindow(&h, fullscreen);
    }
}

const CLASSES: &str = "Software\\Classes\\";
const ID_FIRST: i32 = 1000;
const ID_ALL: i32 = 900;
const ID_NONE: i32 = 901;
const ID_DEFAULT_APPS: i32 = 902;

fn progid(ext: &str) -> String {
    format!("rustimgview.{ext}")
}

fn reg_set(sub: &str, name: Option<&str>, val: &str) {
    let (sub, val, name) = (w(&format!("{CLASSES}{sub}")), w(val), name.map(w));
    let name = name.as_ref().map_or(null(), |n| n.as_ptr());
    // SAFETY: 문자열은 호출 동안 유효하며 바이트 크기에 종단 NUL을 포함함
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            sub.as_ptr(),
            name,
            REG_SZ,
            val.as_ptr().cast(),
            (val.len() * 2) as u32,
        );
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
    reg_set(&format!(".{ext}"), None, &id);
}

fn unregister(ext: &str, id: &str) {
    let wid = w(&id);
    // SAFETY: 없는 키/값 삭제는 오류 코드만 돌려줌
    unsafe {
        RegDeleteTreeW(HKEY_CURRENT_USER, w(&format!("{CLASSES}{id}")).as_ptr());
        RegDeleteKeyValueW(HKEY_CURRENT_USER, w(&format!("{CLASSES}.{ext}\\OpenWithProgids")).as_ptr(), wid.as_ptr());
        if reg_get(&format!(".{ext}")).as_deref() == Some(id) {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, w(&format!("{CLASSES}.{ext}")).as_ptr(), null());
        }
    }
}

pub fn is_dark_theme(theme: u8) -> bool {
    match theme {
        1 => false,
        2 => true,
        _ => {
            let sub = w("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
            let name = w("AppsUseLightTheme");
            let mut val: u32 = 1;
            let mut size = size_of::<u32>() as u32;
            // SAFETY: DWORD 버퍼 크기(4바이트)를 전달해 현재 사용자 테마 값을 읽음
            let r = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    sub.as_ptr(),
                    name.as_ptr(),
                    RRF_RT_REG_DWORD,
                    null_mut(),
                    (&mut val as *mut u32).cast(),
                    &mut size,
                )
            };
            r == 0 && val == 0
        }
    }
}

const ID_WHEEL_ZOOM: i32 = 910;
const ID_WHEEL_NAV: i32 = 911;
const ID_RESET_ZOOM: i32 = 912;
const ID_THEME_SYSTEM: i32 = 913;
const ID_THEME_LIGHT: i32 = 914;
const ID_THEME_DARK: i32 = 915;

const ID_NEW_WINDOW: i32 = 916;
const ID_VERSION: i32 = 920;
const ID_REPO: i32 = 921;
const REPO_URL: &str = "https://github.com/Ahsrada/rustimageview";

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Prefs {
    pub wheel_zoom: bool,
    pub reset_zoom: bool,
    pub theme: u8,
    pub new_window: bool,
}

impl Prefs {
    fn pack(self) -> isize {
        self.wheel_zoom as isize
            | ((self.reset_zoom as isize) << 1)
            | ((self.theme.min(2) as isize) << 2)
            | ((self.new_window as isize) << 4)
    }

    fn unpack(v: isize) -> Self {
        let theme = ((v >> 2) & 3) as u8;
        Prefs {
            wheel_zoom: v & 1 != 0,
            reset_zoom: v & 2 != 0,
            theme: if theme <= 2 { theme } else { 0 },
            new_window: v & 16 != 0,
        }
    }
}

pub fn preferences(hwnd: HWND, prefs: Prefs) -> Option<Prefs> {
    // SAFETY: 인스턴스 0은 현재 exe에 포함된 리소스를 사용함
    let r = unsafe { DialogBoxParamW(0, 100 as _, hwnd, Some(dlg_proc), prefs.pack()) };
    (r > 0).then(|| Prefs::unpack(r - 1))
}

unsafe extern "system" fn dlg_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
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
            let p = Prefs::unpack(lp);
            let theme_id = match p.theme {
                1 => ID_THEME_LIGHT,
                2 => ID_THEME_DARK,
                _ => ID_THEME_SYSTEM,
            };
            // SAFETY: h는 이 대화상자
            unsafe {
                CheckDlgButton(h, if p.wheel_zoom { ID_WHEEL_ZOOM } else { ID_WHEEL_NAV }, BST_CHECKED);
                CheckDlgButton(h, ID_RESET_ZOOM, if p.reset_zoom { BST_CHECKED } else { BST_UNCHECKED });
                CheckDlgButton(h, theme_id, BST_CHECKED);
                CheckDlgButton(h, ID_NEW_WINDOW, if p.new_window { BST_CHECKED } else { BST_UNCHECKED });
                SetDlgItemTextW(h, ID_VERSION, w(concat!("rustimgview v", env!("CARGO_PKG_VERSION"))).as_ptr());
            }
            1
        }
        WM_COMMAND => {
            match (wp & 0xFFFF) as i32 {
                1 => {
                    // SAFETY: h는 이 대화상자
                    let p = unsafe {
                        let on = |id| IsDlgButtonChecked(h, id) == BST_CHECKED;
                        Prefs {
                            wheel_zoom: on(ID_WHEEL_ZOOM),
                            reset_zoom: on(ID_RESET_ZOOM),
                            theme: if on(ID_THEME_LIGHT) {
                                1
                            } else if on(ID_THEME_DARK) {
                                2
                            } else {
                                0
                            },
                            new_window: on(ID_NEW_WINDOW),
                        }
                    };
                    apply(h);
                    // SAFETY: 모달 대화상자 종료
                    unsafe { EndDialog(h, 1 + p.pack()) };
                }
                2 => unsafe {
                    EndDialog(h, 0);
                },
                ID_ALL => set_all(&|_| true),
                ID_NONE => set_all(&|_| false),
                ID_REPO => unsafe {
                    ShellExecuteW(h, w("open").as_ptr(), w(REPO_URL).as_ptr(), null(), null(), SW_SHOWNORMAL);
                },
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
            unregister(ext, &format!("lustimgview.{ext}"));
            if on {
                register(ext, label, i + 2, &exe);
            } else if was {
                unregister(ext, &progid(ext));
            }
        }
        added |= on && !was;
    }
    // SAFETY: 탐색기에 연결 변경 알림
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, null(), null()) };
    if added {
        let text = w("파일 형식을 연결했습니다.\n\n\
            Windows에 다른 앱이 기본으로 지정돼 있으면, 해당 파일을 처음 열 때 앱을 고르라는 창이 뜨거나 \
            '기본 앱 설정'에서 rustimgview로 바꿔야 합니다.\n\n\
            exe 파일을 다른 곳으로 옮기면 환경설정에서 다시 '적용'을 눌러 주세요.");
        // SAFETY: 단순 메시지 상자
        unsafe { MessageBoxW(h, text.as_ptr(), w("rustimgview").as_ptr(), MB_OK | MB_ICONINFORMATION) };
    }
}
