//! 실행 파일과 같은 폴더의 settings.json (포터블: 설정이 exe와 함께 다님)

#[cfg(windows)]
use std::path::PathBuf;

pub struct Settings {
    /// 일반(최대화/전체화면 아닌) 상태의 크기, 논리 픽셀
    pub window_width: f64,
    pub window_height: f64,
    /// 일반 상태의 위치, 물리 픽셀
    pub window_x: Option<i32>,
    pub window_y: Option<i32>,
    pub maximized: bool,
    pub fullscreen: bool,
    /// 마지막 종료 때 그림 영역 크기, 물리 픽셀 (창이 뜨기 전 큰 JPEG 축소 크기 추정용)
    pub view_width: Option<u32>,
    pub view_height: Option<u32>,
    pub show_info: bool,
    pub show_exif: bool,
    /// true: 휠 = 확대/축소, Ctrl+휠 = 이동 / false: 반대
    pub wheel_zoom: bool,
    pub reset_zoom_on_navigation: bool,
    /// 제목줄 테마: 0=시스템(기본), 1=라이트, 2=다크
    pub theme: u8,
    /// 실행 중인 뷰어가 있어도 새 창으로 열기 (false: 기존 창에서 열기)
    pub open_in_new_window: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            window_width: 1280.0,
            window_height: 760.0,
            window_x: None,
            window_y: None,
            maximized: false,
            fullscreen: false,
            view_width: None,
            view_height: None,
            show_info: true,
            show_exif: false,
            wheel_zoom: true,
            reset_zoom_on_navigation: false,
            theme: 0,
            open_in_new_window: false,
        }
    }
}

#[cfg(windows)]
fn path() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.with_file_name("settings.json"))
}

impl Settings {
    #[cfg(windows)]
    pub fn load() -> Self {
        path().and_then(|p| std::fs::read_to_string(p).ok())
            .as_deref().map(Self::from_json).unwrap_or_default()
    }

    fn from_json(s: &str) -> Self {
        let d = Settings::default();
        let size = |v: Option<f64>, def: f64| v.filter(|v| (100.0..=20000.0).contains(v)).unwrap_or(def);
        Settings {
            window_width: size(num(s, "window_width"), d.window_width),
            window_height: size(num(s, "window_height"), d.window_height),
            window_x: num(s, "window_x").map(|v| v as i32),
            window_y: num(s, "window_y").map(|v| v as i32),
            maximized: flag(s, "maximized").unwrap_or(d.maximized),
            fullscreen: flag(s, "fullscreen").unwrap_or(d.fullscreen),
            view_width: num(s, "view_width").filter(|v| (100.0..=20000.0).contains(v)).map(|v| v as u32),
            view_height: num(s, "view_height").filter(|v| (100.0..=20000.0).contains(v)).map(|v| v as u32),
            show_info: flag(s, "show_info").unwrap_or(d.show_info),
            show_exif: flag(s, "show_exif").unwrap_or(d.show_exif),
            wheel_zoom: flag(s, "wheel_zoom").unwrap_or(d.wheel_zoom),
            reset_zoom_on_navigation: flag(s, "reset_zoom_on_navigation").unwrap_or(d.reset_zoom_on_navigation),
            theme: num(s, "theme")
                .filter(|&v| (0.0..=2.0).contains(&v) && v.fract() == 0.0)
                .map(|v| v as u8)
                .unwrap_or(d.theme),
            open_in_new_window: flag(s, "open_in_new_window").unwrap_or(d.open_in_new_window),
        }
    }

    /// 쓰기 실패(읽기 전용 폴더 등)는 무시: 다음 실행에 기본값을 쓸 뿐
    #[cfg(windows)]
    pub fn save(&self) {
        if let Some(p) = path() {
            let _ = std::fs::write(p, self.to_json());
        }
    }

    fn to_json(&self) -> String {
        let pos = match (self.window_x, self.window_y) {
            (Some(x), Some(y)) => format!("  \"window_x\": {x},\n  \"window_y\": {y},\n"),
            _ => String::new(),
        };
        let view = match (self.view_width, self.view_height) {
            (Some(w), Some(h)) => format!("  \"view_width\": {w},\n  \"view_height\": {h},\n"),
            _ => String::new(),
        };
        format!(
            "{{\n  \"window_width\": {},\n  \"window_height\": {},\n{pos}{view}  \"maximized\": {},\n  \"fullscreen\": {},\n  \"show_info\": {},\n  \"show_exif\": {},\n  \"wheel_zoom\": {},\n  \"reset_zoom_on_navigation\": {},\n  \"theme\": {},\n  \"open_in_new_window\": {}\n}}\n",
            self.window_width.round(),
            self.window_height.round(),
            self.maximized,
            self.fullscreen,
            self.show_info,
            self.show_exif,
            self.wheel_zoom,
            self.reset_zoom_on_navigation,
            self.theme.min(2),
            self.open_in_new_window,
        )
    }
}

