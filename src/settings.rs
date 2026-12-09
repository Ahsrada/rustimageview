//! 실행 파일과 같은 폴더의 settings.json (포터블: 설정이 exe와 함께 다님)

use std::path::PathBuf;

pub struct Settings {
    pub window_width: f64,
    pub window_height: f64,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { window_width: 1280.0, window_height: 760.0 }
    }
}

fn path() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.with_file_name("settings.json"))
}

impl Settings {
    pub fn load() -> Self {
        let d = Settings::default();
        let Some(s) = path().and_then(|p| std::fs::read_to_string(p).ok()) else { return d };
        let ok = |v: Option<f64>, def: f64| v.filter(|v| (100.0..=20000.0).contains(v)).unwrap_or(def);
        Settings {
            window_width: ok(num(&s, "window_width"), d.window_width),
            window_height: ok(num(&s, "window_height"), d.window_height),
        }
    }

    /// 쓰기 실패(읽기 전용 폴더 등)는 무시: 다음 실행에 기본값을 쓸 뿐
    pub fn save(&self) {
        let json = format!(
            "{{\n  \"window_width\": {},\n  \"window_height\": {}\n}}\n",
            self.window_width.round(),
            self.window_height.round()
        );
        if let Some(p) = path() {
            let _ = std::fs::write(p, json);
        }
    }
}

// shortcut: 숫자 값만 읽는 최소 파서, 문자열/중첩 설정이 생기면 serde_json으로 교체
fn num(s: &str, key: &str) -> Option<f64> {
    let rest = &s[s.find(&format!("\"{key}\""))? + key.len() + 2..];
    let rest = rest.trim_start().strip_prefix(':')?.trim_start();
    let end = rest.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-')).unwrap_or(rest.len());
    rest[..end].parse().ok()
}

#[cfg(test)]
mod tests {
    #[test]
    fn parse() {
        let s = "{\n  \"window_width\": 1600,\n  \"window_height\" :900.5 }";
        assert_eq!(super::num(s, "window_width"), Some(1600.0));
        assert_eq!(super::num(s, "window_height"), Some(900.5));
        assert_eq!(super::num(s, "missing"), None);
        assert_eq!(super::num("{\"window_width\": \"x\"}", "window_width"), None);
    }
}
