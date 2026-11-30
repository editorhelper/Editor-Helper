//! Посты канала и их файлы. Bot API не читает сообщения по ссылке и не отдаёт файлы
//! больше 20 МБ, поэтому чтение постов идёт по MTProto от имени того же бота
//! (см. `mtproto.rs`), а здесь — общий интерфейс и разбор ссылок.

use std::sync::LazyLock;

use bytes::Bytes;
use futures_util::stream::BoxStream;
use regex::Regex;

use crate::storage::PackageFile;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelegramPostLink {
    pub channel_id: Option<i64>,
    pub username: Option<String>,
    pub message_id: i32,
}

static PRIVATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^https?://(?:www\.)?(?:t|telegram)\.me/c/([0-9]{1,20})/(?:[0-9]+/)?([0-9]{1,10})/?(?:\?.*)?$").unwrap());
static PUBLIC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^https?://(?:www\.)?(?:t|telegram)\.me/([A-Za-z][A-Za-z0-9_]{3,31})/(?:[0-9]+/)?([0-9]{1,10})/?(?:\?.*)?$").unwrap());

impl TelegramPostLink {
    /// Приватный канал (t.me/c/123/45) или публичный (t.me/name/45).
    pub fn parse(url: Option<&str>) -> Option<TelegramPostLink> {
        let url = url?.trim();
        if url.is_empty() {
            return None;
        }
        if let Some(m) = PRIVATE.captures(url) {
            if let (Ok(channel), Ok(id)) = (m[1].parse::<i64>(), m[2].parse::<i32>()) {
                if id > 0 {
                    return Some(TelegramPostLink { channel_id: Some(channel), username: None, message_id: id });
                }
            }
        }
        if let Some(m) = PUBLIC.captures(url) {
            if let Ok(id) = m[2].parse::<i32>() {
                if id > 0 && !m[1].eq_ignore_ascii_case("c") {
                    return Some(TelegramPostLink { channel_id: None, username: Some(m[1].to_string()), message_id: id });
                }
            }
        }
        None
    }

    /// Ключ канала для PackageFile.ChatId: "c:123" или "@name".
    pub fn chat_key(&self) -> String {
        match (self.channel_id, &self.username) {
            (Some(id), _) => format!("c:{id}"),
            (None, Some(u)) => format!("@{u}"),
            _ => "@".into(),
        }
    }

    pub fn from_chat_key(chat_key: Option<&str>, message_id: i32) -> Option<TelegramPostLink> {
        let key = chat_key?;
        if let Some(rest) = key.strip_prefix("c:") {
            return rest.parse().ok().map(|id| TelegramPostLink { channel_id: Some(id), username: None, message_id });
        }
        key.strip_prefix('@').map(|u| TelegramPostLink { channel_id: None, username: Some(u.to_string()), message_id })
    }
}

#[derive(Debug, Clone, thiserror::Error)]
#[error("{0}")]
pub struct PostError(pub String);

/// Пост целиком: текст (подпись альбома), файлы и картинка-обложка.
#[derive(Debug, Clone, Default)]
pub struct PostContent {
    pub text: String,
    pub files: Vec<PackageFile>,
    /// Картинка поста (имя, байты) — станет обложкой новой карточки.
    pub photo: Option<(String, Vec<u8>)>,
}

/// Обложка из поста больше этого не берётся.
pub const MAX_PHOTO_BYTES: usize = 8 * 1024 * 1024;

/// Одно сообщение канала при обходе по номерам (автоматическое обнаружение файлов).
/// В сообщении Telegram не больше одного документа; альбом — несколько сообщений с общим
/// `grouped_id`.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ChannelMessage {
    pub id: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grouped_id: Option<i64>,
    /// Время публикации и последней правки (Unix, секунды).
    pub date: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edit_date: Option<i64>,
    pub text: String,
    pub files: Vec<PackageFile>,
    pub has_photo: bool,
}

/// Сколько сообщений канала читается одним запросом при обходе.
pub const SCAN_BATCH: i32 = 100;

