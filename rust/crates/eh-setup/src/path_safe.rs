//! Относительные пути из данных установки (payload, манифест на диске пользователя):
//! без выхода за корень, без диска и без пустых частей (как `PathSafe.cs`).

use std::path::{Path, PathBuf};

/// Единый вид относительного пути: прямые слэши.
pub fn normalize(relative: &str) -> String {
    relative.replace('\\', "/")
}

pub fn is_safe_relative(relative: &str) -> bool {
    if relative.trim().is_empty() || relative.contains(':') || relative.starts_with('/') || relative.starts_with('\\') {
        return false;
    }
    normalize(relative).split('/').all(|p| !p.is_empty() && p != "." && p != "..")
}

/// Полный путь внутри корня, иначе ошибка.
pub fn combine(root: &Path, relative: &str) -> Result<PathBuf, String> {
    if !is_safe_relative(relative) {
        return Err(format!("Недопустимый путь в данных установки: {relative}"));
    }
    let mut full = root.to_path_buf();
    for part in normalize(relative).split('/') {
        full.push(part);
    }
    Ok(full)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_escapes() {
        for bad in ["", " ", "../x", "a/../b", "/abs", "\\abs", "C:/x", "a//b", "./a", "a/."] {
            assert!(!is_safe_relative(bad), "{bad}");
            assert!(combine(Path::new("C:/root"), bad).is_err(), "{bad}");
        }
        for good in ["EditorHelper.exe", "lib/shared.dll", "uninstall\\EditorHelperSetup.exe", "Data/a b.json"] {
            assert!(is_safe_relative(good), "{good}");
        }
        assert_eq!(combine(Path::new("C:/root"), "lib\\x.dll").unwrap(), Path::new("C:/root").join("lib").join("x.dll"));
    }
}
