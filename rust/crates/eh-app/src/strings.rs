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
