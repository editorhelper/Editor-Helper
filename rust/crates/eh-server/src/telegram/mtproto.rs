//! Чтение постов и файлов канала по MTProto от имени бота (grammers). Нужны
//! TELEGRAM_API_ID, TELEGRAM_API_HASH и токен бота; бот должен быть участником канала.
//! Сессия держится в памяти: бот входит заново при старте сервера (секреты не пишутся
//! на диск и в журнал). Файл до 4 ГБ читается кусками по 512 КБ и сразу уходит клиенту.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use futures_util::stream::{self, BoxStream, StreamExt};
use grammers_client::media::Downloadable;
use grammers_client::Client;
use grammers_mtsender::{InvocationError, SenderPool};
use grammers_session::storages::MemorySession;
use grammers_tl_types as tl;

use super::posts::{safe_name, ChannelMessage, PostContent, PostError, PostStore, TelegramPostLink};
use crate::config::ServerConfig;
use crate::storage::PackageFile;

/// Размер куска: наибольший, что принимает upload.getFile без выхода за границу мегабайта.
pub const CHUNK: i64 = 512 * 1024;
/// Сколько кусков запрашивать одновременно: скорость упирается в задержку до Telegram.
pub const PREFETCH: usize = 2;
const MAX_FLOOD_WAITS: u32 = 40;

#[derive(Clone)]
struct Doc {
    id: i64,
    access_hash: i64,
    file_reference: Vec<u8>,
    size: i64,
    dc_id: i32,
}

impl Downloadable for Doc {
    fn to_raw_input_location(&self) -> Option<tl::enums::InputFileLocation> {
        Some(tl::enums::InputFileLocation::InputDocumentFileLocation(tl::types::InputDocumentFileLocation {
            id: self.id,
            access_hash: self.access_hash,
            file_reference: self.file_reference.clone(),
            thumb_size: String::new(),
        }))
    }
    fn size(&self) -> Option<usize> {
        Some(self.size as usize)
    }
    fn dc_id(&self) -> Option<i32> {
        Some(self.dc_id)
    }
}

struct Inner {
    config: Arc<ServerConfig>,
    client: tokio::sync::Mutex<Option<Client>>,
    documents: Mutex<HashMap<String, Doc>>,
    channels: Mutex<HashMap<String, tl::enums::InputChannel>>,
}

pub struct MtprotoPostStore {
    inner: Arc<Inner>,
}

impl MtprotoPostStore {
    pub fn new_dyn(config: Arc<ServerConfig>) -> Arc<dyn PostStore> {
        Arc::new(MtprotoPostStore {
            inner: Arc::new(Inner {
                config,
                client: tokio::sync::Mutex::new(None),
                documents: Mutex::new(HashMap::new()),
                channels: Mutex::new(HashMap::new()),
            }),
        })
    }
}

fn describe(e: &InvocationError) -> String {
    match e {
        InvocationError::Rpc(r) => match r.name.as_str() {
            "CHANNEL_INVALID" | "CHANNEL_PRIVATE" | "PEER_ID_INVALID" => "Бот не имеет доступа к каналу. Добавьте бота в канал и повторите.".into(),
            "MSG_ID_INVALID" => "Пост не найден.".into(),
            "USERNAME_NOT_OCCUPIED" | "USERNAME_INVALID" => "Канал с таким именем не найден.".into(),
            name => format!("Ошибка Telegram: {name}"),
        },
        other => format!("Ошибка Telegram: {other}"),
    }
}

fn key(file: &PackageFile) -> String {
    format!("{}:{}:{}", file.chat_id.clone().unwrap_or_default(), file.message_id, file.document_id)
}

fn messages_of(result: tl::enums::messages::Messages) -> Vec<tl::types::Message> {
    let list = match result {
        tl::enums::messages::Messages::Messages(m) => m.messages,
        tl::enums::messages::Messages::Slice(m) => m.messages,
        tl::enums::messages::Messages::ChannelMessages(m) => m.messages,
        tl::enums::messages::Messages::NotModified(_) => vec![],
    };
    list.into_iter()
        .filter_map(|m| match m {
            tl::enums::Message::Message(m) => Some(m),
            _ => None,
        })
        .collect()
}

