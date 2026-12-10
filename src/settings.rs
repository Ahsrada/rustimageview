//! 실행 파일과 같은 폴더의 settings.json (포터블: 설정이 exe와 함께 다님)

use std::path::PathBuf;

pub struct Settings {
    /// 일반(최대화/전체화면 아닌) 상태의 크기, 논리 픽셀
    pub window_width: f64,
    pub window_height: f64,
    /// 일반 상태의 위치, 물리 픽셀 (Wayland는 위치를 알 수 없어 None)
    pub window_x: Option<i32>,
    pub window_y: Option<i32>,
    pub maximized: bool,
    pub fullscreen: bool,
    pub show_info: bool,
    pub show_exif: bool,
    /// true: 휠 = 확대/축소, Ctrl+휠 = 이동 / false: 반대
    pub wheel_zoom: bool,
    pub reset_zoom_on_navigation: bool,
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
            show_info: true,
            show_exif: false,
            wheel_zoom: true,
            reset_zoom_on_navigation: false,
        }
    }
}

fn path() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.with_file_name("settings.json"))
}

impl Settings {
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
            show_info: flag(s, "show_info").unwrap_or(d.show_info),
            show_exif: flag(s, "show_exif").unwrap_or(d.show_exif),
            wheel_zoom: flag(s, "wheel_zoom").unwrap_or(d.wheel_zoom),
            reset_zoom_on_navigation: flag(s, "reset_zoom_on_navigation").unwrap_or(d.reset_zoom_on_navigation),
        }
    }

    /// 쓰기 실패(읽기 전용 폴더 등)는 무시: 다음 실행에 기본값을 쓸 뿐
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
        format!(
            "{{\n  \"window_width\": {},\n  \"window_height\": {},\n{pos}  \"maximized\": {},\n  \"fullscreen\": {},\n  \"show_info\": {},\n  \"show_exif\": {},\n  \"wheel_zoom\": {},\n  \"reset_zoom_on_navigation\": {}\n}}\n",
            self.window_width.round(),
            self.window_height.round(),
            self.maximized,
            self.fullscreen,
            self.show_info,
            self.show_exif,
            self.wheel_zoom,
            self.reset_zoom_on_navigation,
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
