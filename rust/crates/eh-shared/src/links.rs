//! Официальные публичные контакты. Канал подтверждён конфигурацией сервера.
pub const SUPPORT_URL: &str = "https://t.me/editorhelper_support";
pub const DEFAULT_TELEGRAM_CHANNEL_URL: &str = "https://t.me/editorhelpers";

pub fn is_telegram_url(value: &str) -> bool {
    value.strip_prefix("https://t.me/").is_some_and(|name| name.len() >= 5 && name.len() <= 64 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
}
