//! Каталог: с сервера (с офлайн-копией) или из локального файла (перенос
//! RemoteCatalogProvider.cs и LocalCatalogProvider.cs). Офлайн-копия лежит там же и
//! называется так же, как у C#-клиента: `catalog-cache-<sha256(адрес)[..12]>.json`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::lang::t;
use crate::model::{CatalogResponse, Resource};
use crate::session::SessionService;
use crate::tf;

fn no_connection() -> &'static str {
    t(
        "Не удалось подключиться к серверу. Проверьте адрес сервера и подключение к интернету.",
        "Could not connect to the server. Check the address and your connection.",
    )
}

fn timed_out() -> &'static str {
    t("Сервер не ответил вовремя. Возможно, он временно недоступен.", "The server did not respond in time. It may be unavailable.")
}

fn account_changed() -> CatalogError {
    CatalogError::new(t("Активный аккаунт сменился. Обновите каталог.", "The active account changed. Reload the catalog."), Some(409))
}

#[derive(Debug, Clone, thiserror::Error)]
#[error("{message}")]
pub struct CatalogError {
    pub message: String,
    /// HTTP-код, если запрос дошёл до сервера.
    pub status: Option<u16>,
}

impl CatalogError {
    fn new(message: impl Into<String>, status: Option<u16>) -> Self {
        CatalogError { message: message.into(), status }
    }
    /// Нет ответа или сбой сервера: только тогда можно показать офлайн-копию.
    fn is_connectivity(&self) -> bool {
        matches!(self.status, None | Some(0)) || self.status.is_some_and(|s| s >= 500)
    }
}

fn validate(catalog: &CatalogResponse, source: &str) -> Result<(), CatalogError> {
    let invalid: Vec<&Resource> =
        catalog.resources.iter().filter(|r| r.id.trim().is_empty() || r.title.trim().is_empty() || r.application.trim().is_empty()).collect();
    if invalid.is_empty() {
        return Ok(());
    }
    let examples: Vec<String> = invalid.iter().take(3).map(|r| format!("\"{}\" (Id={})", r.title, r.id)).collect();
    Err(CatalogError::new(
        tf!(
            "{}: некорректных записей — {}. У каждого ресурса должны быть заполнены Id, Title и Application. Примеры: {}",
            "{}: {} invalid resource entries. Each resource must have non-empty Id, Title, and Application fields. Examples: {}",
            source,
            invalid.len(),
            examples.join(", ")
        ),
        Some(200),
    ))
}

pub struct RemoteCatalog {
    base_url: String,
    session: Arc<SessionService>,
    http: reqwest::Client,
    cache: Mutex<Option<CachedCatalog>>,
    offline: Mutex<bool>,
    cache_dir: PathBuf,
    refresh: tokio::sync::Mutex<()>,
    health: Mutex<Option<(Instant, crate::server_status::ServerHealth)>>,
}

type CatalogScope = (Option<String>, bool);

struct CachedCatalog {
    until: Instant,
    scope: CatalogScope,
    resources: Vec<Resource>,
}

