//! Журнал сбоев: logs/crash.log в пользовательских данных, общая ротация 2 MiB × 4.
//! Личных данных в записи нет: токены, ключи и имя пользователя из путей скрываются.

use std::path::PathBuf;

pub fn file_path() -> PathBuf {
    crate::paths::user_data().join("logs").join("crash.log")
}

/// Убирает из текста то, что нельзя хранить в журнале.
pub fn sanitize(text: &str) -> String {
    eh_shared::diagnostics::sanitize(text)
}

pub fn write(source: &str, error: &str) {
    eh_shared::diagnostics::crash(source, error);
}

/// Паники пишутся в журнал, а не пропадают молча.
pub fn install_panic_hook() {
    std::panic::set_hook(Box::new(move |info| {
        let bt = std::backtrace::Backtrace::force_capture();
        write("panic", &format!("{info}\n{bt}"));
        let _ = eh_shared::diagnostics::flush(std::time::Duration::from_secs(2));
    }));
}
