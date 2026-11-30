//! Надёжное хранение файлов пользователя (как SafeFile.cs): запись во временный файл
//! с атомарной заменой и копией `.bak`; повреждённый файл при чтении откладывается как
//! `.corrupt-*`, а данные берутся из `.bak`.

use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    PathBuf::from(format!("{}{suffix}", path.display()))
}

pub fn write_atomic(path: &Path, content: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let temp = with_suffix(path, ".tmp");
    std::fs::write(&temp, content.as_bytes())?;
    if path.exists() {
        // Копия прежней версии до замены: при сбое останется хотя бы она
        let _ = std::fs::copy(path, with_suffix(path, ".bak"));
    }
    std::fs::rename(&temp, path)
}

/// JSON без учёта регистра имён. None — файла нет, он пуст или повреждён вместе с копией.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> Option<T> {
    for candidate in [path.to_path_buf(), with_suffix(path, ".bak")] {
        let Ok(text) = std::fs::read_to_string(&candidate) else { continue };
        let text = text.trim_start_matches('\u{feff}');
        if text.trim().is_empty() {
            continue;
        }
        match crate::json::from_str_ci::<T>(text) {
            Ok(v) => {
                if candidate != path {
                    let _ = std::fs::copy(&candidate, path);
                }
                return Some(v);
            }
            Err(_) => {
                if candidate == path {
                    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
                    let _ = std::fs::rename(path, with_suffix(path, &format!(".corrupt-{stamp}")));
                }
            }
        }
    }
    None
}
