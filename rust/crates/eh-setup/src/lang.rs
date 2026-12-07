//! Язык установщика — тот же, что выбран в приложении. Без сохранённых настроек —
//! русский, как у приложения при первом запуске.

use std::path::PathBuf;

fn settings_file() -> PathBuf {
    std::env::var("EDITORHELPER_USER_DATA")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var("LOCALAPPDATA").unwrap_or_default()).join("EditorHelper"))
        .join("settings.json")
}

/// Английский ли язык записан в настройках приложения; None — язык не указан.
pub fn english_in(settings: &str) -> Option<bool> {
    let json: serde_json::Value = serde_json::from_str(settings.trim_start_matches('\u{feff}')).ok()?;
    let language = json.as_object()?.iter().find(|(k, _)| k.eq_ignore_ascii_case("language"))?.1.as_str()?;
    Some(!language.trim().eq_ignore_ascii_case("ru"))
}

pub fn init() {
    let english = std::fs::read_to_string(settings_file()).ok().and_then(|text| english_in(&text)).unwrap_or(false);
    eh_shared::lang::set_english(english);
}