/// Ключ канала из настройки TELEGRAM_CHANNEL_ID: «-1001234567890» → «c:1234567890»,
/// «@name» или «name» → «@name».
pub fn channel_key(configured: &str) -> Option<String> {
    let s = configured.trim();
    if let Some(rest) = s.strip_prefix("-100").filter(|r| !r.is_empty() && r.chars().all(|c| c.is_ascii_digit())) {
        return Some(format!("c:{rest}"));
    }
    if s.starts_with("c:") && s[2..].chars().all(|c| c.is_ascii_digit()) && s.len() > 2 {
        return Some(s.to_string());
    }
    let name = s.trim_start_matches('@');
    (name.len() >= 4 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && name.chars().next().is_some_and(|c| c.is_ascii_alphabetic()))
        .then(|| format!("@{name}"))
}

/// Ссылка на сообщение по ключу канала.
pub fn message_url(chat_key: &str, message_id: i32) -> String {
    match chat_key.strip_prefix("c:") {
        Some(id) => format!("https://t.me/c/{id}/{message_id}"),
        None => format!("https://t.me/{}/{message_id}", chat_key.trim_start_matches('@')),
    }
}

/// Чтение постов и файлов канала.
#[async_trait::async_trait]
pub trait PostStore: Send + Sync {
    /// Настроено ли (есть TELEGRAM_API_ID и TELEGRAM_API_HASH).
    fn is_configured(&self) -> bool;

    /// Файлы поста: сам пост и, если он часть альбома, все сообщения альбома.
    async fn read_post(&self, link: &TelegramPostLink) -> Result<Vec<PackageFile>, PostError>;

    /// Текст, файлы и обложка поста (для автоматического импорта).
    async fn read_post_content(&self, link: &TelegramPostLink) -> Result<PostContent, PostError> {
        Ok(PostContent { text: String::new(), files: self.read_post(link).await?, photo: None })
    }

    /// Байты файла [offset, offset+count) потоком кусков.
    async fn open(&self, file: &PackageFile, offset: i64, count: i64) -> Result<BoxStream<'static, Result<Bytes, PostError>>, PostError>;

    /// Сообщения канала с номерами `[from, from + count)` по порядку. Удалённые и служебные
    /// сообщения пропускаются, поэтому результат может быть короче диапазона или пустым.
    async fn scan(&self, _chat_key: &str, _from: i32, _count: i32) -> Result<Vec<ChannelMessage>, PostError> {
        Err(PostError("Обход канала этим источником не поддерживается.".into()))
    }

    /// Картинка сообщения (для обложки), если она есть и не больше MAX_PHOTO_BYTES.
    async fn photo(&self, _chat_key: &str, _message_id: i32) -> Result<Option<Vec<u8>>, PostError> {
        Ok(None)
    }
}

/// Имя файла без путей и запрещённых символов: оно станет именем файла у пользователя.
pub fn safe_name(name: Option<&str>) -> Option<String> {
    let name = name?;
    if name.trim().is_empty() {
        return None;
    }
    let name = name.replace('\\', "/");
    let mut last = name.rsplit('/').next().unwrap_or("").trim().to_string();
    // Набор запрещённых символов Windows: они же недопустимы в имени на диске клиента
    last = last.chars().map(|c| if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '/' | '\\') { '_' } else { c }).collect();
    match last.as_str() {
        "" | "." | ".." => None,
        _ => Some(last),
    }
}

/// Хранилище без MTProto: честно говорит, что чтение постов не настроено.
pub struct UnconfiguredPostStore;

#[async_trait::async_trait]
impl PostStore for UnconfiguredPostStore {
    fn is_configured(&self) -> bool {
        false
    }
    async fn read_post(&self, _link: &TelegramPostLink) -> Result<Vec<PackageFile>, PostError> {
        Err(PostError("Чтение постов Telegram не настроено: задайте TELEGRAM_API_ID и TELEGRAM_API_HASH на сервере.".into()))
    }
    async fn open(&self, _file: &PackageFile, _offset: i64, _count: i64) -> Result<BoxStream<'static, Result<Bytes, PostError>>, PostError> {
        Err(PostError("Чтение постов Telegram не настроено: задайте TELEGRAM_API_ID и TELEGRAM_API_HASH на сервере.".into()))
    }
}
