//! Посты канала из локальной папки — только для тестового стенда. Включается в режиме
//! Development переменной `EDITORHELPER_DEV_POSTS_DIR`; в рабочем режиме сервер с ней не
//! запустится (см. `ServerConfig::security_problems`).
//!
//! Раскладка: `<папка>/<номер поста>/` — файлы поста; `text.txt` — текст поста,
//! `photo.jpg` — картинка поста. Ссылка на пост любая с этим номером: `https://t.me/c/1/<номер>`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bytes::Bytes;
use futures_util::stream::{self, BoxStream, StreamExt};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use super::posts::{safe_name, ChannelMessage, PostContent, PostError, PostStore, TelegramPostLink, MAX_PHOTO_BYTES};
use crate::storage::PackageFile;

const SERVICE_FILES: [&str; 2] = ["text.txt", "photo.jpg"];
const CHUNK: usize = 256 * 1024;

pub struct LocalPostStore {
    root: PathBuf,
}

impl LocalPostStore {
    pub fn new_dyn(root: PathBuf) -> Arc<dyn PostStore> {
        tracing::warn!("Посты канала берутся из локальной папки {} (тестовый стенд)", root.display());
        Arc::new(LocalPostStore { root })
    }

    fn post_dir(&self, message_id: i64) -> PathBuf {
        self.root.join(message_id.to_string())
    }

    /// Файл поста по имени: только простое имя внутри папки поста.
    fn file_path(&self, message_id: i64, name: &str) -> Option<PathBuf> {
        let clean = safe_name(Some(name))?;
        (clean == name).then(|| self.post_dir(message_id).join(clean))
    }
}

fn list(dir: &Path) -> Vec<(String, u64)> {
    let mut out: Vec<(String, u64)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let meta = e.metadata().ok().filter(|m| m.is_file())?;
            let name = e.file_name().to_string_lossy().into_owned();
            (!SERVICE_FILES.iter().any(|s| s.eq_ignore_ascii_case(&name))).then_some((name, meta.len()))
        })
        .collect();
    out.sort();
    out
}

#[async_trait::async_trait]
impl PostStore for LocalPostStore {
    fn is_configured(&self) -> bool {
        true
    }

    async fn read_post(&self, link: &TelegramPostLink) -> Result<Vec<PackageFile>, PostError> {
        let id = link.message_id as i64;
        let dir = self.post_dir(id);
        if !dir.is_dir() {
            return Err(PostError("Пост не найден.".into()));
        }
        Ok(list(&dir)
            .into_iter()
            .enumerate()
            .map(|(i, (name, size))| PackageFile {
                name,
                size_bytes: size as i64,
                message_id: id,
                chat_id: Some(link.chat_key()),
                // Уникален между постами: по документу автоимпорт узнаёт уже заведённые файлы
                document_id: id * 1000 + i as i64,
                sha256: None,
            })
            .collect())
    }

    /// Папки постов как сообщения канала: одна папка — одно сообщение (все её файлы).
    async fn scan(&self, chat_key: &str, from: i32, count: i32) -> Result<Vec<ChannelMessage>, PostError> {
        let mut out = vec![];
        for id in from.max(1)..from.max(1) + count.clamp(1, 200) {
            let dir = self.post_dir(id as i64);
            if !dir.is_dir() {
                continue;
            }
            let link = TelegramPostLink::from_chat_key(Some(chat_key), id).ok_or_else(|| PostError("Неверный ключ канала.".into()))?;
            let files = self.read_post(&link).await.unwrap_or_default();
            let text = tokio::fs::read_to_string(dir.join("text.txt")).await.unwrap_or_default();
            let date = std::fs::metadata(&dir).ok().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
            out.push(ChannelMessage { id, grouped_id: None, date, edit_date: None, text, files, has_photo: dir.join("photo.jpg").is_file() });
        }
        Ok(out)
    }

    async fn photo(&self, _chat_key: &str, message_id: i32) -> Result<Option<Vec<u8>>, PostError> {
        Ok(tokio::fs::read(self.post_dir(message_id as i64).join("photo.jpg")).await.ok().filter(|b| b.len() <= MAX_PHOTO_BYTES))
    }

    async fn read_post_content(&self, link: &TelegramPostLink) -> Result<PostContent, PostError> {
        let files = self.read_post(link).await?;
        let dir = self.post_dir(link.message_id as i64);
        let text = tokio::fs::read_to_string(dir.join("text.txt")).await.unwrap_or_default();
        let photo = match tokio::fs::read(dir.join("photo.jpg")).await {
            Ok(b) if b.len() <= MAX_PHOTO_BYTES => Some(("photo.jpg".to_string(), b)),
            _ => None,
        };
        Ok(PostContent { text, files, photo })
    }

    async fn open(&self, file: &PackageFile, offset: i64, count: i64) -> Result<BoxStream<'static, Result<Bytes, PostError>>, PostError> {
        let path = self.file_path(file.message_id, &file.name).ok_or_else(|| PostError("Недопустимое имя файла.".into()))?;
        let mut f = tokio::fs::File::open(&path).await.map_err(|_| PostError("Файл поста не найден.".into()))?;
        f.seek(std::io::SeekFrom::Start(offset.max(0) as u64)).await.map_err(|e| PostError(e.to_string()))?;
        let reader = f.take(count.max(0) as u64);
        let s = stream::unfold(reader, |mut r| async move {
            let mut buf = vec![0u8; CHUNK];
            match r.read(&mut buf).await {
                Ok(0) => None,
                Ok(n) => {
                    buf.truncate(n);
                    Some((Ok(Bytes::from(buf)), r))
                }
                Err(e) => Some((Err(PostError(e.to_string())), r)),
            }
        });
        Ok(s.boxed())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn serves_posts_from_folder() {
        let root = std::env::temp_dir().join(format!("eh-local-posts-{}", std::process::id()));
        let post = root.join("7");
        std::fs::create_dir_all(&post).unwrap();
        std::fs::write(post.join("text.txt"), "Demo App 1.0").unwrap();
        std::fs::write(post.join("Demo-Setup.exe"), b"0123456789").unwrap();
        let store = LocalPostStore { root: root.clone() };
        let link = TelegramPostLink::parse(Some("https://t.me/c/1/7")).unwrap();
        let c = store.read_post_content(&link).await.unwrap();
        assert_eq!((c.text.as_str(), c.files.len(), c.files[0].size_bytes), ("Demo App 1.0", 1, 10));
        let mut s = store.open(&c.files[0], 3, 4).await.unwrap();
        let mut got = vec![];
        while let Some(b) = s.next().await {
            got.extend_from_slice(&b.unwrap());
        }
        assert_eq!(got, b"3456");
        // Выход за папку поста невозможен
        let mut evil = c.files[0].clone();
        evil.name = "..\\..\\secret.txt".into();
        assert!(store.open(&evil, 0, 1).await.is_err());
        assert!(store.read_post(&TelegramPostLink::parse(Some("https://t.me/c/1/8")).unwrap()).await.is_err());
        let _ = std::fs::remove_dir_all(root);
    }
}
