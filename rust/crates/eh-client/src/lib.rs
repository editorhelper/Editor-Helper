//! Ядро клиента Editor Helper: всё, кроме интерфейса. Форматы файлов данных
//! (`%LOCALAPPDATA%\EditorHelper`) совпадают с C#-клиентом.

pub mod admin;
pub mod cancel;
pub mod card_versions;
pub mod catalog;
pub mod cover_cache;
pub mod crash_log;
pub mod device;
pub mod favorites;
pub mod file_download;
pub mod format;
pub mod install;
pub mod installation;
pub mod json;
pub mod lang;
pub mod model;
pub mod paths;
pub mod platform;
pub mod remote_text;
pub mod requirements;
pub mod rollout;
pub mod safe_file;
pub mod search;
pub mod server_status;
pub mod session;
pub mod settings;
pub mod support;
pub mod updates;

/// Версия приложения (с предрелизным суффиксом).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
