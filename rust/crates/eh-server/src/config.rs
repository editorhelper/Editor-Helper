//! Настройки сервера. Имена переменных окружения те же, что у C#-сервера, поэтому
//! файл `/opt/editor-helper/.env` на VPS подходит новому серверу без правок.
//! Секреты приходят из окружения; `secrets.json` в папке данных — запасной вариант.

use std::net::IpAddr;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::json_ci;

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub telegram_token: Option<String>,
    pub telegram_api_id: i32,
    pub telegram_api_hash: Option<String>,
    pub telegram_channel: Option<String>,
    pub telegram_channel_url: Option<String>,
    pub telegram_bot_username: Option<String>,
    pub owner_telegram_id: Option<i64>,
    pub telegram_api_base: String,
    pub github_api_base: String,
    pub use_polling: bool,
    pub poll_timeout_seconds: u64,
    pub allow_local_external_urls: bool,
    /// Посты канала из локальной папки (только тестовый стенд, только Development).
    pub dev_posts_dir: Option<PathBuf>,
    pub admin_token: String,
    pub enable_development_login: bool,
    pub allow_legacy_admin_token: bool,
    pub data_dir: PathBuf,
    pub data_dir_note: Option<String>,
    pub public_base_url: Option<String>,
    pub port: u16,
    pub listen_address: String,
    pub stable_repository: String,
    pub beta_repository: String,
    pub beta_repository_token: Option<String>,
    pub enable_rate_limiting: bool,
    pub update_cache_seconds: u64,
    pub admin_allowed_networks: Vec<String>,
    pub owner_session_hours: i64,
    pub owner_requires_device: bool,
    pub step_up_privileged: bool,
    pub behind_proxy: bool,
    pub trusted_proxies: Vec<String>,
    pub rate_limit_per_minute: u32,
    pub auth_rate_limit_per_minute: u32,
    pub update_rate_limit_per_minute: u32,
    pub owner_rate_limit_per_minute: u32,
    /// ASPNETCORE_ENVIRONMENT=Development: разрешены режимы разработки.
    pub is_development: bool,
    /// Папка рядом с исполняемым файлом: демо-каталог (Data) и страница админки (wwwroot).
    pub content_root: PathBuf,
    /// Канал с файлами программ для автоимпорта (TELEGRAM_FILES_CHANNEL_ID); None — канал
    /// определяется по постам, из которых уже заведены карточки.
    pub files_channel: Option<String>,
    /// Автоимпорт включён (EDITORHELPER_AUTOIMPORT, по умолчанию да, если читаются посты).
    pub autoimport: bool,
    /// Как часто проверять канал (минуты).
    pub autoimport_interval_minutes: u64,
    /// Файлы до этого размера проверяются полной загрузкой автоматически (МБ); больше — по кнопке.
    pub autoimport_verify_max_mb: u64,
    /// Сколько всего скачивать за один цикл проверки загрузок (МБ).
    pub autoimport_verify_budget_mb: u64,
    /// Ключ подписи политики обновлений (EDITORHELPER_POLICY_KEY_FILE); None — `update-policy-key.pem` в папке данных.
    pub policy_key_file: Option<PathBuf>,
    /// Тестовый стенд: принимать свой ключ политики, не вшитый в клиент (только Development).
    pub trust_any_policy_key: bool,
    /// Кастомные эмодзи в оформлении бота: auto | on | off.
    pub custom_emoji: String,
    /// Свой набор значков (JSON с ID), если бот не тот, для которого собран встроенный.
    pub emoji_file: Option<PathBuf>,
    /// Ссылка «Скачать Editor Helper» в меню бота (кнопки нет, если не задана).
    pub download_url: Option<String>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        ServerConfig {
            telegram_token: None,
            telegram_api_id: 0,
            telegram_api_hash: None,
            telegram_channel: None,
            telegram_channel_url: None,
            telegram_bot_username: None,
            owner_telegram_id: None,
            telegram_api_base: "https://api.telegram.org".into(),
            github_api_base: "https://api.github.com".into(),
            use_polling: true,
            poll_timeout_seconds: 25,
            allow_local_external_urls: false,
            dev_posts_dir: None,
            admin_token: String::new(),
            enable_development_login: false,
            allow_legacy_admin_token: false,
            data_dir: PathBuf::new(),
            data_dir_note: None,
            public_base_url: None,
            port: 5080,
            listen_address: "127.0.0.1".into(),
            stable_repository: String::new(),
            beta_repository: String::new(),
            beta_repository_token: None,
            enable_rate_limiting: true,
            update_cache_seconds: 120,
            admin_allowed_networks: vec![],
            owner_session_hours: 4,
            owner_requires_device: true,
            step_up_privileged: true,
            behind_proxy: false,
            trusted_proxies: vec!["127.0.0.0/8".into(), "::1/128".into()],
            rate_limit_per_minute: 120,
            auth_rate_limit_per_minute: 20,
            update_rate_limit_per_minute: 30,
            owner_rate_limit_per_minute: 240,
            is_development: false,
            content_root: PathBuf::from("."),
            files_channel: None,
            autoimport: true,
            autoimport_interval_minutes: 10,
            autoimport_verify_max_mb: 4096,
            autoimport_verify_budget_mb: 8192,
            policy_key_file: None,
            trust_any_policy_key: false,
            custom_emoji: "auto".into(),
            emoji_file: None,
            download_url: None,
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct SecretsFile {
    telegram_token: Option<String>,
    telegram_channel: Option<String>,
    telegram_channel_url: Option<String>,
    telegram_bot_username: Option<String>,
    admin_token: Option<String>,
    public_base_url: Option<String>,
    stable_repository: Option<String>,
    beta_repository: Option<String>,
    beta_repository_token: Option<String>,
    port: Option<u16>,
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn env_bool(name: &str) -> Option<bool> {
    env(name).and_then(|v| match v.trim().to_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    })
}

fn env_parse<T: std::str::FromStr>(name: &str) -> Option<T> {
    env(name).and_then(|v| v.trim().parse().ok())
}

/// Секреты из PowerShell или ручного JSON часто приходят с невидимыми пробелами:
/// Telegram отвечает на такой токен 404, будто это неверный метод.
fn clean_secret(value: Option<String>) -> Option<String> {
    value.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

impl ServerConfig {
    pub fn telegram_configured(&self) -> bool {
        self.telegram_token.is_some() && self.telegram_channel.is_some()
    }

    pub fn listens_publicly(&self) -> bool {
        !self.listen_address.parse::<IpAddr>().map(|ip| ip.is_loopback()).unwrap_or(false)
    }

    /// Настройки, с которыми сервер нельзя запускать.
    pub fn security_problems(&self) -> Vec<String> {
        let mut problems = vec![];
        if !self.is_development {
            if self.enable_development_login {
                problems.push("EDITORHELPER_ENABLE_DEV_LOGIN=true: вход без Telegram, только для разработки.".into());
            }
            if self.allow_legacy_admin_token {
                problems.push("EDITORHELPER_ALLOW_LEGACY_ADMIN_TOKEN=true: вход в админку по статичному токену, только для разработки.".into());
            }
            if self.trust_any_policy_key {
                problems.push("EDITORHELPER_TRUST_ANY_POLICY_KEY: ключ политики без проверки, только для тестового стенда.".into());
            }
            if self.dev_posts_dir.is_some() {
                problems.push("EDITORHELPER_DEV_POSTS_DIR: посты из локальной папки, только для тестового стенда.".into());
            }
        } else if self.enable_development_login && self.listens_publicly() {
            problems.push("Вход для разработки включён, а сервер слушает не localhost: любой в сети получил бы сессию.".into());
        }
        problems
    }

    /// Откуда брать данные: 1) EDITORHELPER_DATA_DIR; 2) основная база проекта выше папки
    /// сборки; 3) постоянная папка в профиле пользователя (туда же переносится то, что
    /// осталось рядом с exe — оригинал не удаляется).
    pub fn resolve_data_dir(configured: Option<&str>, base_directory: &Path, local_app_data: Option<&Path>) -> (PathBuf, Option<String>) {
        if let Some(c) = configured.filter(|c| !c.trim().is_empty()) {
            return (absolute(Path::new(c.trim())), None);
        }
        let bin_local = base_directory.join("server-data");
        let mut dir = base_directory.parent();
        for _ in 0..8 {
            let Some(d) = dir else { break };
            for candidate in [d.join("server-data"), d.join("EditorHelper.Server").join("server-data")] {
                if has_server_data(&candidate) {
                    let note = format!("EDITORHELPER_DATA_DIR не задан: использована основная база проекта {}", candidate.display());
                    return (candidate, Some(note));
                }
            }
            dir = d.parent();
        }
        let Some(local) = local_app_data else {
            return (
                bin_local,
                Some("EDITORHELPER_DATA_DIR не задан, профиль пользователя недоступен: данные рядом с exe. Задайте EDITORHELPER_DATA_DIR.".into()),
            );
        };
        let stable = local.join("EditorHelper").join("Server");
        let mut note = format!("EDITORHELPER_DATA_DIR не задан: данные хранятся в {} и переживают пересборку.", stable.display());
        if bin_local.is_dir() && !has_server_data(&stable) && has_server_data(&bin_local) {
            match copy_tree(&bin_local, &stable) {
                Ok(()) => note += &format!(" Данные из {} скопированы (оригинал оставлен).", bin_local.display()),
                Err(e) => note += &format!(" Перенос данных из {} не удался: {e}", bin_local.display()),
            }
        }
        (stable, Some(note))
    }

    /// Окружение главнее файла секретов: значение можно разово переопределить.
    pub fn load() -> ServerConfig {
        let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_else(|| PathBuf::from("."));
        let local = local_app_data();
        let (data_dir, note) = Self::resolve_data_dir(env("EDITORHELPER_DATA_DIR").as_deref(), &exe_dir, local.as_deref());
        let environment = env("ASPNETCORE_ENVIRONMENT").or_else(|| env("DOTNET_ENVIRONMENT")).unwrap_or_default();
        let is_development = environment.eq_ignore_ascii_case("Development");

        let mut c = ServerConfig {
            data_dir: data_dir.clone(),
            data_dir_note: note,
            content_root: exe_dir,
            is_development,
            telegram_token: clean_secret(env("TELEGRAM_BOT_TOKEN")),
            telegram_api_id: env_parse("TELEGRAM_API_ID").unwrap_or(0),
            telegram_api_hash: clean_secret(env("TELEGRAM_API_HASH")),
            telegram_channel: clean_secret(env("TELEGRAM_CHANNEL_ID")),
            telegram_channel_url: clean_secret(env("TELEGRAM_CHANNEL_URL")),
            telegram_bot_username: clean_secret(env("TELEGRAM_BOT_USERNAME")),
            admin_token: env("EDITORHELPER_ADMIN_TOKEN").unwrap_or_default(),
            enable_development_login: env_bool("EDITORHELPER_ENABLE_DEV_LOGIN").unwrap_or(false),
            allow_legacy_admin_token: env_bool("EDITORHELPER_ALLOW_LEGACY_ADMIN_TOKEN").unwrap_or(is_development),
            owner_telegram_id: env_parse("EDITORHELPER_OWNER_TELEGRAM_ID"),
            public_base_url: env("EDITORHELPER_PUBLIC_URL").filter(|v| !v.trim().is_empty()),
            stable_repository: env("EDITORHELPER_STABLE_REPO").unwrap_or_default(),
            beta_repository: env("EDITORHELPER_BETA_REPO").unwrap_or_default(),
            beta_repository_token: env("EDITORHELPER_BETA_REPO_TOKEN").filter(|v| !v.trim().is_empty()),
            dev_posts_dir: env("EDITORHELPER_DEV_POSTS_DIR").filter(|v| !v.trim().is_empty()).map(|v| absolute(Path::new(v.trim()))),
            ..ServerConfig::default()
        };
        if let Some(p) = env_parse("EDITORHELPER_PORT") {
            c.port = p;
        }
        if let Some(l) = env("EDITORHELPER_LISTEN").filter(|v| !v.trim().is_empty()) {
            c.listen_address = l.trim().to_string();
        }
        if let Some(v) = env_bool("EDITORHELPER_RATE_LIMITING") {
            c.enable_rate_limiting = v;
        }
        if let Some(v) = env_parse::<i64>("EDITORHELPER_UPDATE_CACHE_SECONDS").filter(|v| *v >= 0) {
            c.update_cache_seconds = v as u64;
        }
        if let Some(v) = env("EDITORHELPER_ADMIN_ALLOWED_IPS").filter(|v| !v.trim().is_empty()) {
            c.admin_allowed_networks = v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
        }
        if let Some(v) = env_parse::<i64>("EDITORHELPER_OWNER_SESSION_HOURS").filter(|v| (1..=24).contains(v)) {
            c.owner_session_hours = v;
        }
        if let Some(v) = env_bool("EDITORHELPER_OWNER_REQUIRE_DEVICE") {
            c.owner_requires_device = v;
        }
        if let Some(v) = env_bool("EDITORHELPER_STEPUP_PRIVILEGED") {
            c.step_up_privileged = v;
        }
        c.behind_proxy = env_bool("EDITORHELPER_BEHIND_PROXY").unwrap_or(false);
        if let Some(v)=env("EDITORHELPER_TRUSTED_PROXIES") {
            c.trusted_proxies=v.split(',').map(str::trim).filter(|s|!s.is_empty()).map(str::to_string).collect();
        }
        for (name, slot) in [
            ("EDITORHELPER_RATE_LIMIT_PER_MINUTE", &mut c.rate_limit_per_minute),
            ("EDITORHELPER_AUTH_RATE_LIMIT_PER_MINUTE", &mut c.auth_rate_limit_per_minute),
            ("EDITORHELPER_UPDATE_RATE_LIMIT_PER_MINUTE", &mut c.update_rate_limit_per_minute),
            ("EDITORHELPER_OWNER_RATE_LIMIT_PER_MINUTE", &mut c.owner_rate_limit_per_minute),
        ] {
            if let Some(v) = env_parse::<u32>(name).filter(|v| *v > 0) {
                *slot = v;
            }
        }
        if let Some(v) = env_bool("TELEGRAM_USE_POLLING") {
            c.use_polling = v;
        }
        if let Some(v) = env("TELEGRAM_API_BASE").filter(|v| !v.trim().is_empty()) {
            c.telegram_api_base = v;
        }
        if let Some(v) = env("EDITORHELPER_GITHUB_API_BASE").filter(|v| !v.trim().is_empty()) {
            c.github_api_base = v.trim().trim_end_matches('/').to_string();
        }
        if let Some(v) = env_parse("TELEGRAM_POLL_TIMEOUT") {
            c.poll_timeout_seconds = v;
        }
        c.files_channel = clean_secret(env("TELEGRAM_FILES_CHANNEL_ID"));
        c.policy_key_file = env("EDITORHELPER_POLICY_KEY_FILE").filter(|v| !v.trim().is_empty()).map(|v| absolute(Path::new(v.trim())));
        c.trust_any_policy_key = c.is_development && env_bool("EDITORHELPER_TRUST_ANY_POLICY_KEY").unwrap_or(false);
        if let Some(v) = env("TELEGRAM_CUSTOM_EMOJI").filter(|v| !v.trim().is_empty()) {
            c.custom_emoji = v.trim().to_lowercase();
        }
        c.emoji_file = env("TELEGRAM_EMOJI_FILE").filter(|v| !v.trim().is_empty()).map(|v| absolute(Path::new(v.trim())));
        c.download_url = env("EDITORHELPER_DOWNLOAD_URL").map(|v| v.trim().to_string()).filter(|v| v.starts_with("https://"));
        if let Some(v) = env_bool("EDITORHELPER_AUTOIMPORT") {
            c.autoimport = v;
        }
        if let Some(v) = env_parse::<u64>("EDITORHELPER_AUTOIMPORT_INTERVAL_MINUTES").filter(|v| (1..=1440).contains(v)) {
            c.autoimport_interval_minutes = v;
        }
        if let Some(v) = env_parse::<u64>("EDITORHELPER_AUTOIMPORT_VERIFY_MAX_MB") {
            c.autoimport_verify_max_mb = v;
        }
        if let Some(v) = env_parse::<u64>("EDITORHELPER_AUTOIMPORT_VERIFY_BUDGET_MB") {
            c.autoimport_verify_budget_mb = v;
        }

        let secrets_path = data_dir.join("secrets.json");
        if let Ok(text) = std::fs::read_to_string(&secrets_path) {
            // Битый файл секретов не мешает запуску: сервер поднимется без Telegram
            if let Ok(f) = json_ci::from_str_ci::<SecretsFile>(text.trim_start_matches('\u{feff}')) {
                c.telegram_token = c.telegram_token.or(clean_secret(f.telegram_token));
                c.telegram_channel = c.telegram_channel.or(clean_secret(f.telegram_channel));
                c.telegram_channel_url = c.telegram_channel_url.or(clean_secret(f.telegram_channel_url));
                c.telegram_bot_username = c.telegram_bot_username.or(clean_secret(f.telegram_bot_username));
                if c.admin_token.is_empty() {
                    c.admin_token = f.admin_token.unwrap_or_default();
                }
                c.public_base_url = c.public_base_url.or(f.public_base_url);
                if let Some(p) = f.port.filter(|p| *p > 0) {
                    c.port = p;
                }
                if c.stable_repository.trim().is_empty() {
                    c.stable_repository = f.stable_repository.unwrap_or_default();
                }
                if c.beta_repository.trim().is_empty() {
                    c.beta_repository = f.beta_repository.unwrap_or_default();
                }
                c.beta_repository_token = c.beta_repository_token.or(f.beta_repository_token.filter(|v| !v.trim().is_empty()));
            }
        }
        if c.admin_token.trim().is_empty() {
            c.admin_token = load_or_create_admin_token(&data_dir);
        }
        c
    }
}

fn absolute(p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().map(|d| d.join(p)).unwrap_or_else(|_| p.to_path_buf())
    }
}

fn local_app_data() -> Option<PathBuf> {
    if cfg!(windows) {
        env("LOCALAPPDATA").map(PathBuf::from)
    } else {
        // .NET на Linux: LocalApplicationData = $XDG_DATA_HOME или ~/.local/share
        env("XDG_DATA_HOME").map(PathBuf::from).or_else(|| env("HOME").map(|h| PathBuf::from(h).join(".local").join("share")))
    }
}

fn has_server_data(dir: &Path) -> bool {
    dir.join("identity.db").exists() || dir.join("catalog.json").exists()
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let path = entry.path();
        let target = to.join(entry.file_name());
        if path.is_dir() {
            copy_tree(&path, &target)?;
        } else if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("tmp")) && !target.exists() {
            std::fs::copy(&path, &target)?;
        }
    }
    Ok(())
}

