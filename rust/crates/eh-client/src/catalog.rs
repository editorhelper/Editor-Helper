//! Каталог: с сервера (с офлайн-копией) или из локального файла (перенос
//! RemoteCatalogProvider.cs и LocalCatalogProvider.cs). Офлайн-копия лежит там же и
//! называется так же, как у C#-клиента: `catalog-cache-<sha256(адрес)[..12]>.json`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::model::{CatalogResponse, Resource};
use crate::session::SessionService;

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
        format!(
            "{source} returned {} invalid resource entries. Each resource must have non-empty Id, Title, and Application fields. Examples: {}",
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
    cache: Mutex<Option<(Instant, Vec<Resource>)>>,
    offline: Mutex<bool>,
    cache_dir: PathBuf,
    refresh: tokio::sync::Mutex<()>,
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

    async fn get_string(&self, relative: &str) -> Result<String, CatalogError> {
        eh_shared::diagnostics::debug("catalog.http", &format!("GET /api/v1/{relative}"));
        let url = format!("{}/api/v1/{relative}", self.base_url);
        let response = self.session.authorize(self.http.get(url)).send().await.map_err(|e| {
            CatalogError::new(
                if e.is_timeout() {
                    "The server did not respond in time. It may be unavailable."
                } else {
                    "Could not connect to the server. Check the address and your connection."
                },
                None,
            )
        })?;
        let status = response.status().as_u16();
        eh_shared::diagnostics::debug("catalog.http", &format!("Ответ HTTP {status}"));
        if !response.status().is_success() {
            let message = match status {
                401 | 403 => "The server rejected the request: authorization required.".to_string(),
                404 => "The requested resource was not found on the server.".to_string(),
                s if s >= 500 => "The server returned an error. Try again later.".to_string(),
                s => format!("The server returned an unexpected response (HTTP {s})."),
            };
            return Err(CatalogError::new(message, Some(status)));
        }
        response.text().await.map_err(|_| CatalogError::new("Could not connect to the server. Check the address and your connection.", None))
    }

    async fn fetch(&self) -> Result<Vec<Resource>, CatalogError> {
        eh_shared::diagnostics::info("catalog", "Загрузка каталога с сервера");
        let json = self.get_string("catalog").await?;
        let catalog: CatalogResponse =
            crate::json::from_str_ci(&json).map_err(|_| CatalogError::new("The server response could not be parsed: invalid JSON.", Some(200)))?;
        validate(&catalog, "Server")?;
        // Только хороший непустой ответ становится офлайн-копией
        if !catalog.resources.is_empty() {
            let _ = crate::safe_file::write_atomic(&self.offline_copy_path(), &json);
        }
        eh_shared::diagnostics::info("catalog", &format!("Каталог загружен: {} карточек", catalog.resources.len()));
        Ok(catalog.resources)
    }

    fn load_offline(&self) -> Option<Vec<Resource>> {
        let c: CatalogResponse = crate::safe_file::read_json(&self.offline_copy_path())?;
        (!c.resources.is_empty()).then_some(c.resources)
    }

    /// Каталог с кэшем на 60 секунд; при недоступном сервере — офлайн-копия на 15 секунд.
    pub async fn all(&self) -> Result<Vec<Resource>, CatalogError> {
        if let Some((until, list)) = self.cache.lock().unwrap().as_ref() {
            if Instant::now() < *until {
                return Ok(list.clone());
            }
        }
        let _refresh = self.refresh.lock().await;
        // Another page/startup request may have completed while this caller waited.
        if let Some((until, list)) = self.cache.lock().unwrap().as_ref() {
            if Instant::now() < *until {
                return Ok(list.clone());
            }
        }
        match self.fetch().await {
            Ok(list) => {
                *self.cache.lock().unwrap() = Some((Instant::now() + Duration::from_secs(60), list.clone()));
                *self.offline.lock().unwrap() = false;
                Ok(list)
            }
            Err(e) if e.is_connectivity() => match self.load_offline() {
                Some(list) => {
                    *self.cache.lock().unwrap() = Some((Instant::now() + Duration::from_secs(15), list.clone()));
                    *self.offline.lock().unwrap() = true;
                    Ok(list)
                }
                None => Err(e),
            },
            Err(e) => Err(e),
        }
    }

    pub async fn by_id(&self, id: &str) -> Result<Option<Resource>, CatalogError> {
        let enc = percent_encoding::utf8_percent_encode(id, percent_encoding::NON_ALPHANUMERIC).to_string();
        match self.get_string(&format!("resources/{enc}")).await {
            Ok(json) => Ok(crate::json::from_str_ci(&json).ok()),
            Err(e) if e.status == Some(404) => Ok(None),
            Err(e) => Err(e),
        }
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
            CatalogError::new(format!("Catalog file not found:\n{}\n\nMake sure the Data folder is next to EditorHelper.exe.", self.path.display()), None)
        })?;
        let catalog: CatalogResponse = crate::json::from_str_ci(text.trim_start_matches('\u{feff}'))
            .map_err(|e| CatalogError::new(format!("The catalog could not be parsed.\n\n{e}"), None))?;
        validate(&catalog, "Catalog")?;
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
            let catalog: CatalogResponse = crate::safe_file::read_json(&path)?;
            validate(&catalog, "Cached catalog").ok()?;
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
    pub fn is_offline_copy(&self) -> bool {
        matches!(self, Catalog::Remote(r) if r.is_offline_copy())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_copy_name_matches_csharp() {
        let s = SessionService::new("https://80.47.238.32", Arc::new(crate::session::MemorySecrets::default()), "x".repeat(20), "pc".into());
        let r = RemoteCatalog::new("https://80.47.238.32/", s, PathBuf::from("C:\\data")).unwrap();
        // Имя файла настоящей копии C#-клиента на этом компьютере: catalog-cache-8d4bdcaf3722.json
        assert_eq!(r.offline_copy_path().file_name().unwrap().to_string_lossy(), "catalog-cache-8d4bdcaf3722.json");
    }

    #[test]
    fn local_catalog_validates() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("c.json");
        std::fs::write(&p, r#"{"resources":[{"id":"a","title":"A","application":"Photoshop","type":"Script"}]}"#).unwrap();
        assert_eq!(LocalCatalog::new(p.clone()).all().unwrap().len(), 1);
        std::fs::write(&p, r#"{"resources":[{"id":"","title":"A","application":"Photoshop"}]}"#).unwrap();
        assert!(LocalCatalog::new(p).all().unwrap_err().message.contains("invalid resource entries"));
    }

    #[tokio::test]
    async fn cached_public_preview_does_not_wait_for_unreachable_network() {
        let dir = tempfile::tempdir().unwrap();
        let session =
            SessionService::new("http://127.0.0.1:1", Arc::new(crate::session::MemorySecrets::default()), "fixture-device-0123456789".into(), "fixture".into());
        let remote = RemoteCatalog::new("http://127.0.0.1:1", session, dir.path().into()).unwrap();
        std::fs::write(remote.offline_copy_path(), r#"{"resources":[{"id":"cached","title":"Cached","application":"After Effects","type":"Script"}]}"#)
            .unwrap();
        let catalog = Catalog::Remote(remote);
        let preview = tokio::time::timeout(Duration::from_millis(500), catalog.cached_preview()).await.unwrap().unwrap();
        assert_eq!(preview[0].id, "cached");
        // Normal path still has its original HTTP authorization/error handling.
        assert_eq!(catalog.all().await.unwrap()[0].id, "cached");
    }
}
