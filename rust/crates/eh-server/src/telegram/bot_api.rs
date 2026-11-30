//! Минимальный клиент Bot API: getMe, getChat, getChatMember, getUpdates, getFile,
//! sendMessage, answerCallbackQuery, sendDocument. Базовый адрес подменяется (тесты,
//! локальный Bot API-сервер). Токен в журнал и тексты ошибок не попадает.

use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};

/// Лимит скачивания через Bot API — ограничение Telegram.
pub const MAX_BOT_DOWNLOAD_BYTES: i64 = 20 * 1024 * 1024;
/// Лимит загрузки через sendDocument.
pub const MAX_BOT_UPLOAD_BYTES: i64 = 50 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct TelegramError(pub String);

#[derive(Debug, Clone, Deserialize, Default)]
pub struct TgUser {
    pub id: i64,
    #[serde(default)]
    pub is_bot: bool,
    #[serde(default)]
    pub first_name: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct TgChat {
    pub id: i64,
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub is_forum: bool,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct TgChatMember {
    #[serde(default)]
    pub user: Option<TgUser>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub is_member: bool,
}

impl TgChatMember {
    pub fn is_admin(&self) -> bool {
        self.status == "administrator" || self.status == "creator"
    }
    pub fn has_active_membership(&self) -> bool {
        matches!(self.status.as_str(), "member" | "administrator" | "creator") || (self.status == "restricted" && self.is_member)
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct TgUpdate {
    pub update_id: i64,
    #[serde(default)]
    pub channel_post: Option<TgMessage>,
    #[serde(default)]
    pub message: Option<TgMessage>,
    #[serde(default)]
    pub callback_query: Option<TgCallbackQuery>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct TgCallbackQuery {
    pub id: String,
    #[serde(default)]
    pub from: Option<TgUser>,
    #[serde(default)]
    pub data: Option<String>,
    #[serde(default)]
    pub message: Option<TgMessage>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct TgMessage {
    #[serde(default)]
    pub message_id: i64,
    #[serde(default)]
    pub chat: Option<TgChat>,
    #[serde(default)]
    pub from: Option<TgUser>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub document: Option<TgDocument>,
    #[serde(default)]
    pub caption: Option<String>,
    #[serde(default)]
    pub date: i64,
    /// Тема форума (супергруппа с темами).
    #[serde(default)]
    pub message_thread_id: Option<i64>,
    #[serde(default)]
    pub is_topic_message: bool,
    #[serde(default)]
    pub media_group_id: Option<String>,
    #[serde(default)]
    pub photo: Option<Vec<Value>>,
    #[serde(default)]
    pub video: Option<Value>,
    #[serde(default)]
    pub animation: Option<Value>,
    #[serde(default)]
    pub voice: Option<Value>,
    #[serde(default)]
    pub audio: Option<Value>,
    #[serde(default)]
    pub video_note: Option<Value>,
    #[serde(default)]
    pub sticker: Option<Value>,
    #[serde(default)]
    pub reply_to_message: Option<Box<TgMessage>>,
    /// Разметка, с которой Telegram принял сообщение (по ней видно, дошли ли кастомные эмодзи).
    #[serde(default)]
    pub entities: Vec<Value>,
    #[serde(default)]
    pub reply_markup: Option<Value>,
    /// Служебные сообщения: создание темы и т.п. — не переписка.
    #[serde(default)]
    pub forum_topic_created: Option<Value>,
    #[serde(default)]
    pub forum_topic_closed: Option<Value>,
    #[serde(default)]
    pub forum_topic_reopened: Option<Value>,
    #[serde(default)]
    pub forum_topic_edited: Option<Value>,
    #[serde(default)]
    pub pinned_message: Option<Value>,
    #[serde(default)]
    pub new_chat_members: Option<Value>,
    #[serde(default)]
    pub left_chat_member: Option<Value>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct TgDocument {
    pub file_id: String,
    pub file_unique_id: String,
    #[serde(default)]
    pub file_name: Option<String>,
    #[serde(default)]
    pub file_size: Option<i64>,
    #[serde(default)]
    pub mime_type: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct TgFile {
    pub file_id: String,
    #[serde(default)]
    pub file_unique_id: String,
    #[serde(default)]
    pub file_size: Option<i64>,
    #[serde(default)]
    pub file_path: Option<String>,
}

#[derive(Deserialize)]
struct TgResponse<T> {
    #[serde(default)]
    ok: bool,
    result: Option<T>,
    #[serde(default)]
    description: Option<String>,
}

pub struct BotApi {
    http: reqwest::Client,
    token: String,
    api_base: String,
}

fn status_text(code: reqwest::StatusCode) -> String {
    // Как HttpStatusCode.ToString() в .NET: «Unauthorized», «NotFound»
    code.canonical_reason().map(|r| r.replace(' ', "")).unwrap_or_else(|| code.as_u16().to_string())
}

fn transport_error(method: &str, stage: &str, error: reqwest::Error) -> TelegramError {
    // Fixed categories retain useful diagnostics without a URL, token, proxy
    // credentials or arbitrary text from the underlying transport error chain.
    let category = if error.is_timeout() {
        "timeout"
    } else if error.is_connect() {
        "connect"
    } else if error.is_body() || error.is_decode() {
        "body"
    } else if error.is_redirect() {
        "redirect"
    } else if error.is_builder() {
        "configuration"
    } else {
        "request"
    };
    TelegramError(format!("Метод {method} не выполнен — transport={category}, stage={stage}"))
}

impl BotApi {
    pub fn new(token: &str, api_base: &str) -> BotApi {
        BotApi {
            http: reqwest::Client::builder().timeout(Duration::from_secs(75)).build().expect("http client"),
            token: token.to_string(),
            api_base: api_base.trim_end_matches('/').to_string(),
        }
    }

    pub fn has_token(&self) -> bool {
        !self.token.trim().is_empty()
    }

    async fn call<T: DeserializeOwned>(&self, method: &str, payload: Option<Value>, timeout: Option<Duration>) -> Result<Option<T>, TelegramError> {
        let url = format!("{}/bot{}/{}", self.api_base, self.token, method);
        let mut request = self.http.post(&url);
        if let Some(t) = timeout {
            request = request.timeout(t);
        }
        if let Some(p) = payload {
            request = request.json(&p);
        }
        let response = request.send().await.map_err(|e| transport_error(method, "request", e))?;
        self.read_response(method, response).await
    }

    async fn read_response<T: DeserializeOwned>(&self, method: &str, response: reqwest::Response) -> Result<Option<T>, TelegramError> {
        let status = response.status();
        // A truncated/timed-out response must not turn into the misleading
        // "HTTP 200" error or a successful empty polling result.
        let body = response.text().await.map_err(|e| transport_error(method, "response_body", e))?;
        let parsed: Option<TgResponse<T>> = serde_json::from_str(&body).ok();
        if parsed.is_none() && status.is_success() {
            return Err(TelegramError(format!("Метод {method} не выполнен — invalid_response (HTTP {}).", status.as_u16())));
        }
        match parsed {
            Some(p) if status.is_success() && p.ok => Ok(p.result),
            other => {
                let description = other.and_then(|p| p.description).filter(|d| !d.trim().is_empty()).map(|d| scrub(&d, &self.token));
                let detail = match description {
                    Some(d) => format!("HTTP {} ({}): {d}", status.as_u16(), status_text(status)),
                    None => format!("HTTP {} ({})", status.as_u16(), status_text(status)),
                };
                Err(TelegramError(format!("Метод {method} не выполнен — {detail}")))
            }
        }
    }

    /// Произвольный метод: результат как JSON. Для настройки профиля и оформления.
    pub async fn call_json(&self, method: &str, payload: Value) -> Result<Value, TelegramError> {
        Ok(self.call::<Value>(method, Some(payload), None).await?.unwrap_or(Value::Null))
    }

    /// Сообщение с HTML-разметкой. Возвращает сообщение, как его принял Telegram.
    pub async fn send_html(
        &self,
        chat_id: &str,
        text: &str,
        reply_markup: Option<Value>,
        thread_id: Option<i64>,
        reply_to: Option<i64>,
    ) -> Result<TgMessage, TelegramError> {
        let mut payload = json!({ "chat_id": chat_id, "text": text, "parse_mode": "HTML", "link_preview_options": { "is_disabled": true } });
        if let Some(m) = reply_markup {
            payload["reply_markup"] = m;
        }
        if let Some(t) = thread_id {
            payload["message_thread_id"] = json!(t);
        }
        if let Some(r) = reply_to {
            payload["reply_parameters"] = json!({ "message_id": r, "allow_sending_without_reply": true });
        }
        Ok(self.call("sendMessage", Some(payload), None).await?.unwrap_or_default())
    }

    pub async fn edit_html(&self, chat_id: &str, message_id: i64, text: &str, reply_markup: Option<Value>) -> Result<(), TelegramError> {
        let mut payload =
            json!({ "chat_id": chat_id, "message_id": message_id, "text": text, "parse_mode": "HTML", "link_preview_options": { "is_disabled": true } });
        if let Some(m) = reply_markup {
            payload["reply_markup"] = m;
        }
        match self.call::<Value>("editMessageText", Some(payload), None).await {
            // Тот же текст — не ошибка
            Err(e) if e.0.contains("message is not modified") => Ok(()),
            other => other.map(|_| ()),
        }
    }

    pub async fn get_me(&self) -> Result<TgUser, TelegramError> {
        self.call("getMe", None, None).await?.ok_or_else(|| TelegramError("Telegram не вернул getMe.".into()))
    }

    pub async fn get_chat(&self, chat_id: &str) -> Result<TgChat, TelegramError> {
        self.call("getChat", Some(json!({ "chat_id": chat_id })), None).await?.ok_or_else(|| TelegramError("Telegram не вернул чат.".into()))
    }

    /// None — только когда Telegram честно ответил «участник не найден».
    pub async fn get_chat_member(&self, chat_id: &str, user_id: i64) -> Result<Option<TgChatMember>, TelegramError> {
        match self.get_chat_member_strict(chat_id, user_id).await {
            Ok(m) => Ok(Some(m)),
            Err(e) if e.0.to_lowercase().contains("user_not_participant") || e.0.to_lowercase().contains("user not found") => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub async fn get_chat_member_strict(&self, chat_id: &str, user_id: i64) -> Result<TgChatMember, TelegramError> {
        self.call("getChatMember", Some(json!({ "chat_id": chat_id, "user_id": user_id })), None)
            .await?
            .ok_or_else(|| TelegramError("Telegram did not return a membership result.".into()))
    }

    pub async fn get_updates(&self, offset: i64, timeout_seconds: u64, allowed: &[&str]) -> Result<Vec<TgUpdate>, TelegramError> {
        let mut payload = json!({ "offset": offset, "timeout": timeout_seconds, "limit": 100 });
        if !allowed.is_empty() {
            payload["allowed_updates"] = json!(allowed);
        }
        // Таймаут запроса больше long-poll таймаута, иначе соединение оборвётся раньше ответа
        self.call("getUpdates", Some(payload), Some(Duration::from_secs(timeout_seconds.saturating_add(15))))
            .await?
            .ok_or_else(|| TelegramError("Telegram не вернул результат getUpdates.".into()))
    }

    pub async fn send_message(&self, chat_id: &str, text: &str, reply_markup: Option<Value>) -> Result<TgMessage, TelegramError> {
        let mut payload = json!({ "chat_id": chat_id, "text": text });
        if let Some(m) = reply_markup {
            payload["reply_markup"] = m;
        }
        Ok(self.call("sendMessage", Some(payload), None).await?.unwrap_or_default())
    }

    pub async fn answer_callback_query(&self, id: &str, text: Option<&str>) -> Result<(), TelegramError> {
        self.answer_callback(id, text, false).await
    }

    /// Ответ на нажатие кнопки; `alert` — окно, которое нужно закрыть (для важного).
    pub async fn answer_callback(&self, id: &str, text: Option<&str>, alert: bool) -> Result<(), TelegramError> {
        let mut payload = json!({ "callback_query_id": id, "show_alert": alert });
        if let Some(t) = text.filter(|t| !t.trim().is_empty()) {
            payload["text"] = json!(t);
        }
        self.call::<Value>("answerCallbackQuery", Some(payload), None).await?;
        Ok(())
    }

    pub async fn get_file(&self, file_id: &str) -> Result<TgFile, TelegramError> {
        self.call("getFile", Some(json!({ "file_id": file_id })), None).await?.ok_or_else(|| TelegramError("Telegram не вернул файл.".into()))
    }

    /// Поток файла. Ссылка живёт около часа, поэтому запрашивается перед каждой отдачей.
    pub async fn open_file(&self, file: &TgFile) -> Result<reqwest::Response, TelegramError> {
        let path = file.file_path.as_deref().filter(|p| !p.is_empty()).ok_or_else(|| TelegramError("Telegram не вернул file_path для этого файла.".into()))?;
        let url = format!("{}/file/bot{}/{}", self.api_base, self.token, path);
        let response = self.http.get(url).send().await.map_err(|e| transport_error("downloadFile", "request", e))?;
        if !response.status().is_success() {
            return Err(TelegramError(format!("Telegram отдал {} при скачивании файла.", response.status().as_u16())));
        }
        Ok(response)
    }

    /// Загрузка документа в канал из админки. Лимит Telegram — 50 МБ.
    pub async fn send_document(&self, chat_id: &str, file_name: &str, content: Vec<u8>, caption: Option<&str>) -> Result<TgMessage, TelegramError> {
        let part = reqwest::multipart::Part::bytes(content)
            .file_name(file_name.to_string())
            .mime_str("application/octet-stream")
            .map_err(|e| TelegramError(e.to_string()))?;
        let mut form = reqwest::multipart::Form::new().part("document", part).text("chat_id", chat_id.to_string());
        if let Some(c) = caption.filter(|c| !c.trim().is_empty()) {
            form = form.text("caption", c.to_string());
        }
        let url = format!("{}/bot{}/sendDocument", self.api_base, self.token);
        let response = self.http.post(url).multipart(form).send().await.map_err(|e| transport_error("sendDocument", "request", e))?;
        self.read_response("sendDocument", response).await?.ok_or_else(|| TelegramError("sendDocument без результата.".into()))
    }

    pub async fn send_document_reference(&self, chat_id: &str, file_id: &str, caption: &str) -> Result<TgMessage, TelegramError> {
        let mut body = json!({ "chat_id": chat_id, "document": file_id });
        if !caption.trim().is_empty() {
            body["caption"] = json!(caption);
        }
        self.call("sendDocument", Some(body), None)
            .await?
            .ok_or_else(|| TelegramError("sendDocument без результата".into()))
    }
}

/// Убирает токен из текста ошибки (reqwest пишет URL запроса).
fn scrub(text: &str, token: &str) -> String {
    if token.is_empty() {
        text.to_string()
    } else {
        text.replace(token, "***")
    }
}