/// Фото поста: самый крупный готовый размер.
#[derive(Clone)]
struct PhotoRef {
    id: i64,
    access_hash: i64,
    file_reference: Vec<u8>,
    thumb: String,
    size: i64,
    dc_id: i32,
}

impl Downloadable for PhotoRef {
    fn to_raw_input_location(&self) -> Option<tl::enums::InputFileLocation> {
        Some(tl::enums::InputFileLocation::InputPhotoFileLocation(tl::types::InputPhotoFileLocation {
            id: self.id,
            access_hash: self.access_hash,
            file_reference: self.file_reference.clone(),
            thumb_size: self.thumb.clone(),
        }))
    }
    fn size(&self) -> Option<usize> {
        Some(self.size as usize)
    }
    fn dc_id(&self) -> Option<i32> {
        Some(self.dc_id)
    }
}

fn photo_of(message: &tl::types::Message) -> Option<PhotoRef> {
    let tl::enums::MessageMedia::Photo(media) = message.media.as_ref()? else { return None };
    let tl::enums::Photo::Photo(p) = media.photo.as_ref()? else { return None };
    let (thumb, size) = p
        .sizes
        .iter()
        .filter_map(|s| match s {
            tl::enums::PhotoSize::Size(s) => Some((s.r#type.clone(), s.size as i64)),
            tl::enums::PhotoSize::Progressive(s) => Some((s.r#type.clone(), s.sizes.iter().copied().max().unwrap_or(0) as i64)),
            _ => None,
        })
        .max_by_key(|(_, size)| *size)?;
    Some(PhotoRef { id: p.id, access_hash: p.access_hash, file_reference: p.file_reference.clone(), thumb, size, dc_id: p.dc_id })
}

fn document_of(message: &tl::types::Message) -> Option<(Doc, Option<String>)> {
    let tl::enums::MessageMedia::Document(media) = message.media.as_ref()? else { return None };
    let tl::enums::Document::Document(d) = media.document.as_ref()? else { return None };
    let name = d.attributes.iter().find_map(|a| match a {
        tl::enums::DocumentAttribute::Filename(f) => Some(f.file_name.clone()),
        _ => None,
    });
    Some((Doc { id: d.id, access_hash: d.access_hash, file_reference: d.file_reference.clone(), size: d.size, dc_id: d.dc_id }, name))
}

impl Inner {
    fn configured(&self) -> bool {
        self.config.telegram_api_id > 0 && self.config.telegram_api_hash.is_some() && self.config.telegram_token.is_some()
    }

    async fn client(&self) -> Result<Client, PostError> {
        let mut slot = self.client.lock().await;
        if let Some(c) = slot.as_ref() {
            return Ok(c.clone());
        }
        if !self.configured() {
            return Err(PostError("Чтение постов Telegram не настроено: задайте TELEGRAM_API_ID и TELEGRAM_API_HASH на сервере.".into()));
        }
        let session = Arc::new(MemorySession::default());
        let SenderPool { runner, handle, .. } = SenderPool::new(Arc::clone(&session), self.config.telegram_api_id);
        let client = Client::new(handle);
        tokio::spawn(runner.run());
        let token = self.config.telegram_token.clone().unwrap_or_default();
        let hash = self.config.telegram_api_hash.clone().unwrap_or_default();
        client.bot_sign_in(&token, &hash).await.map_err(|e| PostError(format!("Не удалось войти в Telegram от имени бота: {}", describe(&e))))?;
        *slot = Some(client.clone());
        Ok(client)
    }

    async fn resolve_channel(&self, client: &Client, link: &TelegramPostLink) -> Result<tl::enums::InputChannel, PostError> {
        let chat_key = link.chat_key();
        if let Some(known) = self.channels.lock().unwrap_or_else(|e| e.into_inner()).get(&chat_key).cloned() {
            return Ok(known);
        }
        let chats: Vec<tl::enums::Chat> = if let Some(username) = &link.username {
            let resolved = client
                .invoke(&tl::functions::contacts::ResolveUsername { username: username.clone(), referer: None })
                .await
                .map_err(|e| PostError(describe(&e)))?;
            let tl::enums::contacts::ResolvedPeer::Peer(r) = resolved;
            r.chats
        } else {
            // Боту access_hash канала, где он состоит, не нужен: Telegram принимает 0
            let input = tl::enums::InputChannel::Channel(tl::types::InputChannel { channel_id: link.channel_id.unwrap_or(0), access_hash: 0 });
            let result = client.invoke(&tl::functions::channels::GetChannels { id: vec![input] }).await.map_err(|e| PostError(describe(&e)))?;
            match result {
                tl::enums::messages::Chats::Chats(c) => c.chats,
                tl::enums::messages::Chats::Slice(c) => c.chats,
            }
        };
        let channel = chats.into_iter().find_map(|c| match c {
            tl::enums::Chat::Channel(ch) => {
                Some(tl::enums::InputChannel::Channel(tl::types::InputChannel { channel_id: ch.id, access_hash: ch.access_hash.unwrap_or(0) }))
            }
            _ => None,
        });
        let channel = channel.ok_or_else(|| PostError("Канал не найден. Добавьте бота в канал (достаточно прав участника).".into()))?;
        self.channels.lock().unwrap_or_else(|e| e.into_inner()).insert(chat_key, channel.clone());
        Ok(channel)
    }

    async fn get_messages(&self, client: &Client, channel: tl::enums::InputChannel, ids: Vec<i32>) -> Result<Vec<tl::types::Message>, PostError> {
        let id: Vec<tl::enums::InputMessage> = ids.into_iter().map(|i| tl::enums::InputMessage::Id(tl::types::InputMessageId { id: i })).collect();
        // Короткое ожидание FLOOD_WAIT пережидаем: это дозирование запросов, а не ошибка
        let mut waits = 0;
        loop {
            match client.invoke(&tl::functions::channels::GetMessages { channel: channel.clone(), id: id.clone() }).await {
                Ok(result) => return Ok(messages_of(result)),
                Err(InvocationError::Rpc(r)) if (r.code == 420 || r.name.starts_with("FLOOD_WAIT")) && r.value.unwrap_or(1) <= 60 && waits < 3 => {
                    waits += 1;
                    tokio::time::sleep(Duration::from_secs(r.value.unwrap_or(1).max(1) as u64)).await;
                }
                Err(e) => return Err(PostError(describe(&e))),
            }
        }
    }

    async fn scan(&self, chat_key: &str, from: i32, count: i32) -> Result<Vec<ChannelMessage>, PostError> {
        let link = TelegramPostLink::from_chat_key(Some(chat_key), from.max(1)).ok_or_else(|| PostError("Неверный ключ канала.".into()))?;
        let client = self.client().await?;
        let channel = self.resolve_channel(&client, &link).await?;
        let ids: Vec<i32> = (from.max(1)..from.max(1) + count.clamp(1, 200)).collect();
        let mut messages = self.get_messages(&client, channel, ids).await?;
        messages.sort_by_key(|m| m.id);
        let mut out = vec![];
        for m in &messages {
            let files = match document_of(m) {
                Some((doc, name)) => {
                    let file = PackageFile {
                        name: safe_name(name.as_deref()).unwrap_or_else(|| format!("file-{}", m.id)),
                        size_bytes: doc.size,
                        message_id: m.id as i64,
                        chat_id: Some(chat_key.to_string()),
                        document_id: doc.id,
                        sha256: None,
                    };
                    self.documents.lock().unwrap_or_else(|e| e.into_inner()).insert(key(&file), doc);
                    vec![file]
                }
                None => vec![],
            };
            out.push(ChannelMessage {
                id: m.id,
                grouped_id: m.grouped_id.filter(|g| *g != 0),
                date: m.date as i64,
                edit_date: m.edit_date.map(|d| d as i64),
                text: m.message.clone(),
                files,
                has_photo: photo_of(m).is_some(),
            });
        }
        Ok(out)
    }

    async fn photo(&self, chat_key: &str, message_id: i32) -> Result<Option<Vec<u8>>, PostError> {
        let link = TelegramPostLink::from_chat_key(Some(chat_key), message_id).ok_or_else(|| PostError("Неверный ключ канала.".into()))?;
        let client = self.client().await?;
        let channel = self.resolve_channel(&client, &link).await?;
        let messages = self.get_messages(&client, channel, vec![message_id]).await?;
        let Some(p) = messages.iter().find_map(photo_of) else { return Ok(None) };
        let bytes = self.download_small(&client, &p).await?;
        Ok((!bytes.is_empty()).then_some(bytes))
    }

    /// Сообщения поста: сам пост или весь его альбом, по порядку.
    async fn album(&self, client: &Client, link: &TelegramPostLink) -> Result<Vec<tl::types::Message>, PostError> {
        let channel = self.resolve_channel(client, link).await?;
        // Альбом — соседние сообщения с одним grouped_id; в альбоме до 10 файлов
        let ids: Vec<i32> = ((link.message_id - 10)..=(link.message_id + 10)).filter(|i| *i > 0).collect();
        let messages = self.get_messages(client, channel, ids).await?;
        let target = messages
            .iter()
            .find(|m| m.id == link.message_id)
            .ok_or_else(|| PostError("Пост не найден: возможно, он удалён или бот не видит этот канал.".into()))?;
        let mut album: Vec<tl::types::Message> = match target.grouped_id.filter(|g| *g != 0) {
            Some(group) => messages.iter().filter(|m| m.grouped_id == Some(group)).cloned().collect(),
            None => vec![target.clone()],
        };
        album.sort_by_key(|m| m.id);
        Ok(album)
    }

    async fn read_post(&self, link: &TelegramPostLink) -> Result<Vec<PackageFile>, PostError> {
        let client = self.client().await?;
        let album = self.album(&client, link).await?;
        self.files_of(&album, link)
    }

    async fn read_post_content(&self, link: &TelegramPostLink) -> Result<PostContent, PostError> {
        let client = self.client().await?;
        let album = self.album(&client, link).await?;
        let files = self.files_of(&album, link)?;
        // Подпись альбома бывает у любого из сообщений; берём все непустые по порядку
        let text = album.iter().map(|m| m.message.trim()).filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n\n");
        let mut photo = None;
        if let Some(p) = album.iter().find_map(photo_of) {
            // Обложка — не главное: ошибка её загрузки не мешает импорту
            match self.download_small(&client, &p).await {
                Ok(bytes) if !bytes.is_empty() => photo = Some((format!("cover-{}.jpg", link.message_id), bytes)),
                Ok(_) => {}
                Err(e) => tracing::warn!("Обложка поста не загружена: {}", e.0),
            }
        }
        Ok(PostContent { text, files, photo })
    }

    async fn download_small(&self, client: &Client, photo: &PhotoRef) -> Result<Vec<u8>, PostError> {
        let mut out = vec![];
        let mut download = client.iter_download(photo).chunk_size(CHUNK as i32);
        loop {
            match download.next().await {
                Ok(Some(chunk)) => {
                    out.extend_from_slice(&chunk);
                    if out.len() > super::posts::MAX_PHOTO_BYTES {
                        return Ok(vec![]);
                    }
                }
                Ok(None) => return Ok(out),
                Err(e) => return Err(PostError(describe(&e))),
            }
        }
    }

    fn files_of(&self, album: &[tl::types::Message], link: &TelegramPostLink) -> Result<Vec<PackageFile>, PostError> {
        let mut files = vec![];
        for message in album {
            let Some((doc, name)) = document_of(message) else { continue };
            let file = PackageFile {
                name: safe_name(name.as_deref()).unwrap_or_else(|| format!("file-{}", message.id)),
                size_bytes: doc.size,
                message_id: message.id as i64,
                chat_id: Some(link.chat_key()),
                document_id: doc.id,
                sha256: None,
            };
            self.documents.lock().unwrap_or_else(|e| e.into_inner()).insert(key(&file), doc);
            files.push(file);
        }
        if files.is_empty() {
            return Err(PostError("В посте нет файлов.".into()));
        }
        Ok(files)
    }

    /// Документ файла с действующим file_reference: при истечении ссылки сообщение перечитывается.
    async fn document(&self, client: &Client, file: &PackageFile, refresh: bool) -> Result<Doc, PostError> {
        if !refresh {
            if let Some(d) = self.documents.lock().unwrap_or_else(|e| e.into_inner()).get(&key(file)).cloned() {
                return Ok(d);
            }
        }
        let link = TelegramPostLink::from_chat_key(file.chat_id.as_deref(), file.message_id as i32)
            .ok_or_else(|| PostError("У файла нет ссылки на канал, проверьте пост заново.".into()))?;
        let channel = self.resolve_channel(client, &link).await?;
        let messages = self.get_messages(client, channel, vec![file.message_id as i32]).await?;
        let doc = messages
            .first()
            .and_then(document_of)
            .map(|(d, _)| d)
            .filter(|d| d.id == file.document_id)
            .ok_or_else(|| PostError("Файл в посте изменился или удалён. Проверьте ссылку на пост в карточке заново.".into()))?;
        self.documents.lock().unwrap_or_else(|e| e.into_inner()).insert(key(file), doc.clone());
        Ok(doc)
    }

    /// Один кусок с повторами: FLOOD_WAIT — штатное дозирование скорости бота, не ошибка.
    async fn fetch_chunk(self: Arc<Self>, client: Client, current: Arc<tokio::sync::Mutex<Doc>>, file: PackageFile, index: i64) -> Result<Vec<u8>, PostError> {
        let mut floods = 0;
        let mut attempt = 0;
        loop {
            let doc = current.lock().await.clone();
            let mut download = client.iter_download(&doc).chunk_size(CHUNK as i32).skip_chunks(index as i32);
            match download.next().await {
                Ok(bytes) => return Ok(bytes.unwrap_or_default()),
                Err(InvocationError::Rpc(r)) if r.name.starts_with("FILE_REFERENCE_") && attempt < 2 => {
                    attempt += 1;
                    let fresh = self.document(&client, &file, true).await?;
                    *current.lock().await = fresh;
                }
                Err(InvocationError::Rpc(r))
                    if (r.code == 420 || r.name.starts_with("FLOOD_WAIT")) && r.value.unwrap_or(1) <= 300 && floods < MAX_FLOOD_WAITS =>
                {
                    floods += 1;
                    tokio::time::sleep(Duration::from_secs(r.value.unwrap_or(1).max(1) as u64)).await;
                }
                Err(InvocationError::Io(_)) if attempt < 3 => {
                    tokio::time::sleep(Duration::from_secs(1 << attempt)).await;
                    attempt += 1;
                }
                Err(e) => return Err(PostError(describe(&e))),
            }
        }
    }
}

#[async_trait::async_trait]
impl PostStore for MtprotoPostStore {
    fn is_configured(&self) -> bool {
        self.inner.configured()
    }

    async fn read_post(&self, link: &TelegramPostLink) -> Result<Vec<PackageFile>, PostError> {
        self.inner.read_post(link).await
    }

    async fn read_post_content(&self, link: &TelegramPostLink) -> Result<PostContent, PostError> {
        self.inner.read_post_content(link).await
    }

    async fn scan(&self, chat_key: &str, from: i32, count: i32) -> Result<Vec<ChannelMessage>, PostError> {
        self.inner.scan(chat_key, from, count).await
    }

    async fn photo(&self, chat_key: &str, message_id: i32) -> Result<Option<Vec<u8>>, PostError> {
        self.inner.photo(chat_key, message_id).await
    }

    async fn open(&self, file: &PackageFile, offset: i64, count: i64) -> Result<BoxStream<'static, Result<Bytes, PostError>>, PostError> {
        if offset < 0 || count <= 0 || offset >= file.size_bytes {
            return Ok(stream::empty().boxed());
        }
        let count = count.min(file.size_bytes - offset);
        let client = self.inner.client().await?;
        let doc = self.inner.document(&client, file, false).await?;
        let current = Arc::new(tokio::sync::Mutex::new(doc));
        let first = offset / CHUNK;
        let last = (offset + count - 1) / CHUNK;
        let inner = self.inner.clone();
        let f = file.clone();
        let chunks =
            stream::iter(first..=last).map(move |index| inner.clone().fetch_chunk(client.clone(), current.clone(), f.clone(), index)).buffered(PREFETCH);
        // Обрезка первого и последнего куска до запрошенного диапазона
        let skip = (offset - first * CHUNK) as usize;
        let stream = chunks
            .scan((skip, count), |(skip, left), item| {
                let out = match item {
                    Err(e) => Some(Err(e)),
                    Ok(bytes) if *left <= 0 => {
                        let _ = bytes;
                        None
                    }
                    Ok(bytes) => {
                        let start = (*skip).min(bytes.len());
                        let take = ((bytes.len() - start) as i64).min(*left) as usize;
                        *skip = 0;
                        *left -= take as i64;
                        Some(Ok(Bytes::copy_from_slice(&bytes[start..start + take])))
                    }
                };
                futures_util::future::ready(out)
            })
            .boxed();
        Ok(stream)
    }
}
