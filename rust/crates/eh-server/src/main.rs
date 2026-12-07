//! Точка входа сервера Editor Helper.

use std::net::SocketAddr;
use std::time::Duration;

use eh_server::config::ServerConfig;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_target(false)
        .compact()
        .init();

    let config = ServerConfig::load();
    // Опасные режимы разработки не должны доехать до боевого сервера
    let problems = config.security_problems();
    if !problems.is_empty() {
        anyhow::bail!("Небезопасная конфигурация сервера, запуск остановлен:\n - {}", problems.join("\n - "));
    }
    if config.owner_telegram_id.is_none() {
        tracing::warn!("EDITORHELPER_OWNER_TELEGRAM_ID не задан: владельца нет, админка недоступна.");
    }
    restrict_data_permissions(&config.data_dir);

    let state = eh_server::build_state(config.clone(), None).await?;
    let privacy = state.identity.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(3600));
        loop {
            interval.tick().await;
            if let Err(e) = privacy.run(|s| s.prune_ip_history()).await {
                tracing::warn!("IP history retention: {e}");
            }
        }
    });
    eh_server::storage::seeder::seed(&state.catalog, &config.content_root.join("Data")).await?;

    tracing::info!("Editor Helper server: http://{}:{}", config.listen_address, config.port);
    tracing::info!("Данные: {}", config.data_dir.display());
    if let Some(note) = &config.data_dir_note {
        tracing::warn!("{note}");
    }
    if config.listens_publicly() && !config.public_base_url.as_deref().unwrap_or("").to_lowercase().starts_with("https://") {
        tracing::warn!("Сервер слушает не только localhost, а EDITORHELPER_PUBLIC_URL не https://. Клиент Editor Helper работает только по HTTPS: поставьте перед сервером reverse proxy с сертификатом (и задайте EDITORHELPER_BEHIND_PROXY=true).");
    }
    tracing::info!(
        "Telegram: {}",
        if config.telegram_configured() {
            format!("настроен, канал {}", config.telegram_channel.clone().unwrap_or_default())
        } else {
            "не настроен — работают локальные файлы и внешние ссылки".into()
        }
    );
    tracing::info!("Токен админки лежит в {}", config.data_dir.join("admin-token.txt").display());

    // Владелец из конфигурации — сразу после старта, в фоне
    if let Some(owner) = config.owner_telegram_id {
        let identity = state.identity.clone();
        tokio::spawn(async move {
            if let Err(e) = identity.run(move |s| s.ensure_configured_owner(owner)).await {
                tracing::error!("Could not initialize configured Owner: {e}");
            }
        });
    }
    eh_server::api::scheduled::spawn(state.clone(), Duration::from_secs(30));
    let bot = eh_server::telegram::bot::BotService::new_with_downloads(
        state.config.clone(),
        state.identity.clone(),
        state.catalog.clone(),
        state.telegram.clone(),
        state.stable_installer.clone(),
    );
    bot.set_diagnostics(state.diagnostics.clone());
    bot.set_maintenance(state.maintenance.clone());
    let autoimport = state.autoimport.clone();
    bot.on_files_post(std::sync::Arc::new(move || autoimport.wake("channel-post")));
    tokio::spawn(bot.run());
    eh_server::autoimport::spawn(state.clone());

    let router = eh_server::app::build_router(state);
    let address: SocketAddr = format!("{}:{}", config.listen_address, config.port).parse()?;
    let listener = tokio::net::TcpListener::bind(address).await?;
    axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(async {
            // systemctl stop шлёт SIGTERM: раньше его ловил только Ctrl+C, и плановая
            // остановка обрывала запросы на полпути; теперь текущие запросы дорабатывают
            #[cfg(unix)]
            {
                let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM handler");
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {},
                    _ = term.recv() => {},
                }
            }
            #[cfg(not(unix))]
            let _ = tokio::signal::ctrl_c().await;
            tracing::info!("Остановка сервера: дорабатывают текущие запросы");
        })
        .await?;
    Ok(())
}

/// Данные сервера (секреты, база пользователей, токены) доступны только владельцу процесса.
fn restrict_data_permissions(dir: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::create_dir_all(dir);
        if let Err(e) = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)) {
            tracing::warn!("Не удалось ограничить права на папку данных: {e}");
        }
        for name in ["secrets.json", "admin-token.txt", "identity.db", "identity.db-wal", "identity.db-shm", "mtproto.session", "update-policy-key.pem"] {
            let p = dir.join(name);
            if p.exists() {
                let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
            }
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
}
