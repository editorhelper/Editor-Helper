//! Клиент админ-API (перенос AdminService.cs). Работает только через сервер и только
//! с Bearer-сессией: роль Owner сервер проверяет на каждом запросе, так что панель в
//! клиенте — удобство, а не защита.

use crate::lang::t;
use crate::tf;
use std::sync::Arc;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::model::{InstallDetection, ResourceLink};
use crate::session::SessionService;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct AdminFileSource {
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub telegram_file_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub telegram_file_unique_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub telegram_message_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub telegram_chat_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    pub size_bytes: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

impl Default for AdminFileSource {
    fn default() -> Self {
        AdminFileSource {
            kind: "local".into(),
            telegram_file_id: None,
            telegram_file_unique_id: None,
            telegram_message_id: None,
            telegram_chat_id: None,
            external_url: None,
            local_path: None,
            file_name: None,
            size_bytes: 0,
            sha256: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct AdminPackageFile {
    pub name: String,
    pub size_bytes: i64,
}

/// Пакет установки из поста Telegram в форме админки.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct AdminPackage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub post_url: String,
    pub mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installer_path: Option<String>,
    pub detection: InstallDetection,
    pub files: Vec<AdminPackageFile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub refresh: bool,
    /// installer, portable, copy, manual.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub portable_exe: Option<String>,
    /// Параметры запуска установщика; пустая строка убирает их.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installer_args: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "crate::json::lenient")]
    pub target: Option<AdminTarget>,
    /// Только для чтения: что определил анализ (тип сборки, автор, доказательства).
    #[serde(skip_serializing, deserialize_with = "crate::json::lenient")]
    pub build: Option<eh_shared::build_info::BuildInfo>,
    /// Только для записи: исправленные владельцем тип и автор сборки.
    #[serde(skip_serializing_if = "Option::is_none", skip_deserializing)]
    pub build_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", skip_deserializing)]
    pub build_author: Option<String>,
    /// Не проверена владельцем: в каталоге не показывается.
    pub pending: bool,
    /// Нужная программа версии: "" — как у карточки, "none" — не нужна, иначе название.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(skip_serializing)]
    pub review: Vec<eh_shared::install_recipe::ReviewItem>,
    #[serde(skip_serializing)]
    pub locked: Vec<String>,
    #[serde(skip_serializing)]
    pub notes: Vec<String>,
    #[serde(skip_serializing)]
    pub detection_strategy: Option<String>,
    #[serde(skip_serializing)]
    pub post_title: Option<String>,
}

/// Папка редактора для плагина: вид (aePlugins, aeScriptUiPanels…) и версии редактора.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct AdminTarget {
    pub kind: String,
    pub versions: Vec<String>,
}

impl Default for AdminPackage {
    fn default() -> Self {
        AdminPackage {
            id: None,
            version: None,
            post_url: String::new(),
            mode: "auto".into(),
            installer_path: None,
            detection: InstallDetection::default(),
            files: vec![],
            last_error: None,
            refresh: false,
            method: None,
            portable_exe: None,
            installer_args: None,
            target: None,
            build: None,
            build_kind: None,
            build_author: None,
            pending: false,
            host: None,
            review: vec![],
            locked: vec![],
            notes: vec![],
            detection_strategy: None,
            post_title: None,
        }
    }
}

/// Итог импорта одного поста.
#[derive(Debug, Clone, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ImportResult {
    pub post_url: String,
    pub ok: bool,
    pub action: String,
    pub card_id: Option<String>,
    pub card_title: Option<String>,
    pub card_created: bool,
    pub version: Option<String>,
    pub build: Option<String>,
    pub method: Option<String>,
    pub review: Vec<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ImportReport {
    pub results: Vec<ImportResult>,
    pub created: usize,
    pub updated: usize,
    pub failed: usize,
}

/// Карточка в том виде, в каком её отдаёт и принимает админ-API.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct AdminResource {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub long_description: Option<String>,
    #[serde(rename = "type")]
    pub kind: String,
    pub application: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    pub tags: Vec<String>,
    pub supported_versions: Vec<String>,
    pub installation_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    pub file_size: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checksum: Option<String>,
    pub is_featured: bool,
    pub is_free: bool,
    pub status: String,
    /// Для статуса scheduled: когда сервер опубликует карточку (UTC, ISO-строка).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled_at: Option<String>,
    /// Почему запланированная публикация не прошла. Только для чтения.
    #[serde(skip_serializing)]
    pub schedule_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub documentation_url: Option<String>,
    pub links: Vec<ResourceLink>,
    #[serde(skip_serializing)]
    pub published_at: String,
    #[serde(skip_serializing)]
    pub updated_at: String,
    /// Источник файла; None — «не менять».
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<AdminFileSource>,
    #[serde(skip_serializing)]
    pub banner: Option<AdminFileSource>,
    /// Основной пакет; при сохранении отправляется список `packages`.
    #[serde(skip_serializing)]
    pub package: Option<AdminPackage>,
    #[serde(skip_serializing)]
    pub extra_packages: Vec<AdminPackage>,
    /// При сохранении: все версии, первая — основная. None — не отправлять.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub packages: Option<Vec<AdminPackage>>,
}

impl Default for AdminResource {
    fn default() -> Self {
        AdminResource {
            id: String::new(),
            slug: String::new(),
            title: String::new(),
            description: String::new(),
            long_description: None,
            kind: "Script".into(),
            application: "After Effects".into(),
            category: None,
            version: None,
            author: None,
            tags: vec![],
            supported_versions: vec![],
            installation_type: "Manual".into(),
            file_name: None,
            file_size: 0,
            checksum: None,
            is_featured: false,
            is_free: true,
            status: "draft".into(),
            scheduled_at: None,
            schedule_error: None,
            note: None,
            documentation_url: None,
            links: vec![],
            published_at: String::new(),
            updated_at: String::new(),
            source: None,
            banner: None,
            package: None,
            extra_packages: vec![],
            packages: None,
        }
    }
}

impl AdminResource {
    /// Все версии карточки: основная и дополнительные.
    pub fn all_packages(&self) -> Vec<AdminPackage> {
        self.package.iter().cloned().chain(self.extra_packages.iter().cloned()).collect()
    }
}

#[derive(Debug, Clone, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct AdminPostCheck {
    pub files: Vec<AdminPackageFile>,
    pub scenario: String,
    pub installer: Option<String>,
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct AdminTelegramStatus {
    pub enabled: bool,
    pub polling: bool,
    pub bot_username: Option<String>,
    pub channel_title: Option<String>,
    pub bot_is_admin: bool,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct AdminTelegramDocument {
    pub file_id: String,
    pub file_unique_id: Option<String>,
    pub file_name: Option<String>,
    pub size_bytes: i64,
    pub message_id: i64,
    pub message_link: Option<String>,
    pub seen_at: Option<String>,
    pub bound_resource_id: Option<String>,
    pub within_bot_limit: bool,
}

#[derive(Debug, Clone, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct AdminTelegramLookup {
    pub file_id: String,
    pub file_name: Option<String>,
    pub size_bytes: i64,
    pub message_id: i64,
    pub within_bot_limit: bool,
}

#[derive(Debug, Clone, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ExternalProbe {
    pub available: bool,
    pub file_name: Option<String>,
    pub size_bytes: i64,
    pub message: Option<String>,
}

