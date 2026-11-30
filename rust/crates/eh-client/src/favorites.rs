//! Избранное: на сервере для вошедших, в `favorites.json` для локального режима.
//! Учёт скачанных файлов (`downloads.json`) — словарь id → путь, как у C#-клиента.

use crate::lang::t;
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::session::SessionService;

pub struct Favorites {
    ids: Mutex<HashSet<String>>,
    server: Option<(String, Arc<SessionService>)>,
    local_path: PathBuf,
    http: reqwest::Client,
}

impl Favorites {
    pub fn local(path: PathBuf) -> Favorites {
        let ids: Vec<String> = crate::safe_file::read_json(&path).unwrap_or_default();
        Favorites { ids: Mutex::new(ids.into_iter().collect()), server: None, local_path: path, http: reqwest::Client::new() }
    }

    pub fn server(base_url: &str, session: Arc<SessionService>) -> Favorites {
        Favorites {
            ids: Mutex::new(HashSet::new()),
            server: Some((base_url.trim_end_matches('/').to_string(), session)),
            local_path: PathBuf::new(),
            http: reqwest::Client::builder().timeout(Duration::from_secs(15)).build().expect("http"),
        }
    }

    pub fn is_server_backed(&self) -> bool {
        self.server.is_some()
    }

    pub fn contains(&self, id: &str) -> bool {
        self.ids.lock().unwrap().contains(id)
    }

    pub fn all(&self) -> Vec<String> {
        self.ids.lock().unwrap().iter().cloned().collect()
    }

    pub async fn load(&self) -> Result<(), String> {
        let Some((base, session)) = &self.server else { return Ok(()) };
        let r = session
            .authorize(self.http.get(format!("{base}/api/v1/me/favorites")))
            .send()
            .await
            .map_err(|_| t("Избранное недоступно: нет связи с сервером.", "Favorites are unavailable: no connection to the server.").to_string())?;
        if !r.status().is_success() {
            return Err(t("Избранное недоступно: выполните вход заново.", "Favorites are unavailable: sign in again.").into());
        }
        let ids: Vec<String> =
            r.json().await.map_err(|_| t("Избранное недоступно: выполните вход заново.", "Favorites are unavailable: sign in again.").to_string())?;
        *self.ids.lock().unwrap() = ids.into_iter().collect();
        Ok(())
    }

    /// Возвращает новое состояние: true — добавлено.
    pub async fn toggle(&self, id: &str) -> Result<bool, String> {
        let adding = !self.contains(id);
        match &self.server {
            Some((base, session)) => {
                let url = format!("{base}/api/v1/me/favorites/{}", percent_encoding::utf8_percent_encode(id, percent_encoding::NON_ALPHANUMERIC));
                let request = if adding { self.http.put(url) } else { self.http.delete(url) };
                let r = session.authorize(request).send().await.map_err(|_| t("Не удалось сохранить избранное.", "Could not save favorites.").to_string())?;
                if !r.status().is_success() {
                    return Err(t("Не удалось сохранить избранное.", "Could not save favorites.").into());
                }
            }
            None => {
                let mut list: Vec<String> = self.all();
                if adding {
                    list.push(id.to_string());
                } else {
                    list.retain(|x| x != id);
                }
                let _ = crate::safe_file::write_atomic(&self.local_path, &serde_json::to_string_pretty(&list).unwrap_or_default());
            }
        }
        let mut ids = self.ids.lock().unwrap();
        if adding {
            ids.insert(id.to_string());
        } else {
            ids.remove(id);
        }
        Ok(adding)
    }
}

/// Скачанные файлы ресурсов: id → путь к файлу (показываются, пока файл на диске).
pub struct DownloadsIndex {
    path: PathBuf,
    entries: Mutex<BTreeMap<String, String>>,
}

impl DownloadsIndex {
    pub fn open(path: PathBuf) -> DownloadsIndex {
        // Ключи — данные (id ресурсов): разбираем без приведения регистра имён
        let entries = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(t.trim_start_matches('\u{feff}')).ok()).unwrap_or_default();
        DownloadsIndex { path, entries: Mutex::new(entries) }
    }

    pub fn mark(&self, resource_id: &str, file_path: &str) {
        let mut e = self.entries.lock().unwrap();
        e.insert(resource_id.to_string(), file_path.to_string());
        let _ = crate::safe_file::write_atomic(&self.path, &serde_json::to_string_pretty(&*e).unwrap_or_default());
    }

    pub fn file_path(&self, resource_id: &str) -> Option<String> {
        self.entries.lock().unwrap().get(resource_id).filter(|p| std::path::Path::new(p).exists()).cloned()
    }

    pub fn all(&self) -> Vec<(String, String)> {
        self.entries.lock().unwrap().iter().filter(|(_, p)| std::path::Path::new(p).exists()).map(|(k, v)| (k.clone(), v.clone())).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn local_favorites_persist() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("favorites.json");
        let f = Favorites::local(p.clone());
        assert!(f.toggle("a").await.unwrap());
        assert!(f.toggle("b").await.unwrap());
        assert!(!f.toggle("a").await.unwrap());
        let again = Favorites::local(p);
        assert!(again.contains("b") && !again.contains("a"));
    }

    #[test]
    fn downloads_index_keeps_ids_as_is() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("downloads.json");
        let file = dir.path().join("x.zip");
        std::fs::write(&file, b"z").unwrap();
        std::fs::write(&p, format!("{{\"Ae-Motion\": {:?}}}", file.to_string_lossy())).unwrap();
        let idx = DownloadsIndex::open(p);
        assert!(idx.file_path("Ae-Motion").is_some(), "ключ не приводится к camelCase");
        assert!(idx.file_path("missing").is_none());
    }
}