/// Файл с секретом: на Linux сразу с правами 600, чтобы он ни мгновения не был
/// доступен другим пользователям системы.
pub fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
        f.write_all(data)
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, data)
    }
}

/// Токен админки генерируется при первом запуске (24 байта в hex), как у C#-сервера.
fn load_or_create_admin_token(data_dir: &Path) -> String {
    let _ = std::fs::create_dir_all(data_dir);
    let path = data_dir.join("admin-token.txt");
    if let Ok(existing) = std::fs::read_to_string(&path) {
        let t = existing.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    let bytes: [u8; 24] = rand::random();
    let token = hex::encode_upper(bytes);
    let _ = write_private(&path, token.as_bytes());
    token
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_dir_prefers_explicit_then_project_then_profile() {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("a").join("b").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let explicit = root.path().join("explicit");
        assert_eq!(ServerConfig::resolve_data_dir(Some(explicit.to_str().unwrap()), &bin, None).0, explicit);

        let project = root.path().join("a").join("server-data");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("identity.db"), b"x").unwrap();
        let (dir, note) = ServerConfig::resolve_data_dir(None, &bin, None);
        assert_eq!(dir, project);
        assert!(note.unwrap().contains("основная база"));

        std::fs::remove_file(project.join("identity.db")).unwrap();
        let profile = root.path().join("profile");
        std::fs::create_dir_all(bin.join("server-data")).unwrap();
        std::fs::write(bin.join("server-data").join("catalog.json"), b"{}").unwrap();
        let (dir, note) = ServerConfig::resolve_data_dir(None, &bin, Some(&profile));
        assert_eq!(dir, profile.join("EditorHelper").join("Server"));
        assert!(dir.join("catalog.json").exists(), "данные рядом с exe перенесены");
        assert!(bin.join("server-data").join("catalog.json").exists(), "оригинал оставлен");
        assert!(note.unwrap().contains("скопированы"));
    }

    #[test]
    fn dev_modes_are_rejected_in_production() {
        let mut c = ServerConfig { enable_development_login: true, ..Default::default() };
        assert_eq!(c.security_problems().len(), 1);
        c.is_development = true;
        assert!(c.security_problems().is_empty());
        c.listen_address = "0.0.0.0".into();
        assert_eq!(c.security_problems().len(), 1);
        // Локальные посты — только на стенде
        let mut c = ServerConfig { dev_posts_dir: Some(PathBuf::from("posts")), ..Default::default() };
        assert!(c.security_problems()[0].contains("EDITORHELPER_DEV_POSTS_DIR"));
        c.is_development = true;
        assert!(c.security_problems().is_empty());
    }

    #[test]
    fn admin_token_is_created_once() {
        let dir = tempfile::tempdir().unwrap();
        let a = load_or_create_admin_token(dir.path());
        assert_eq!(a.len(), 48);
        assert_eq!(load_or_create_admin_token(dir.path()), a);
    }
}
