//! Источники файлов карточек: local (файл в папке данных), http (внешняя ссылка),
//! telegram (документ в канале через Bot API, до 20 МБ). Клиент про них не знает и
//! всегда качает через API сервера.

pub mod ssrf;

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::stream::BoxStream;
use futures_util::{StreamExt, TryStreamExt};

use crate::storage::FileSourceRef;
use crate::telegram::bot_api::{BotApi, MAX_BOT_DOWNLOAD_BYTES};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct FileProbe {
    pub available: bool,
    pub file_name: Option<String>,
    pub size_bytes: i64,
    pub error: Option<String>,
}

impl FileProbe {
    fn unavailable(error: impl Into<String>) -> FileProbe {
        FileProbe { available: false, error: Some(error.into()), ..Default::default() }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    /// Telegram не отдал файл (502).
    #[error("{0}")]
    Telegram(String),
    /// Внешний источник недоступен (502).
    #[error("{0}")]
    Http(String),
    /// Файла нет на сервере (404).
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Io(String),
}

pub struct SourceStream {
    pub stream: BoxStream<'static, Result<Bytes, std::io::Error>>,
    pub length: Option<i64>,
}

fn format_size(bytes: i64) -> String {
    let units = ["Б", "КБ", "МБ", "ГБ"];
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < units.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    let text = format!("{size:.1}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    format!("{text} {}", units[unit])
}

pub struct FileSourceResolver {
    local_root: PathBuf,
    allow_local_external_urls: bool,
    http: reqwest::Client,
    telegram: Option<Arc<BotApi>>,
}

impl FileSourceResolver {
    pub fn new(data_dir: &Path, allow_local_external_urls: bool, telegram: Option<Arc<BotApi>>) -> FileSourceResolver {
        let local_root = data_dir.join("files");
        let _ = std::fs::create_dir_all(&local_root);
        let local_root = local_root.canonicalize().unwrap_or(local_root);
        FileSourceResolver {
            local_root,
            allow_local_external_urls,
            // Редиректы обрабатываются вручную: каждый переход проверяется на SSRF
            http: reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(30 * 60)).build().expect("http client"),
            telegram,
        }
    }

    pub fn local_files_root(&self) -> &Path {
        &self.local_root
    }

    pub fn allow_local_external_urls(&self) -> bool {
        self.allow_local_external_urls
    }

    pub fn telegram(&self) -> Option<&Arc<BotApi>> {
        self.telegram.as_ref()
    }

    fn supports(&self, kind: &str) -> bool {
        match kind.to_lowercase().as_str() {
            "local" | "http" => true,
            "telegram" => self.telegram.is_some(),
            _ => false,
        }
    }

    pub fn describe_unsupported(&self, source: &FileSourceRef) -> Option<String> {
        if self.supports(&source.kind) {
            return None;
        }
        Some(if source.kind == "telegram" {
            "Telegram не настроен на сервере — архив недоступен, пока не заданы токен и канал.".into()
        } else {
            format!("Неизвестный источник файла: {}.", source.kind)
        })
    }

    pub fn is_supported(&self, source: &FileSourceRef) -> bool {
        self.supports(&source.kind)
    }

    pub async fn probe(&self, source: &FileSourceRef) -> FileProbe {
        match source.kind.to_lowercase().as_str() {
            "local" => self.probe_local(source),
            "http" => self.probe_http(source).await,
            "telegram" => self.probe_telegram(source).await,
            _ => FileProbe::unavailable("Источник файла не поддерживается."),
        }
    }

    pub async fn open(&self, source: &FileSourceRef) -> Result<SourceStream, SourceError> {
        match source.kind.to_lowercase().as_str() {
            "local" => self.open_local(source).await,
            "http" => self.open_http(source).await,
            "telegram" => self.open_telegram(source).await,
            other => Err(SourceError::NotFound(format!("Неизвестный источник файла: {other}."))),
        }
    }

    // ------------------------------------------------------------ local

    /// Относительный путь строго внутри корня: «../../» за его пределы не уйдёт.
    pub fn resolve_local(&self, local_path: Option<&str>) -> Option<PathBuf> {
        let p = local_path?.trim();
        if p.is_empty() {
            return None;
        }
        let candidate = Path::new(p);
        let joined = if candidate.is_absolute() { candidate.to_path_buf() } else { self.local_root.join(candidate) };
        let normalized = normalize(&joined);
        let root = normalize(&self.local_root);
        let inside = if cfg!(windows) {
            let n = normalized.to_string_lossy().to_lowercase();
            let r = root.to_string_lossy().to_lowercase();
            n.starts_with(&(r.trim_end_matches(['\\', '/']).to_string() + std::path::MAIN_SEPARATOR_STR))
        } else {
            normalized.starts_with(&root) && normalized != root
        };
        inside.then_some(normalized)
    }

    fn probe_local(&self, source: &FileSourceRef) -> FileProbe {
        match self.resolve_local(source.local_path.as_deref()).filter(|p| p.is_file()) {
            None => FileProbe::unavailable("Локальный файл не найден."),
            Some(path) => {
                let size = std::fs::metadata(&path).map(|m| m.len() as i64).unwrap_or(0);
                FileProbe {
                    available: true,
                    file_name: source.file_name.clone().or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned())),
                    size_bytes: size,
                    error: None,
                }
            }
        }
    }

    async fn open_local(&self, source: &FileSourceRef) -> Result<SourceStream, SourceError> {
        let path = self
            .resolve_local(source.local_path.as_deref())
            .filter(|p| p.is_file())
            .ok_or_else(|| SourceError::NotFound("Локальный файл источника не найден.".into()))?;
        let file = tokio::fs::File::open(&path).await.map_err(|e| SourceError::NotFound(e.to_string()))?;
        let length = file.metadata().await.map(|m| m.len() as i64).ok();
        let stream = tokio_util::io::ReaderStream::with_capacity(file, 64 * 1024).boxed();
        Ok(SourceStream { stream, length })
    }

    // ------------------------------------------------------------ http

    async fn check(&self, url: &str) -> Option<String> {
        if self.allow_local_external_urls {
            ssrf::validate_url_syntax_only(Some(url))
        } else {
            ssrf::validate_resolved(url).await
        }
    }

    /// Следует перенаправлениям вручную и проверяет каждый адрес.
    async fn get_following_redirects(&self, url: &str) -> Result<reqwest::Response, SourceError> {
        let mut current = url::Url::parse(url).map_err(|e| SourceError::Http(e.to_string()))?;
        for i in 0..=5 {
            let response = self.http.get(current.clone()).send().await.map_err(|e| SourceError::Http(e.to_string()))?;
            let status = response.status().as_u16();
            let location = response.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok()).map(str::to_string);
            if !matches!(status, 301 | 302 | 303 | 307 | 308) || location.is_none() {
                return Ok(response);
            }
            if i >= 5 {
                return Err(SourceError::Http("Слишком много перенаправлений.".into()));
            }
            let next = current.join(&location.unwrap()).map_err(|e| SourceError::Http(e.to_string()))?;
            if !self.allow_local_external_urls {
                if let Some(e) = ssrf::validate_resolved(next.as_str()).await {
                    return Err(SourceError::Http(format!("Перенаправление отклонено: {e}")));
                }
            }
            current = next;
        }
        Err(SourceError::Http("Слишком много перенаправлений.".into()))
    }

    async fn probe_http(&self, source: &FileSourceRef) -> FileProbe {
        let Some(url) = source.external_url.as_deref().filter(|u| !u.trim().is_empty()) else {
            return FileProbe::unavailable("Пустая ссылка.");
        };
        if let Some(e) = self.check(url).await {
            return FileProbe::unavailable(e);
        }
        // GET, а не HEAD: многие хостинги HEAD не поддерживают. Тело не читаем
        match self.get_following_redirects(url).await {
            Err(e) => FileProbe::unavailable(format!("Не удалось проверить ссылку: {e}")),
            Ok(r) if !r.status().is_success() => FileProbe::unavailable(format!("Источник ответил HTTP {}.", r.status().as_u16())),
            Ok(r) => FileProbe {
                available: true,
                file_name: source.file_name.clone().or_else(|| file_name_from_response(&r, url)),
                size_bytes: r.content_length().map(|l| l as i64).unwrap_or(source.size_bytes),
                error: None,
            },
        }
    }

    async fn open_http(&self, source: &FileSourceRef) -> Result<SourceStream, SourceError> {
        let url = source.external_url.as_deref().filter(|u| !u.trim().is_empty()).ok_or_else(|| SourceError::Http("Пустая ссылка источника.".into()))?;
        if !self.allow_local_external_urls {
            if let Some(e) = ssrf::validate_resolved(url).await {
                return Err(SourceError::Http(e));
            }
        }
        let response = self.get_following_redirects(url).await?;
        let length = response.content_length().map(|l| l as i64);
        let stream = response.bytes_stream().map_err(std::io::Error::other).boxed();
        Ok(SourceStream { stream, length })
    }

    // ------------------------------------------------------------ telegram

    async fn probe_telegram(&self, source: &FileSourceRef) -> FileProbe {
        let Some(bot) = &self.telegram else { return FileProbe::unavailable("Telegram не настроен.") };
        let Some(file_id) = source.telegram_file_id.as_deref().filter(|f| !f.trim().is_empty()) else {
            return FileProbe::unavailable("У источника не указан telegram file_id.");
        };
        match bot.get_file(file_id).await {
            Err(e) => FileProbe::unavailable(e.0),
            Ok(file) => {
                let size = file.file_size.unwrap_or(source.size_bytes);
                if size > MAX_BOT_DOWNLOAD_BYTES {
                    return FileProbe {
                        available: false,
                        file_name: source.file_name.clone(),
                        size_bytes: size,
                        error: Some(format!(
                            "Файл {} больше лимита скачивания ботом (20 МБ). Такой архив можно отдавать только по внешней ссылке.",
                            format_size(size)
                        )),
                    };
                }
                FileProbe { available: true, file_name: source.file_name.clone(), size_bytes: size, error: None }
            }
        }
    }

    async fn open_telegram(&self, source: &FileSourceRef) -> Result<SourceStream, SourceError> {
        let bot = self.telegram.as_ref().ok_or_else(|| SourceError::Telegram("Telegram не настроен.".into()))?;
        let file_id = source
            .telegram_file_id
            .as_deref()
            .filter(|f| !f.trim().is_empty())
            .ok_or_else(|| SourceError::Telegram("У источника не указан telegram file_id.".into()))?;
        let file = bot.get_file(file_id).await.map_err(|e| SourceError::Telegram(e.0))?;
        if file.file_size.unwrap_or(source.size_bytes) > MAX_BOT_DOWNLOAD_BYTES {
            return Err(SourceError::Telegram("Файл больше 20 МБ — Bot API не отдаёт такие целиком. Используйте внешнюю ссылку.".into()));
        }
        let response = bot.open_file(&file).await.map_err(|e| SourceError::Telegram(e.0))?;
        let length = response.content_length().map(|l| l as i64).or(file.file_size);
        // Обрыв посреди потока: ошибка reqwest несёт адрес с токеном бота — без адреса
        let stream = response.bytes_stream().map_err(|e| std::io::Error::other(e.without_url())).boxed();
        Ok(SourceStream { stream, length })
    }
}

