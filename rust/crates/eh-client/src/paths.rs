//! Пути к данным приложения (как AppPaths.cs).
//!
//! Program — папка рядом с exe: демонстрационный каталог и обложки, только чтение.
//! UserData — `%LOCALAPPDATA%\EditorHelper`: настройки, избранное, учёт загрузок,
//! сессия, идентификатор устройства. Папка та же, что у C#-клиента, поэтому после
//! перехода на новую версию вход, настройки и загрузки сохраняются.

use std::path::PathBuf;
use std::sync::OnceLock;

static USER_DATA: OnceLock<PathBuf> = OnceLock::new();

/// Папка рядом с исполняемым файлом.
pub fn root() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())).unwrap_or_else(|| PathBuf::from("."))
}

pub fn data_folder() -> PathBuf {
    root().join("Data")
}

pub fn catalog_file() -> PathBuf {
    data_folder().join("Catalog").join("catalog.json")
}

/// Папка изменяемых данных пользователя. EDITORHELPER_USER_DATA переопределяет её
/// (тесты и ручные проверки не трогают настоящие данные).
pub fn user_data() -> PathBuf {
    USER_DATA
        .get_or_init(|| {
            let folder = std::env::var("EDITORHELPER_USER_DATA").ok().filter(|v| !v.trim().is_empty()).map(PathBuf::from).unwrap_or_else(|| {
                let base = std::env::var("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|_| std::env::temp_dir());
                base.join("EditorHelper")
            });
            let _ = std::fs::create_dir_all(&folder);
            folder
        })
        .clone()
}

pub fn settings_file() -> PathBuf {
    user_data().join("settings.json")
}

pub fn favorites_file() -> PathBuf {
    user_data().join("favorites.json")
}

pub fn downloads_index_file() -> PathBuf {
    user_data().join("downloads.json")
}

pub fn installs_root() -> PathBuf {
    user_data().join("installs")
}

pub fn updates_root() -> PathBuf {
    user_data().join("updates")
}

/// Перенос состояния из папки рядом с exe (так хранили переносимые сборки).
/// Копируем, а не перемещаем; существующие файлы не перезаписываются.
pub fn migrate_legacy_state() {
    let root = root();
    let data = data_folder();
    let pairs = [
        (root.join("settings.json"), settings_file()),
        (data.join("favorites.json"), favorites_file()),
        (data.join("downloads.json"), downloads_index_file()),
        (data.join("session.bin"), user_data().join("session.bin")),
        (data.join("device.key"), user_data().join("device.key")),
    ];
    for (source, target) in pairs {
        if !target.exists() && source.exists() {
            let _ = std::fs::copy(source, target);
        }
    }
}
