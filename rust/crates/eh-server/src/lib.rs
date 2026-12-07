//! Сервер Editor Helper на Rust. Публичный API, формат данных (`catalog.json`,
//! `discovered.json`, `identity.db`) и имена настроек совпадают с C#-сервером, поэтому
//! новый сервер ставится на место старого без миграции данных, а откат возможен в любой момент.

// Ошибки обработчиков — готовые HTTP-ответы axum, их размер здесь не важен; кортежи строк
// SQLite читаются как есть, в отдельные типы их выносить незачем
#![allow(clippy::result_large_err, clippy::type_complexity)]

pub mod api;
pub mod app;
pub mod auth;
pub mod autoimport;
pub mod config;
pub mod diagnostics;
pub mod json_ci;
pub mod l10n;
pub mod maintenance;
pub mod sources;
pub mod storage;
pub mod telegram;
pub mod time;

use std::sync::Arc;

use anyhow::Result;

use crate::app::{AppState, Shared};
use crate::config::ServerConfig;

/// Собирает состояние сервера из конфигурации: базы, источники, Telegram.
pub async fn build_state(config: ServerConfig, posts: Option<Arc<dyn telegram::posts::PostStore>>) -> Result<Shared> {
    if config.trusted_proxies.iter().any(|v| crate::app::IpRule::parse(v).is_err()) {
        anyhow::bail!("Invalid EDITORHELPER_TRUSTED_PROXIES");
    }
    let config = Arc::new(config);
    let identity = auth::identity::IdentityStore::open(&config.data_dir, config.owner_session_hours)?;
    let catalog = Arc::new(storage::CatalogRepository::new(&config.data_dir)?);
    let telegram = Arc::new(telegram::bot_api::BotApi::new(config.telegram_token.as_deref().unwrap_or(""), &config.telegram_api_base));
    let source_bot = config.telegram_configured().then(|| telegram.clone());
    let sources = Arc::new(sources::FileSourceResolver::new(&config.data_dir, config.allow_local_external_urls, source_bot));
    let posts: Arc<dyn telegram::posts::PostStore> = match posts {
        Some(p) => p,
        // Тестовый стенд: посты из локальной папки (в рабочем режиме сервер с этим не стартует)
        None => match config.dev_posts_dir.clone().filter(|_| config.is_development) {
            Some(dir) => telegram::local_posts::LocalPostStore::new_dyn(dir),
            None => telegram::mtproto::MtprotoPostStore::new_dyn(config.clone()),
        },
    };
    // Id пакетов нужны каталогу с первого запроса
    catalog.migrate().await?;
    catalog.ensure_package_ids().await?;
    let localized = catalog.localize().await?;
    if localized > 0 {
        tracing::info!("catalog: english texts added to {localized} cards");
    }
    let autoimport = autoimport::AutoImport::new(&config.data_dir);
    let rollout = api::rollout::Rollout::open(&config.data_dir, config.policy_key_file.as_deref(), config.trust_any_policy_key && config.is_development);
    let stable_installer = telegram::releases::StableInstallerService::new(config.clone());
    let maintenance = Arc::new(maintenance::Maintenance::open(&config.data_dir, config.status_dir.as_deref()));
    Ok(Arc::new(AppState {
        diagnostics: Arc::new(diagnostics::Diagnostics::new(config.telegram_token.is_some() && config.use_polling)),
        config,
        identity,
        catalog,
        sources,
        telegram,
        posts,
        limiter: Default::default(),
        releases: Default::default(),
        http: reqwest::Client::builder().timeout(std::time::Duration::from_secs(600)).build()?,
        autoimport,
        rollout,
        stable_installer,
        maintenance,
    }))
}
