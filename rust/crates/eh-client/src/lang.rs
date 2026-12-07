//! Язык сообщений ядра, которые показываются пользователю (отчёты, причины отказа).
//! Приложение выставляет его вместе с языком интерфейса, процесс с правами
//! администратора получает его в задании. По умолчанию — русский.

pub use eh_shared::lang::{english, set_english, t};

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
