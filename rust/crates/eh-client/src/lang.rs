//! Язык сообщений ядра, которые показываются пользователю (отчёты, причины отказа).
//! Приложение выставляет его вместе с языком интерфейса, процесс с правами
//! администратора получает его в задании. По умолчанию — русский.

use std::sync::atomic::{AtomicBool, Ordering};

static ENGLISH: AtomicBool = AtomicBool::new(false);

pub fn set_english(on: bool) {
    ENGLISH.store(on, Ordering::Relaxed);
}

pub fn english() -> bool {
    ENGLISH.load(Ordering::Relaxed)
}

/// Фраза на текущем языке.
pub fn t(ru: &'static str, en: &'static str) -> &'static str {
    if english() {
        en
    } else {
        ru
    }
}

/// `format!` на текущем языке, аргументы общие: `tf!("Папка {}", "Folder {}", path)`.
#[macro_export]
macro_rules! tf {
    ($ru:literal, $en:literal $(, $arg:expr)* $(,)?) => {
        if $crate::lang::english() {
            format!($en $(, $arg)*)
        } else {
            format!($ru $(, $arg)*)
        }
    };
}
