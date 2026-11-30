//! Можно ли ставить приложение на эту машину и в эту папку (как `SystemRequirements.cs`).
//! Сообщения читает пользователь: прямо, что не так и что делать.

use std::path::{Component, Path};

/// Windows 10 1607 — минимум, с которым проверялось приложение.
pub const MIN_WINDOWS_BUILD: u32 = 14393;

pub fn os_problems(build: Option<(u32, u32)>) -> Vec<String> {
    let mut out = vec![];
    if cfg!(not(target_pointer_width = "64")) {
        out.push("Editor Helper работает только в 64-разрядной Windows.".into());
    }
    if let Some((build, major)) = build {
        if major < 10 || build < MIN_WINDOWS_BUILD {
            out.push(format!("Нужна Windows 10 (версия 1607 и новее) или Windows 11. Сейчас: сборка {build}."));
        }
    }
    out
}

/// Проблемы папки установки: символы, корень диска, папка Windows, место.
pub fn folder_problems(folder: &str, required_bytes: u64, free_bytes: impl Fn(&Path) -> Option<u64>) -> Vec<String> {
    let mut out = vec![];
    let trimmed = folder.trim();
    if trimmed.is_empty() {
        out.push("Не указана папка установки.".into());
        return out;
    }
    // Двоеточие допустимо только после буквы диска
    let after_drive = trimmed.get(2..).unwrap_or("");
    if trimmed.chars().any(|c| matches!(c, '<' | '>' | '|' | '"' | '?' | '*') || (c as u32) < 32) || after_drive.contains(':') {
        out.push("В пути установки есть недопустимые символы: < > | \" ? * :".into());
        return out;
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        out.push("Укажите полный путь к папке, например C:\\Program Files\\Editor Helper.".into());
        return out;
    }
    let normal_parts = path.components().filter(|c| matches!(c, Component::Normal(_))).count();
    if normal_parts == 0 {
        out.push("Нельзя устанавливать прямо в корень диска. Выберите папку, например «Editor Helper».".into());
    }
    if let Ok(windows) = std::env::var("SystemRoot").or_else(|_| std::env::var("windir")) {
        let w = windows.trim_end_matches('\\').to_lowercase();
        let p = trimmed.trim_end_matches('\\').to_lowercase();
        if !w.is_empty() && (p == w || p.starts_with(&format!("{w}\\"))) {
            out.push("Нельзя устанавливать в системную папку Windows.".into());
        }
    }
    if let Some(free) = free_bytes(path) {
        if free < required_bytes {
            out.push(format!("На диске мало места: нужно ~{} МБ, свободно {} МБ.", required_bytes / 1024 / 1024, free / 1024 / 1024));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_checks() {
        let plenty = |_: &Path| Some(u64::MAX);
        assert!(folder_problems(r"C:\Users\me\AppData\Local\Programs\Editor Helper", 1, plenty).is_empty());
        assert!(folder_problems("", 1, plenty)[0].contains("Не указана"));
        assert!(folder_problems(r"C:\", 1, plenty)[0].contains("корень диска"));
        assert!(folder_problems(r"C:\a|b", 1, plenty)[0].contains("недопустимые"));
        assert!(folder_problems(r"C:\a:b", 1, plenty)[0].contains("недопустимые"));
        assert!(folder_problems(r"relative\dir", 1, plenty)[0].contains("полный путь"));
        let win = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        assert!(folder_problems(&format!(r"{win}\System32\EH"), 1, plenty).iter().any(|p| p.contains("системную папку")));
        let tiny = |_: &Path| Some(10u64 * 1024 * 1024);
        assert!(folder_problems(r"D:\Apps\EH", 100 * 1024 * 1024, tiny)[0].contains("мало места"));
    }

    #[test]
    fn os_checks() {
        assert!(os_problems(Some((22631, 10))).is_empty());
        assert!(!os_problems(Some((10240, 10))).is_empty());
        assert!(!os_problems(Some((9600, 6))).is_empty());
        assert!(os_problems(None).is_empty());
    }
}
