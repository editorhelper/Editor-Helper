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

#[cfg(test)]
mod tests {
    #[test]
    fn tf_captures_variables() {
        let (name, pc) = ("a.zip", 41.6);
        // Язык по умолчанию — русский; переключать его здесь нельзя: тесты идут параллельно
        assert_eq!(crate::tf!("Архив «{name}» — {pc:.0}%", "Archive “{name}” — {pc:.0}%"), "Архив «a.zip» — 42%");
        assert_eq!(crate::tf!("{} из {}", "{} of {}", 1, 2), "1 из 2");
    }
}