/// Ошибка админ-API с сообщением от сервера.
#[derive(Debug, Clone, PartialEq)]
pub struct AdminError {
    pub message: String,
    pub status: u16,
}

impl std::fmt::Display for AdminError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for AdminError {}

type Result<T> = std::result::Result<T, AdminError>;

fn esc(id: &str) -> String {
    percent_encoding::utf8_percent_encode(id, percent_encoding::NON_ALPHANUMERIC).to_string()
}

pub struct AdminService {
    base_url: String,
    session: Arc<SessionService>,
    http: reqwest::Client,
}

impl AdminService {
    pub fn new(base_url: &str, session: Arc<SessionService>) -> AdminService {
        AdminService {
            base_url: base_url.trim().trim_end_matches('/').to_string(),
            session,
            http: reqwest::Client::builder().timeout(Duration::from_secs(300)).build().unwrap_or_default(),
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn can_use(&self) -> bool {
        self.session.is_authenticated()
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.session.authorize(self.http.request(method, format!("{}{path}", self.base_url)))
    }

    async fn send(rb: reqwest::RequestBuilder) -> Result<reqwest::Response> {
        let r = rb
            .send()
            .await
            .map_err(|e| AdminError { message: tf!("Нет связи с сервером: {e}", "No connection to the server: {e}"), status: 0 })?;
        if r.status().is_success() {
            return Ok(r);
        }
        let status = r.status().as_u16();
        let text = r.text().await.unwrap_or_default();
        let message = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| v.get("message").and_then(|m| m.as_str()).filter(|m| !m.is_empty()).map(str::to_string))
            .unwrap_or_else(|| tf!("Сервер ответил ошибкой (HTTP {status}).", "The server responded with an error (HTTP {status})."));
        Err(AdminError { message, status })
    }

    async fn read<T: DeserializeOwned>(rb: reqwest::RequestBuilder) -> Result<T> {
        let r = Self::send(rb).await?;
        let status = r.status().as_u16();
        r.json::<T>().await.map_err(|_| AdminError {
            message: t("Сервер вернул пустой ответ.", "The server returned an empty response.").into(), status
        })
    }

    pub async fn list(&self) -> Result<Vec<AdminResource>> {
        Self::read(self.request(reqwest::Method::GET, "/admin/api/resources")).await
    }

    pub async fn get(&self, id: &str) -> Result<AdminResource> {
        Self::read(self.request(reqwest::Method::GET, &format!("/admin/api/resources/{}", esc(id)))).await
    }

    pub async fn create(&self, input: &AdminResource) -> Result<AdminResource> {
        Self::read(self.request(reqwest::Method::POST, "/admin/api/resources").json(input)).await
    }

    pub async fn update(&self, id: &str, input: &AdminResource) -> Result<AdminResource> {
        Self::read(self.request(reqwest::Method::PUT, &format!("/admin/api/resources/{}", esc(id))).json(input)).await
    }

    pub async fn duplicate(&self, id: &str) -> Result<AdminResource> {
        Self::read(self.request(reqwest::Method::POST, &format!("/admin/api/resources/{}/duplicate", esc(id)))).await
    }

    /// action: publish, unpublish или hide.
    pub async fn set_status(&self, id: &str, action: &str) -> Result<AdminResource> {
        Self::read(self.request(reqwest::Method::POST, &format!("/admin/api/resources/{}/{action}", esc(id)))).await
    }

    pub async fn delete(&self, id: &str) -> Result<()> {
        Self::send(self.request(reqwest::Method::DELETE, &format!("/admin/api/resources/{}", esc(id)))).await.map(|_| ())
    }

    fn form(file_name: &str, content: Vec<u8>) -> reqwest::multipart::Form {
        let part = reqwest::multipart::Part::bytes(content).file_name(file_name.to_string()).mime_str("application/octet-stream").expect("постоянный MIME");
        reqwest::multipart::Form::new().part("file", part)
    }

    /// Загружает файл архива на сервер и возвращает готовый источник.
    pub async fn upload_file(&self, file_name: &str, content: Vec<u8>) -> Result<AdminFileSource> {
        Self::read(self.request(reqwest::Method::POST, "/admin/api/files/upload").multipart(Self::form(file_name, content))).await
    }

    pub async fn upload_banner(&self, id: &str, file_name: &str, content: Vec<u8>) -> Result<()> {
        Self::send(self.request(reqwest::Method::POST, &format!("/admin/api/resources/{}/banner", esc(id))).multipart(Self::form(file_name, content)))
            .await
            .map(|_| ())
    }

    pub async fn check_external(&self, url: &str) -> Result<ExternalProbe> {
        Self::read(self.request(reqwest::Method::POST, "/admin/api/files/check-external").json(&serde_json::json!({ "url": url }))).await
    }

    pub async fn telegram_status(&self) -> Result<AdminTelegramStatus> {
        Self::read(self.request(reqwest::Method::GET, "/admin/api/telegram/status")).await
    }

    pub async fn telegram_documents(&self) -> Result<Vec<AdminTelegramDocument>> {
        Self::read(self.request(reqwest::Method::GET, "/admin/api/telegram/documents")).await
    }

    /// Что сервер нашёл в посте канала. 404 — бот его не видел.
    pub async fn resolve_post(&self, post_url: &str, mode: &str, installer_path: Option<&str>) -> Result<AdminPostCheck> {
        let mut body = serde_json::json!({ "postUrl": post_url, "mode": mode });
        if let Some(p) = installer_path {
            body["installerPath"] = serde_json::Value::String(p.into());
        }
        Self::read(self.request(reqwest::Method::POST, "/admin/api/telegram/resolve-post").json(&body)).await
    }

    /// Импорт постов: карточки-черновики и непроверенные версии. kind None — тип по анализу.
    pub async fn import_posts(&self, posts: &[String], kind: Option<&str>) -> Result<ImportReport> {
        let mut body = serde_json::json!({ "posts": posts });
        if let Some(k) = kind {
            body["type"] = serde_json::Value::String(k.into());
        }
        Self::read(self.request(reqwest::Method::POST, "/admin/api/telegram/import").json(&body)).await
    }

    /// Состояние автоимпорта: счётчики, найденные ресурсы, последние обходы.
    pub async fn autoimport(&self) -> Result<serde_json::Value> {
        Self::read(self.request(reqwest::Method::GET, "/admin/api/autoimport")).await
    }

    /// «Проверить новые файлы»: обход канала сейчас.
    pub async fn autoimport_run(&self) -> Result<serde_json::Value> {
        Self::read(self.request(reqwest::Method::POST, "/admin/api/autoimport/run")).await
    }

    /// action: reanalyze (разобрать заново) или verify (скачать целиком и проверить).
    pub async fn autoimport_item(&self, action: &str, key: &str) -> Result<serde_json::Value> {
        Self::read(self.request(reqwest::Method::POST, &format!("/admin/api/autoimport/{action}")).json(&serde_json::json!({ "key": key }))).await
    }

    /// Разбор поста без сохранения: сборка, способ установки, что требует проверки.
    pub async fn analyze_post(&self, post_url: &str, kind: Option<&str>, application: Option<&str>) -> Result<serde_json::Value> {
        let body = serde_json::json!({ "postUrl": post_url, "type": kind, "application": application });
        Self::read(self.request(reqwest::Method::POST, "/admin/api/telegram/analyze-post").json(&body)).await
    }

    pub async fn check_telegram_link(&self, url: &str) -> Result<AdminTelegramLookup> {
        Self::read(self.request(reqwest::Method::POST, "/admin/api/telegram/check-link").json(&serde_json::json!({ "url": url }))).await
    }

    /// Отправляет файл в канал через бота.
    pub async fn upload_to_telegram(&self, file_name: &str, content: Vec<u8>) -> Result<AdminTelegramLookup> {
        Self::read(self.request(reqwest::Method::POST, "/admin/api/telegram/upload").multipart(Self::form(file_name, content))).await
    }

    /// Обложка в едином стиле каталога. force — заменить и загруженную вручную.
    pub async fn generate_cover(&self, id: &str, force: bool) -> Result<()> {
        Self::send(self.request(reqwest::Method::POST, &format!("/admin/api/resources/{}/generate-cover?force={force}", esc(id)))).await.map(|_| ())
    }

    /// Обложки всем карточкам без своей картинки: (созданы, оставлены как есть).
    pub async fn fill_missing_covers(&self) -> Result<serde_json::Value> {
        Self::read(self.request(reqwest::Method::POST, "/admin/api/covers/fill-missing").json(&serde_json::json!({}))).await
    }

    /// Обложка через админ-маршрут (работает и для черновика).
    pub async fn fetch_banner(&self, id: &str) -> Option<Vec<u8>> {
        let r = self.request(reqwest::Method::GET, &format!("/admin/api/resources/{}/banner", esc(id))).send().await.ok()?;
        if !r.status().is_success() {
            return None;
        }
        r.bytes().await.ok().map(|b| b.to_vec())
    }

    /// Пользователь по Telegram ID (точное совпадение) с привязанным устройством.
    pub async fn find_user(&self, telegram_id: i64) -> Result<Option<AdminUser>> {
        let users: Vec<AdminUser> = Self::read(self.request(reqwest::Method::GET, &format!("/admin/api/users?q={telegram_id}"))).await?;
        Ok(users.into_iter().find(|u| u.telegram_id == Some(telegram_id)))
    }

    /// Отвязать устройство пользователя (только Owner, сервер проверяет сам): сессии
    /// пользователя закрываются, аккаунт и подписка остаются.
    pub async fn unbind_device(&self, user_id: i64) -> Result<()> {
        Self::send(self.request(reqwest::Method::POST, &format!("/admin/api/users/{user_id}/unbind-device")).json(&serde_json::json!({}))).await.map(|_| ())
    }
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct AdminUserDevice {
    pub label: Option<String>,
    pub bound_at: String,
    pub last_seen_at: String,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct AdminUser {
    pub id: i64,
    pub telegram_id: Option<i64>,
    pub display_name: String,
    pub role: String,
    pub is_blocked: bool,
    pub status: String,
    pub device: Option<AdminUserDevice>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ответ /admin/api/users в том виде, в каком его собирает сервер.
    #[test]
    fn admin_user_reads_server_shape() {
        let json = r#"[{"id":7,"telegramId":555,"displayName":"@ivan","role":"User","isBlocked":false,"createdAt":"2026-11-01T10:00:00.0000000+00:00",
            "status":"Active","access":{"status":"Active"},"device":{"label":"Мой ПК","boundAt":"2026-11-02T10:00:00.0000000+00:00","lastSeenAt":"2026-11-29T09:00:00.0000000+00:00"}},
            {"id":8,"telegramId":null,"displayName":"dev","role":"Owner","isBlocked":true,"status":"Banned","device":null}]"#;
        let users: Vec<AdminUser> = serde_json::from_str(json).unwrap();
        assert_eq!(users[0].telegram_id, Some(555));
        assert_eq!(users[0].device.as_ref().unwrap().label.as_deref(), Some("Мой ПК"));
        assert!(users[0].device.as_ref().unwrap().bound_at.starts_with("2026-11-02"));
        assert_eq!(users[1].device, None);
        assert!(users[1].is_blocked);
    }
}
