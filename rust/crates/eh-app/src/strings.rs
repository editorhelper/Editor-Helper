//! Локализация (как Ui/Strings.cs): английские ключи, русская таблица в strings_table.rs.
//! Строки в разметке переводит Slint (`@tr` с встроенным .po из той же таблицы).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

include!("strings_table.rs");

static RUSSIAN: AtomicBool = AtomicBool::new(false);

fn table() -> &'static HashMap<&'static str, &'static str> {
    static T: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    T.get_or_init(|| RU.iter().copied().collect())
}

pub fn apply_language(language: &str) {
    let ru = language.eq_ignore_ascii_case("ru");
    RUSSIAN.store(ru, Ordering::SeqCst);
    // Отчёты и причины отказа из ядра (ручное удаление и т. п.) — на том же языке
    eh_client::lang::set_english(!ru);
    let _ =slint::select_bundled_translation(if ru { "ru" } else { "" });
}

pub fn is_russian() -> bool {
    RUSSIAN.load(Ordering::SeqCst)
}

/// Перевод ключа: русская строка при ru, иначе сам ключ.
pub fn l(key: &str) -> String {
    if is_russian() {
        table().get(key).map(|s| s.to_string()).unwrap_or_else(|| key.to_string())
    } else {
        key.to_string()
    }
}

/// Перевод с подстановкой `{0}`, `{1}`, …
pub fn lf(key: &str, args: &[&dyn std::fmt::Display]) -> String {
    let mut text = l(key);
    for (i, a) in args.iter().enumerate() {
        text = text.replace(&format!("{{{i}}}"), &a.to_string());
    }
    text
}

/// Текст ошибки каталога от eh-client (английский ключ) на языке интерфейса. Фраза с
/// кодом HTTP переводится по шаблону, остальные — по таблице.
pub fn catalog_error_text(message: &str) -> String {
    if let Some(code) = message.strip_prefix("The server returned an unexpected response (HTTP ").and_then(|r| r.strip_suffix(").")) {
        return lf("The server returned an unexpected response (HTTP {0}).", &[&code]);
    }
    l(message)
}

/// Русское склонение: 1 версия, 2 версии, 5 версий.
pub fn plural_ru(n: usize, one: &str, few: &str, many: &str) -> String {
    let word = if n % 10 == 1 && n % 100 != 11 {
        one
    } else if (2..=4).contains(&(n % 10)) && !(12..=14).contains(&(n % 100)) {
        few
    } else {
        many
    };
    format!("{n} {word}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translation_and_placeholders() {
        apply_language("ru");
        assert_eq!(l("Settings"), "Настройки");
        assert_eq!(lf("Found: {0} of {1}", &[&2, &5]), "Найдено: 2 из 5");
        assert_eq!(l("no such key"), "no such key");
        apply_language("en");
        assert_eq!(lf("Found: {0} of {1}", &[&2, &5]), "Found: 2 of 5");
        assert_eq!(plural_ru(1, "версия", "версии", "версий"), "1 версия");
        assert_eq!(plural_ru(3, "версия", "версии", "версий"), "3 версии");
        assert_eq!(plural_ru(11, "версия", "версии", "версий"), "11 версий");
        assert_eq!(plural_ru(22, "версия", "версии", "версий"), "22 версии");
    }

    #[test]
    fn catalog_errors_are_translated() {
        // Без смены языка: глобальное переключение мешало бы соседнему тесту.
        // Каждая фиксированная фраза ошибки каталога из eh-client есть в таблице.
        for key in [
            "Could not connect to the server. Check the address and your connection.",
            "The server did not respond in time. It may be unavailable.",
            "The server rejected the request: authorization required.",
            "The requested resource was not found on the server.",
            "The server returned an error. Try again later.",
            "The server response could not be parsed: invalid JSON.",
        ] {
            assert!(table().contains_key(key), "нет перевода: {key}");
        }
        assert!(table().get("The server returned an unexpected response (HTTP {0}).").is_some_and(|v| v.contains("{0}")));
        // Шаблон узнаётся и в английском интерфейсе возвращает исходную фразу
        let english = "The server returned an unexpected response (HTTP 418).";
        assert!(catalog_error_text(english).contains("418"));
    }

    #[test]
    fn table_has_no_duplicate_keys() {
        let mut seen = std::collections::HashSet::new();
        for (k, _) in RU {
            assert!(seen.insert(*k), "ключ повторяется: {k}");
        }
    }
}