fn file_name_from_response(r: &reqwest::Response, url: &str) -> Option<String> {
    if let Some(d) = r.headers().get(reqwest::header::CONTENT_DISPOSITION).and_then(|v| v.to_str().ok()) {
        if let Some(name) = disposition_file_name(d) {
            return Some(name);
        }
    }
    let path = url::Url::parse(url).ok()?.path().to_string();
    let last = path.rsplit('/').next().unwrap_or("");
    if last.trim().is_empty() {
        return None;
    }
    Some(percent_encoding::percent_decode_str(last).decode_utf8_lossy().into_owned())
}

/// filename*=UTF-8''... главнее filename="...".
fn disposition_file_name(header: &str) -> Option<String> {
    let mut plain = None;
    for part in header.split(';').map(str::trim) {
        if let Some(v) = part.strip_prefix("filename*=") {
            let v = v.trim_matches('"');
            let encoded = v.split("''").nth(1).unwrap_or(v);
            return Some(percent_encoding::percent_decode_str(encoded).decode_utf8_lossy().into_owned());
        }
        if let Some(v) = part.strip_prefix("filename=") {
            plain = Some(v.trim().trim_matches('"').to_string());
        }
    }
    plain.filter(|p| !p.is_empty())
}

/// Нормализация пути без обращения к диску: убирает «.» и «..».
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_paths_stay_inside_root() {
        let dir = tempfile::tempdir().unwrap();
        let r = FileSourceResolver::new(dir.path(), false, None);
        std::fs::create_dir_all(r.local_files_root().join("uploads")).unwrap();
        std::fs::write(r.local_files_root().join("uploads").join("a.zip"), b"zip").unwrap();
        assert!(r.resolve_local(Some("uploads/a.zip")).is_some());
        assert!(r.resolve_local(Some("../catalog.json")).is_none());
        assert!(r.resolve_local(Some("uploads/../../x")).is_none());
        assert!(r.resolve_local(Some("")).is_none());
        let outside = dir.path().join("secret.txt");
        assert!(r.resolve_local(Some(outside.to_str().unwrap())).is_none());
        let probe = r.probe_local(&FileSourceRef { local_path: Some("uploads/a.zip".into()), ..Default::default() });
        assert!(probe.available && probe.size_bytes == 3 && probe.file_name.as_deref() == Some("a.zip"));
        assert!(!r.probe_local(&FileSourceRef { local_path: Some("nope".into()), ..Default::default() }).available);
    }

    #[test]
    fn sizes_and_dispositions() {
        assert_eq!(format_size(25 * 1024 * 1024), "25 МБ");
        assert_eq!(format_size(1536), "1.5 КБ");
        assert_eq!(disposition_file_name("attachment; filename=\"a b.zip\"").as_deref(), Some("a b.zip"));
        assert_eq!(disposition_file_name("attachment; filename*=UTF-8''%D0%B0.zip; filename=\"x\"").as_deref(), Some("а.zip"));
    }
}
