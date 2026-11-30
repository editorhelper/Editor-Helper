//! Настройки приложения в `settings.json` (формат C#-клиента: PascalCase, отступы).

use serde::{Deserialize, Serialize};

/// Адрес сервера по умолчанию задаётся при сборке (EH_DEFAULT_API_BASE_URL), как
/// свойство EhDefaultApiBaseUrl у C#-клиента.
pub const DEFAULT_API_BASE_URL: &str = match option_env!("EH_DEFAULT_API_BASE_URL") {
    Some(v) => v,
    None => "http://127.0.0.1:5080",
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct AppSettings {
    /// "local" или "remote".
    pub catalog_source: String,
    pub api_base_url: String,
    pub telegram_channel_url: String,
    pub require_authentication: bool,
    /// Язык интерфейса: en, ru.
    pub language: String,
    /// Папка для скачанных файлов; None — Загрузки\EditorHelper.
    pub download_folder: Option<String>,
    /// Анимации и живой фон; выключаются для слабых машин.
    pub effects_enabled: bool,
    /// Больше не используется (бета обязательна для аккаунтов с доступом), хранится ради старых файлов.
    pub update_beta_channel: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        AppSettings {
            catalog_source: "remote".into(),
            api_base_url: DEFAULT_API_BASE_URL.into(),
            telegram_channel_url: eh_shared::links::DEFAULT_TELEGRAM_CHANNEL_URL.into(),
            require_authentication: false,
            language: "ru".into(),
            download_folder: None,
            effects_enabled: true,
            update_beta_channel: false,
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Loose {
    catalog_source: Option<String>,
    api_base_url: Option<String>,
    telegram_channel_url: Option<String>,
    require_authentication: Option<bool>,
    language: Option<String>,
    download_folder: Option<String>,
    effects_enabled: Option<bool>,
    update_beta_channel: Option<bool>,
}

impl AppSettings {
    /// Повреждённый файл не мешает запуску и не затирается: берётся резервная копия.
    pub fn load() -> AppSettings {
        Self::load_from(&crate::paths::settings_file())
    }

    pub fn load_from(path: &std::path::Path) -> AppSettings {
        let Some(l) = crate::safe_file::read_json::<Loose>(path) else { return AppSettings::default() };
        let d = AppSettings::default();
        AppSettings {
            catalog_source: l.catalog_source.unwrap_or(d.catalog_source),
            api_base_url: l.api_base_url.unwrap_or(d.api_base_url),
            telegram_channel_url: l.telegram_channel_url.unwrap_or(d.telegram_channel_url),
            require_authentication: l.require_authentication.unwrap_or(d.require_authentication),
            language: l.language.unwrap_or(d.language),
            download_folder: l.download_folder.filter(|f| !f.trim().is_empty()),
            effects_enabled: l.effects_enabled.unwrap_or(d.effects_enabled),
            update_beta_channel: l.update_beta_channel.unwrap_or(false),
        }
    }

    pub fn save(&self) {
        self.save_to(&crate::paths::settings_file());
    }

    pub fn save_to(&self, path: &std::path::Path) {
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = crate::safe_file::write_atomic(path, &text);
        }
    }

    pub fn is_remote(&self) -> bool {
        self.catalog_source.eq_ignore_ascii_case("remote")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_csharp_settings_and_keeps_format() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("settings.json");
        std::fs::write(&p, "\u{feff}{\n  \"CatalogSource\": \"remote\",\n  \"ApiBaseUrl\": \"https://80.47.238.32\",\n  \"Language\": \"ru\",\n  \"DownloadFolder\": null,\n  \"EffectsEnabled\": false\n}").unwrap();
        let s = AppSettings::load_from(&p);
        assert_eq!(s.api_base_url, "https://80.47.238.32");
        assert!(!s.effects_enabled);
        s.save_to(&p);
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains("\"ApiBaseUrl\": \"https://80.47.238.32\""), "{text}");
        assert_eq!(AppSettings::load_from(&p), s);
    }
}