// shortcut: 숫자/불리언 값만 읽는 최소 파서, 문자열/중첩 설정이 생기면 serde_json으로 교체
fn value<'a>(s: &'a str, key: &str) -> Option<&'a str> {
    let rest = &s[s.find(&format!("\"{key}\""))? + key.len() + 2..];
    Some(rest.trim_start().strip_prefix(':')?.trim_start())
}

fn num(s: &str, key: &str) -> Option<f64> {
    let rest = value(s, key)?;
    let end = rest.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-')).unwrap_or(rest.len());
    rest[..end].parse().ok()
}

fn flag(s: &str, key: &str) -> Option<bool> {
    let rest = value(s, key)?;
    if rest.starts_with("true") {
        Some(true)
    } else if rest.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn exif_defaults_off_and_round_trips() {
        use super::Settings;

        assert!(!Settings::from_json("{}").show_exif);
        let saved = Settings { show_exif: true, ..Settings::default() };
        assert!(Settings::from_json(&saved.to_json()).show_exif);
    }

    #[test]
    fn view_size_round_trips_and_window_size_is_not_mistaken_for_it() {
        use super::Settings;

        assert_eq!(Settings::from_json(r#"{"window_width": 1280}"#).view_width, None);
        let saved = Settings { view_width: Some(2560), view_height: Some(1440), ..Settings::default() };
        let loaded = Settings::from_json(&saved.to_json());
        assert_eq!((loaded.view_width, loaded.view_height), (Some(2560), Some(1440)));
        assert_eq!(loaded.window_width, saved.window_width);
    }

    #[test]
    fn navigation_zoom_defaults_to_keep_and_round_trips() {
        use super::Settings;

        assert!(!Settings::from_json(r#"{"wheel_zoom":false}"#).reset_zoom_on_navigation);
        for reset_zoom_on_navigation in [false, true] {
            let saved = Settings { reset_zoom_on_navigation, wheel_zoom: false, ..Settings::default() };
            let loaded = Settings::from_json(&saved.to_json());
            assert_eq!(loaded.reset_zoom_on_navigation, reset_zoom_on_navigation);
            assert!(!loaded.wheel_zoom);
        }
    }

    #[test]
    fn theme_defaults_to_system_round_trips_and_clamps_invalid() {
        use super::Settings;

        assert_eq!(Settings::from_json("{}").theme, 0);
        for theme in 0..=2 {
            let saved = Settings { theme, ..Settings::default() };
            assert_eq!(Settings::from_json(&saved.to_json()).theme, theme);
        }
        assert_eq!(Settings::from_json(r#"{"theme": 3}"#).theme, 0);
        assert_eq!(Settings::from_json(r#"{"theme": -1}"#).theme, 0);
        assert_eq!(Settings::from_json(r#"{"theme": 1.5}"#).theme, 0);
    }

    #[test]
    fn open_in_new_window_defaults_off_and_round_trips() {
        use super::Settings;

        assert!(!Settings::from_json("{}").open_in_new_window);
        let saved = Settings { open_in_new_window: true, ..Settings::default() };
        assert!(Settings::from_json(&saved.to_json()).open_in_new_window);
    }

    #[test]
    fn parse() {
        let s = "{\n  \"window_width\": 1600,\n  \"window_height\" :900.5, \"window_x\": -1920, \"maximized\": true }";
        assert_eq!(super::num(s, "window_width"), Some(1600.0));
        assert_eq!(super::num(s, "window_height"), Some(900.5));
        assert_eq!(super::num(s, "window_x"), Some(-1920.0));
        assert_eq!(super::num(s, "missing"), None);
        assert_eq!(super::num("{\"window_width\": \"x\"}", "window_width"), None);
        assert_eq!(super::flag(s, "maximized"), Some(true));
        assert_eq!(super::flag("{\"fullscreen\":false}", "fullscreen"), Some(false));
        assert_eq!(super::flag("{\"fullscreen\":1}", "fullscreen"), None);
    }
}