impl RemoteCatalog {
    pub fn new(base_url: &str, session: Arc<SessionService>, cache_dir: PathBuf) -> Result<RemoteCatalog, String> {
        let base = base_url.trim().trim_end_matches('/').to_string();
        if !crate::session::is_secure_url(&base) {
            return Err(format!(
                "Server address \"{base_url}\" is not allowed: it must start with https:// (http works only for localhost). Showing the local catalog."
            ));
        }
        Ok(RemoteCatalog {
            base_url: base,
            session,
            http: reqwest::Client::builder().timeout(Duration::from_secs(20)).build().expect("http"),
            cache: Mutex::new(None),
            offline: Mutex::new(false),
            cache_dir,
            refresh: tokio::sync::Mutex::new(()),
            health: Mutex::new(None),
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn offline_copy_path(&self) -> PathBuf {
        let hash = hex::encode(Sha256::digest(self.base_url.to_lowercase().as_bytes()));
        self.cache_dir.join(format!("catalog-cache-{}.json", &hash[..12]))
    }

    /// Каталог сейчас взят из сохранённой копии, потому что сервер недоступен.
    pub fn is_offline_copy(&self) -> bool {
        *self.offline.lock().unwrap()
    }

    pub fn clear_cache(&self) {
        *self.cache.lock().unwrap() = None;
    }

    /// Копия в памяти ещё свежая: запрос к серверу не нужен.
    pub fn is_fresh(&self) -> bool {
        let scope = self.scope();
        self.cache.lock().unwrap().as_ref().is_some_and(|c| Instant::now() < c.until && c.scope == scope)
    }

    /// Копия в памяти есть (возможно, устаревшая) и её не сбрасывали: после правки
    /// каталога или смены аккаунта старое показывать нельзя.
    pub fn is_cached(&self) -> bool {
        let scope = self.scope();
        self.cache.lock().unwrap().as_ref().is_some_and(|c| c.scope == scope)
    }

    fn scope(&self) -> CatalogScope {
        let token = self.session.token();
        let owner = token.is_some() && !self.session.is_restricted() && self.session.current_user().is_some_and(|u| u.is_owner() && !u.is_blocked);
        (token, owner)
    }

    async fn get_string(&self, relative: &str) -> Result<String, CatalogError> {
        eh_shared::diagnostics::debug("catalog.http", &format!("GET /api/v1/{relative}"));
        let url = format!("{}/api/v1/{relative}", self.base_url);
        let response = self
            .session
            .authorize(self.http.get(url))
            .send()
            .await
            .map_err(|e| CatalogError::new(if e.is_timeout() { timed_out() } else { no_connection() }, None))?;
        let status = response.status().as_u16();
        eh_shared::diagnostics::debug("catalog.http", &format!("Ответ HTTP {status}"));
        if !response.status().is_success() {
            let message = match status {
                401 | 403 => t("Сервер отклонил запрос: нужен вход в аккаунт.", "The server rejected the request: authorization required.").to_string(),
                404 => t("Запрошенный ресурс не найден на сервере.", "The requested resource was not found on the server.").to_string(),
                s if s >= 500 => t("На сервере произошла ошибка. Повторите попытку позже.", "The server returned an error. Try again later.").to_string(),
                s => tf!("Сервер вернул неожиданный ответ (HTTP {s}).", "The server returned an unexpected response (HTTP {s})."),
            };
            return Err(CatalogError::new(message, Some(status)));
        }
        response.text().await.map_err(|_| CatalogError::new(no_connection(), None))
    }

    async fn fetch(&self, owner: bool) -> Result<Vec<Resource>, CatalogError> {
        eh_shared::diagnostics::info("catalog", "Загрузка каталога с сервера");
        let json = self.get_string(if owner { "catalog?includePrivate=true" } else { "catalog" }).await?;
        let catalog: CatalogResponse = crate::json::from_str_ci(&json).map_err(|_| {
            CatalogError::new(
                t("Не удалось разобрать ответ сервера: неверный формат данных.", "The server response could not be parsed: invalid JSON."),
                Some(200),
            )
        })?;
        validate(&catalog, t("Сервер", "Server"))?;
        // Только хороший непустой ответ становится офлайн-копией
        if !catalog.resources.is_empty() {
            let mut public: serde_json::Value = serde_json::from_str(&json).expect("parsed catalog JSON");
            let key = public.as_object().and_then(|m| m.keys().find(|k| k.eq_ignore_ascii_case("resources"))).cloned();
            if let Some(rows) = key.and_then(|key| public.get_mut(&key)).and_then(serde_json::Value::as_array_mut) {
                rows.retain(|row| {
                    !row.as_object().and_then(|m| m.iter().find(|(k, _)| k.eq_ignore_ascii_case("ownerOnly"))).and_then(|(_, v)| v.as_bool()).unwrap_or(false)
                });
            }
            let _ = crate::safe_file::write_atomic(&self.offline_copy_path(), &public.to_string());
        }
        eh_shared::diagnostics::info("catalog", &format!("Каталог загружен: {} карточек", catalog.resources.len()));
        Ok(catalog.resources)
    }

    fn load_offline(&self) -> Option<Vec<Resource>> {
        let mut c: CatalogResponse = crate::safe_file::read_json(&self.offline_copy_path())?;
        c.resources.retain(|r| !r.owner_only);
        (!c.resources.is_empty()).then_some(c.resources)
    }

    /// Каталог с кэшем на 60 секунд; при недоступном сервере — офлайн-копия на 15 секунд.
    pub async fn all(&self) -> Result<Vec<Resource>, CatalogError> {
        let scope = self.scope();
        if let Some(cached) = self.cache.lock().unwrap().as_ref() {
            if Instant::now() < cached.until && cached.scope == scope {
                return Ok(cached.resources.clone());
            }
        }
        let _refresh = self.refresh.lock().await;
        // Another page/startup request may have completed while this caller waited.
        let scope = self.scope();
        if let Some(cached) = self.cache.lock().unwrap().as_ref() {
            if Instant::now() < cached.until && cached.scope == scope {
                return Ok(cached.resources.clone());
            }
        }
        let result = self.fetch(scope.1).await;
        if self.scope() != scope {
            return Err(account_changed());
        }
        match result {
            Ok(list) => {
                *self.cache.lock().unwrap() = Some(CachedCatalog { until: Instant::now() + Duration::from_secs(60), scope, resources: list.clone() });
                *self.offline.lock().unwrap() = false;
                Ok(list)
            }
            Err(e) if e.is_connectivity() => match self.load_offline() {
                Some(list) => {
                    *self.cache.lock().unwrap() = Some(CachedCatalog { until: Instant::now() + Duration::from_secs(15), scope, resources: list.clone() });
                    *self.offline.lock().unwrap() = true;
                    Ok(list)
                }
                None => Err(e),
            },
            Err(e) => Err(e),
        }
    }

    pub async fn by_id(&self, id: &str) -> Result<Option<Resource>, CatalogError> {
        let scope = self.scope();
        let enc = percent_encoding::utf8_percent_encode(id, percent_encoding::NON_ALPHANUMERIC).to_string();
        let result = self.get_string(&format!("resources/{enc}")).await;
        if self.scope() != scope {
            return Err(account_changed());
        }
        match result {
            Ok(json) => Ok(crate::json::from_str_ci(&json).ok()),
            Err(e) if e.status == Some(404) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Состояние сервера; свежий ответ (моложе `max_age`) берётся из памяти.
    pub async fn health(&self, max_age: Duration) -> crate::server_status::ServerHealth {
        if let Some((at, h)) = self.health.lock().unwrap().clone() {
            // о проблеме спрашиваем чаще: плашка уходит вскоре после окончания работ
            let max_age = if h == crate::server_status::ServerHealth::Online { max_age } else { max_age.min(Duration::from_secs(15)) };
            if at.elapsed() < max_age {
                return h;
            }
        }
        let h = crate::server_status::check(&self.http, &self.base_url, crate::server_status::INTERNET_PROBES).await;
        *self.health.lock().unwrap() = Some((Instant::now(), h.clone()));
        h
    }

    pub async fn is_available(&self) -> bool {
        self.get_string("catalog").await.is_ok()
    }
}

/// Локальный каталог рядом с exe (демо и офлайн-режим разработки).
pub struct LocalCatalog {
    path: PathBuf,
    cache: Mutex<Option<Vec<Resource>>>,
}

impl LocalCatalog {
    pub fn new(path: PathBuf) -> LocalCatalog {
        LocalCatalog { path, cache: Mutex::new(None) }
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    pub fn all(&self) -> Result<Vec<Resource>, CatalogError> {
        eh_shared::diagnostics::debug("catalog", "Чтение локального каталога");
        if let Some(c) = self.cache.lock().unwrap().as_ref() {
            return Ok(c.clone());
        }
        let text = std::fs::read_to_string(&self.path).map_err(|_| {
            CatalogError::new(
                tf!(
                    "Файл каталога не найден:\n{}\n\nПроверьте, что папка Data лежит рядом с EditorHelper.exe.",
                    "Catalog file not found:\n{}\n\nMake sure the Data folder is next to EditorHelper.exe.",
                    self.path.display()
                ),
                None,
            )
        })?;
        let catalog: CatalogResponse = crate::json::from_str_ci(text.trim_start_matches('\u{feff}'))
            .map_err(|e| CatalogError::new(tf!("Не удалось разобрать каталог.\n\n{e}", "The catalog could not be parsed.\n\n{e}"), None))?;
        validate(&catalog, t("Каталог", "Catalog"))?;
        *self.cache.lock().unwrap() = Some(catalog.resources.clone());
        Ok(catalog.resources)
    }
}

/// Источник каталога по настройкам.
pub enum Catalog {
    Remote(RemoteCatalog),
    Local(LocalCatalog),
}

impl Catalog {
    /// Previously downloaded public metadata only; callers still perform the normal request.
    /// Never used as authorization for downloads/installation or account state.
    pub async fn cached_preview(&self) -> Option<Vec<Resource>> {
        let Catalog::Remote(remote) = self else { return None };
        let path = remote.offline_copy_path();
        tokio::task::spawn_blocking(move || {
            let mut catalog: CatalogResponse = crate::safe_file::read_json(&path)?;
            catalog.resources.retain(|r| !r.owner_only);
            validate(&catalog, t("Сохранённый каталог", "Cached catalog")).ok()?;
            (!catalog.resources.is_empty()).then_some(catalog.resources)
        })
        .await
        .ok()
        .flatten()
    }
    pub async fn all(&self) -> Result<Vec<Resource>, CatalogError> {
        match self {
            Catalog::Remote(r) => r.all().await,
            Catalog::Local(l) => l.all(),
        }
    }
    pub fn is_remote(&self) -> bool {
        matches!(self, Catalog::Remote(_))
    }
    /// Локальный каталог — сервера нет, значит и проблем с ним нет.
    pub async fn health(&self, max_age: Duration) -> crate::server_status::ServerHealth {
        match self {
            Catalog::Remote(r) => r.health(max_age).await,
            Catalog::Local(_) => crate::server_status::ServerHealth::Online,
        }
    }
    pub fn is_offline_copy(&self) -> bool {
        matches!(self, Catalog::Remote(r) if r.is_offline_copy())
    }
    pub fn is_fresh(&self) -> bool {
        match self {
            Catalog::Remote(r) => r.is_fresh(),
            Catalog::Local(l) => l.cache.lock().unwrap().is_some(),
        }
    }
    pub fn is_cached(&self) -> bool {
        match self {
            Catalog::Remote(r) => r.is_cached(),
            Catalog::Local(l) => l.cache.lock().unwrap().is_some(),
        }
    }
    pub fn clear_cache(&self) {
        match self {
            Catalog::Remote(r) => r.clear_cache(),
            Catalog::Local(l) => *l.cache.lock().unwrap() = None,
        }
    }
}

/// Источник по настройкам. Небезопасный адрес сервера — локальный каталог и предупреждение.
pub fn from_settings(settings: &crate::settings::AppSettings, session: Arc<SessionService>) -> (Catalog, Option<String>) {
    if settings.is_remote() {
        match RemoteCatalog::new(&settings.api_base_url, session, crate::paths::user_data()) {
            Ok(r) => return (Catalog::Remote(r), None),
            Err(warning) => return (Catalog::Local(LocalCatalog::new(crate::paths::catalog_file())), Some(warning)),
        }
    }
    (Catalog::Local(LocalCatalog::new(crate::paths::catalog_file())), None)
}
