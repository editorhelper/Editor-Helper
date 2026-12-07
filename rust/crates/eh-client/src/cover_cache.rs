//! Bounded encoded-image cache. Call from workers, never the UI thread.
//! Keys include the complete source URL; URL/query values are never logged or stored.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{Mutex, Semaphore};

pub const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_CACHE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_CACHE_FILES: usize = 512;

#[derive(Default, Serialize, Deserialize)]
struct Metadata {
    checked: u64,
    etag: Option<String>,
    modified: Option<String>,
    digest: String,
}

pub struct CachedCover {
    pub bytes: Vec<u8>,
    pub stale: bool,
}

pub struct CoverCache {
    root: PathBuf,
    http: reqwest::Client,
    slots: Semaphore,
    keys: Mutex<std::collections::HashMap<String, std::sync::Weak<Mutex<()>>>>,
    ttl: Duration,
}

impl CoverCache {
    pub fn new(root: PathBuf) -> Arc<Self> {
        Self::with_ttl(root, Duration::from_secs(15 * 60))
    }

    pub fn with_ttl(root: PathBuf, ttl: Duration) -> Arc<Self> {
        Arc::new(Self {
            root,
            ttl,
            slots: Semaphore::new(4),
            keys: Mutex::new(Default::default()),
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(15))
                .redirect(reqwest::redirect::Policy::limited(3))
                .build()
                .expect("cover http"),
        })
    }

    fn paths(&self, url: &str) -> (PathBuf, PathBuf) {
        let key = hex::encode(Sha256::digest(url.as_bytes()));
        (self.root.join(format!("{key}.image")), self.root.join(format!("{key}.json")))
    }

    pub async fn invalidate(&self, url: &str) {
        let (image, meta) = self.paths(url);
        let _ = tokio::fs::remove_file(image).await;
        let _ = tokio::fs::remove_file(meta).await;
    }

    /// Verified cache can be displayed immediately, even when offline/stale.
    pub async fn cached(&self, url: &str) -> Option<CachedCover> {
        let (image, meta) = self.paths(url);
        if tokio::fs::metadata(&meta).await.ok()?.len() > 4096 {
            return None;
        }
        let metadata: Metadata = serde_json::from_slice(&tokio::fs::read(meta).await.ok()?).ok()?;
        if tokio::fs::metadata(&image).await.ok()?.len() > MAX_IMAGE_BYTES as u64 {
            return None;
        }
        let bytes = tokio::fs::read(image).await.ok()?;
        if hex::encode(Sha256::digest(&bytes)) != metadata.digest {
            return None;
        }
        let time = now();
        Some(CachedCover { bytes, stale: time < metadata.checked || time.saturating_sub(metadata.checked) >= self.ttl.as_secs() })
    }

    /// Приватная обложка: авторизованный запрос без сохранения на диск.
    pub async fn load_private(&self, url: &str, session: &crate::session::SessionService) -> Result<Vec<u8>, String> {
        if !crate::session::is_secure_url(url)
            || !crate::session::same_origin(url, session.base_url())
            || !session.is_authenticated()
            || !session.current_user().is_some_and(|u| u.is_owner())
        {
            return Err("private cover requires Owner".into());
        }
        let token = session.token();
        let _slot = self.slots.acquire().await.map_err(|_| "cover queue closed")?;
        let mut response = session.authorize(self.http.get(url)).send().await.map_err(|e| e.without_url().to_string())?;
        if !response.status().is_success() {
            return Err(format!("cover HTTP {}", response.status().as_u16()));
        }
        if response.content_length().is_some_and(|n| n > MAX_IMAGE_BYTES as u64) {
            return Err("cover size limit".into());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| e.without_url().to_string())? {
            if bytes.len().saturating_add(chunk.len()) > MAX_IMAGE_BYTES {
                return Err("cover size limit".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        if session.token() != token || !session.is_authenticated() || !session.current_user().is_some_and(|u| u.is_owner()) {
            return Err("private cover account changed".into());
        }
        if bytes.is_empty() {
            return Err("empty cover".into());
        }
        Ok(bytes)
    }

    /// Per-source lock deduplicates concurrent requests. Failed requests don't poison the cache.
    pub async fn load(&self, url: &str) -> Result<Vec<u8>, String> {
        if !crate::session::is_secure_url(url) {
            return Err("unsafe cover URL".into());
        }
        let key = {
            let mut keys = self.keys.lock().await;
            keys.retain(|_, value| value.strong_count() > 0);
            match keys.get(url).and_then(std::sync::Weak::upgrade) {
                Some(key) => key,
                None => {
                    let key = Arc::new(Mutex::new(()));
                    keys.insert(url.into(), Arc::downgrade(&key));
                    key
                }
            }
        };
        let key_guard = key.lock_owned().await;
        if let Some(cached) = self.cached(url).await.filter(|c| !c.stale) {
            return Ok(cached.bytes);
        }
        let _slot = self.slots.acquire().await.map_err(|_| "cover queue closed")?;
        let (image_path, meta_path) = self.paths(url);
        let previous = if tokio::fs::metadata(&meta_path).await.is_ok_and(|m| m.len() <= 4096) {
            tokio::fs::read(&meta_path).await.ok().and_then(|b| serde_json::from_slice::<Metadata>(&b).ok())
        } else {
            None
        };
        let mut request = self.http.get(url);
        if let Some(meta) = &previous {
            if let Some(etag) = &meta.etag {
                request = request.header(reqwest::header::IF_NONE_MATCH, etag);
            }
            if let Some(modified) = &meta.modified {
                request = request.header(reqwest::header::IF_MODIFIED_SINCE, modified);
            }
        }
        let mut response = request.send().await.map_err(|e| e.without_url().to_string())?;
        if response.status() == reqwest::StatusCode::NOT_MODIFIED {
            if let (Some(cached), Some(mut meta)) = (self.cached(url).await, previous) {
                meta.checked = now();
                self.save_meta(&meta_path, &meta, key_guard).await;
                return Ok(cached.bytes);
            }
            // A corrupt/missing cached body cannot be validated by 304.
            response = self.http.get(url).send().await.map_err(|e| e.without_url().to_string())?;
        }
        if !response.status().is_success() {
            return Err(format!("cover HTTP {}", response.status().as_u16()));
        }
        if response.content_length().is_some_and(|n| n > MAX_IMAGE_BYTES as u64) {
            return Err("cover size limit".into());
        }
        let header = |name| response.headers().get(name).and_then(|v| v.to_str().ok()).filter(|s| s.len() <= 1024).map(str::to_owned);
        let mut meta =
            Metadata { checked: now(), etag: header(reqwest::header::ETAG), modified: header(reqwest::header::LAST_MODIFIED), digest: String::new() };
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| e.without_url().to_string())? {
            if bytes.len().saturating_add(chunk.len()) > MAX_IMAGE_BYTES {
                return Err("cover size limit".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        if bytes.is_empty() {
            return Err("empty cover".into());
        }
        meta.digest = hex::encode(Sha256::digest(&bytes));
        // Cache failure never prevents displaying a successfully fetched image.
        let root = self.root.clone();
        // Complete an atomic cache transaction even if a tab switch cancels its awaiting future.
        tokio::task::spawn_blocking(move || {
            let _key = key_guard;
            if std::fs::create_dir_all(&root).is_ok() {
                if atomic_owned(&image_path, &bytes).is_ok() {
                    if let Ok(metadata) = serde_json::to_vec(&meta) {
                        let _ = atomic_owned(&meta_path, &metadata);
                    }
                }
                prune(&root);
            }
            bytes
        })
        .await
        .map_err(|_| "cover cache worker stopped".into())
    }

    async fn save_meta(&self, path: &Path, meta: &Metadata, key: tokio::sync::OwnedMutexGuard<()>) {
        if let Ok(bytes) = serde_json::to_vec(meta) {
            let path = path.to_path_buf();
            let _ = tokio::task::spawn_blocking(move || {
                let _key = key;
                atomic_owned(&path, &bytes)
            })
            .await;
        }
    }
}

fn atomic_owned(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let temp = Temp(path.with_extension(format!("{}.tmp", rand::random::<u64>())));
    std::fs::write(&temp.0, bytes)?;
    std::fs::rename(&temp.0, path)
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

fn prune(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    let mut files: Vec<_> = entries
        .filter_map(Result::ok)
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            name.len() > 65 && name.as_bytes()[..64].iter().all(u8::is_ascii_hexdigit) && e.path().extension().is_some_and(|s| s == "image" || s == "tmp")
        })
        .filter_map(|e| e.metadata().ok().map(|m| (e.path(), m.len(), m.modified().unwrap_or(UNIX_EPOCH))))
        .collect();
    let mut bytes: u64 = files.iter().map(|(_, n, _)| n).sum();
    let mut count = files.len();
    files.sort_by_key(|(_, _, modified)| *modified);
    for (path, size, _) in files {
        if count <= MAX_CACHE_FILES && bytes <= MAX_CACHE_BYTES {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            if path.extension().is_some_and(|e| e == "image") {
                let _ = std::fs::remove_file(path.with_extension("json"));
            }
            bytes = bytes.saturating_sub(size);
            count -= 1;
        }
    }
}
