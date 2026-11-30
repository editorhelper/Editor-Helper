//! Хранилище на JSON-файле. Записей сотни, поэтому базы не нужно: файл можно
//! посмотреть глазами и скопировать как бэкап. Запись идёт во временный файл, прежняя
//! версия остаётся рядом как `.bak`, а замена атомарная: внезапное завершение процесса
//! не оставит обрезанный JSON.

use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::Serialize;
use tokio::sync::Mutex;

use crate::json_ci;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("Файл {name} повреждён и отложен как {backup}: {message}")]
    Corrupt { name: String, backup: String, message: String },
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Json(#[from] serde_json::Error),
}

/// Разобранный файл и отметка, по которой он прочитан (время изменения, размер).
struct Cached<T> {
    stamp: (std::time::SystemTime, u64),
    value: T,
}

pub struct JsonFileStore<T> {
    path: PathBuf,
    /// Замок записи: изменения идут по одному (читать — без него)
    gate: Mutex<()>,
    /// Последний прочитанный файл. Запись атомарная (временный файл + rename), поэтому
    /// читатель видит либо старый, либо новый файл целиком, и замок ему не нужен; кэш
    /// сверяется с файлом при каждом чтении, правка файла руками тоже подхватывается.
    cache: std::sync::Mutex<Option<Cached<T>>>,
}

impl<T> JsonFileStore<T>
where
    T: Serialize + DeserializeOwned + Default + Clone + Send + 'static,
{
    pub fn new(path: PathBuf) -> Self {
        JsonFileStore { path, gate: Mutex::new(()), cache: std::sync::Mutex::new(None) }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub async fn load(&self) -> Result<T, StoreError> {
        // Отметка — до чтения: если файл поменяется между ними, в кэш попадёт новое
        // содержимое со старой отметкой, и следующее чтение просто перечитает файл
        let stamp = match tokio::fs::metadata(&self.path).await {
            Ok(m) => m.modified().ok().map(|t| (t, m.len())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
            Err(e) => return Err(e.into()),
        };
        if let (Some(stamp), Some(c)) = (stamp, self.cache.lock().unwrap().as_ref()) {
            if c.stamp == stamp {
                return Ok(c.value.clone());
            }
        }
        let value = self.read_unlocked().await?;
        if let Some(stamp) = stamp {
            *self.cache.lock().unwrap() = Some(Cached { stamp, value: value.clone() });
        }
        Ok(value)
    }

    pub async fn save(&self, data: &T) -> Result<(), StoreError> {
        let _guard = self.gate.lock().await;
        self.write_unlocked(data).await
    }

    /// Читает, меняет и записывает под одним замком: гонок между запросами нет.
    pub async fn update<R>(&self, change: impl FnOnce(&mut T) -> R) -> Result<R, StoreError> {
        let _guard = self.gate.lock().await;
        let mut data = self.read_unlocked().await?;
        let result = change(&mut data);
        self.write_unlocked(&data).await?;
        Ok(result)
    }

    async fn read_unlocked(&self) -> Result<T, StoreError> {
        let text = match tokio::fs::read_to_string(&self.path).await {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
            Err(e) => return Err(e.into()),
        };
        // BOM от Блокнота не повод терять данные
        let text = text.trim_start_matches('\u{feff}');
        if text.trim().is_empty() {
            return Ok(T::default());
        }
        match json_ci::from_str_ci::<T>(text) {
            Ok(v) => Ok(v),
            Err(e) => {
                // Молча затирать повреждённый файл нельзя — иначе потеряются карточки
                let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
                let backup = PathBuf::from(format!("{}.corrupt-{stamp}", self.path.display()));
                let _ = tokio::fs::rename(&self.path, &backup).await;
                Err(StoreError::Corrupt { name: file_name(&self.path), backup: file_name(&backup), message: e.to_string() })
            }
        }
    }

    async fn write_unlocked(&self, data: &T) -> Result<(), StoreError> {
        if let Some(dir) = self.path.parent() {
            tokio::fs::create_dir_all(dir).await?;
        }
        let json = json_ci::to_storage_string(data)?;
        let temp = PathBuf::from(format!("{}.tmp", self.path.display()));
        tokio::fs::write(&temp, json.as_bytes()).await?;
        // Прежняя версия остаётся как .bak: ошибочное удаление или сбой можно откатить
        if tokio::fs::try_exists(&self.path).await.unwrap_or(false) {
            let bak = PathBuf::from(format!("{}.bak", self.path.display()));
            tokio::fs::copy(&self.path, &bak).await?;
        }
        // rename заменяет существующий файл атомарно и на Windows, и на Linux
        tokio::fs::rename(&temp, &self.path).await?;
        *self.cache.lock().unwrap() = None;
        Ok(())
    }
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    #[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Doc {
        #[serde(default)]
        title: String,
    }

    #[tokio::test]
    async fn cache_follows_external_edits_and_own_writes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("doc.json");
        let store = JsonFileStore::<Doc>::new(path.clone());
        assert_eq!(store.load().await.unwrap(), Doc::default(), "файла нет — пусто");
        std::fs::write(&path, r#"{"Title":"aaaa"}"#).unwrap();
        assert_eq!(store.load().await.unwrap().title, "aaaa");
        assert_eq!(store.load().await.unwrap().title, "aaaa", "повтор — из кэша");
        // Правка руками той же длины: отличается время изменения
        std::thread::sleep(std::time::Duration::from_millis(30));
        std::fs::write(&path, r#"{"Title":"bbbb"}"#).unwrap();
        assert_eq!(store.load().await.unwrap().title, "bbbb");
        store.update(|d| d.title = "через хранилище".into()).await.unwrap();
        assert_eq!(store.load().await.unwrap().title, "через хранилище");
        std::fs::remove_file(&path).unwrap();
        assert_eq!(store.load().await.unwrap(), Doc::default(), "файл удалён — пусто, а не старый кэш");
    }
}
