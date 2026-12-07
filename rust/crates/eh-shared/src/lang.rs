//! Язык текстов, которые видит пользователь. Приложение выставляет его вместе с языком
//! интерфейса; сервер его не трогает и всегда пишет по-русски.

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
