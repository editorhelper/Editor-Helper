//! Установщик Editor Helper: движок установки с откатом, деинсталлятор, формат
//! дистрибутива. Совместим с C#-установщиком: тот же формат payload и хвоста exe, тот
//! же манифест и ключ реестра — Rust-установщик обновляет C#-установку и наоборот.

pub mod args;
pub mod embedded;
pub mod engine;
pub mod lang;
pub mod manifest;
pub mod online;
pub mod path_safe;
pub mod payload;
pub mod requirements;
pub mod sys;
pub mod uninstall;

/// Журнал запуска установщика: по нему видно, почему он не открылся у человека.
pub fn log(line: &str) {
    eh_shared::diagnostics::init("installer.log");
    eh_shared::diagnostics::info("installer", line);
}
