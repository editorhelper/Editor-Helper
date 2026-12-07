//! Можно ли ставить приложение на эту машину и в эту папку (как `SystemRequirements.cs`).
//! Сообщения читает пользователь: прямо, что не так и что делать.

use eh_shared::lang::t;
use eh_shared::tf;
use std::path::{Component, Path};

/// Windows 10 1607 — минимум, с которым проверялось приложение.
pub const MIN_WINDOWS_BUILD: u32 = 14393;

pub fn os_problems(build: Option<(u32, u32)>) -> Vec<String> {
    let mut out = vec![];
    if cfg!(not(target_pointer_width = "64")) {
        out.push(t("Editor Helper работает только в 64-разрядной Windows.", "Editor Helper works only on 64-bit Windows.").into());
    }
    if let Some((build, major)) = build {
        if major < 10 || build < MIN_WINDOWS_BUILD {
            out.push(tf!(
                "Нужна Windows 10 (версия 1607 и новее) или Windows 11. Сейчас: сборка {build}.",
                "Windows 10 (version 1607 or later) or Windows 11 is required. Current build: {build}."
            ));
        }
    }
    out
}

/// Проблемы папки установки: символы, корень диска, папка Windows, место.
pub fn folder_problems(folder: &str, required_bytes: u64, free_bytes: impl Fn(&Path) -> Option<u64>) -> Vec<String> {
    let mut out = vec![];
    let trimmed = folder.trim();
    if trimmed.is_empty() {
        out.push(t("Не указана папка установки.", "The installation folder is not specified.").into());
        return out;
    }
    // Двоеточие допустимо только после буквы диска
    let after_drive = trimmed.get(2..).unwrap_or("");
    if trimmed.chars().any(|c| matches!(c, '<' | '>' | '|' | '"' | '?' | '*') || (c as u32) < 32) || after_drive.contains(':') {
        out.push(t("В пути установки есть недопустимые символы: < > | \" ? * :", "The installation path contains invalid characters: < > | \" ? * :").into());
        return out;
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        out.push(
            t(
                "Укажите полный путь к папке, например C:\\Program Files\\Editor Helper.",
                "Enter the full path to the folder, for example C:\\Program Files\\Editor Helper.",
            )
            .into(),
        );
        return out;
    }
    let normal_parts = path.components().filter(|c| matches!(c, Component::Normal(_))).count();
    if normal_parts == 0 {
        out.push(
            t(
                "Нельзя устанавливать прямо в корень диска. Выберите папку, например «Editor Helper».",
                "Installing directly into the drive root is not allowed. Choose a folder, for example “Editor Helper”.",
            )
            .into(),
        );
    }
    if let Ok(windows) = std::env::var("SystemRoot").or_else(|_| std::env::var("windir")) {
        let w = windows.trim_end_matches('\\').to_lowercase();
        let p = trimmed.trim_end_matches('\\').to_lowercase();
        if !w.is_empty() && (p == w || p.starts_with(&format!("{w}\\"))) {
            out.push(t("Нельзя устанавливать в системную папку Windows.", "Installing into the Windows system folder is not allowed.").into());
        }
    }
    if let Some(free) = free_bytes(path) {
        if free < required_bytes {
            out.push(tf!(
                "На диске мало места: нужно ~{} МБ, свободно {} МБ.",
                "Not enough disk space: about {} MB needed, {} MB free.",
                required_bytes / 1024 / 1024,
                free / 1024 / 1024
            ));
        }
    }
    out
}
