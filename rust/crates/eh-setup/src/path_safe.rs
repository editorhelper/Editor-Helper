//! Относительные пути из данных установки (payload, манифест на диске пользователя):
//! без выхода за корень, без диска и без пустых частей (как `PathSafe.cs`).

use eh_shared::tf;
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
        return Err(tf!("Недопустимый путь в данных установки: {relative}", "Invalid path in the installation data: {relative}"));
    }
    let mut full = root.to_path_buf();
    for part in normalize(relative).split('/') {
        full.push(part);
    }
    Ok(full)
}
