//! Сессия и вход через Telegram (перенос SessionService.cs). Токен хранится под DPAPI в
//! `session.bin`, список аккаунтов владельца — в `accounts.bin`: файлы те же, что у
//! C#-клиента, поэтому после перехода на новую версию входить заново не нужно.

use crate::lang::t;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::json::null_default;
use crate::platform::dpapi;

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionUser {
    pub id: i64,
    pub telegram_id: Option<i64>,
    #[serde(deserialize_with = "null_default")]
    pub display_name: String,
    #[serde(deserialize_with = "null_default")]
    pub role: String,
    pub is_blocked: bool,
    #[serde(deserialize_with = "null_default")]
    pub custom_roles: Vec<String>,
    pub is_beta_tester: bool,
    pub can_use_several_accounts: bool,
}

impl Default for SessionUser {
    fn default() -> Self {
        SessionUser {
            id: 0,
            telegram_id: None,
            display_name: String::new(),
            role: "User".into(),
            is_blocked: false,
            custom_roles: vec![],
            is_beta_tester: false,
            can_use_several_accounts: false,
        }
    }
}

impl SessionUser {
    /// Server-provided Telegram identity, never the internal Editor Helper user id.
    pub fn telegram_id_text(&self) -> Option<String> {
        self.telegram_id.filter(|id| *id > 0).map(|id| id.to_string())
    }

    /// Кастомные роли показываются вместо системной (только отображение).
    pub fn display_roles(&self) -> String {
        if self.custom_roles.is_empty() {
            self.role.clone()
        } else {
            self.custom_roles.join(" · ")
        }
    }
    pub fn is_owner(&self) -> bool {
        self.role.eq_ignore_ascii_case("Owner")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SavedAccount {
    pub user_id: i64,
    pub display_name: String,
    pub role: String,
    pub is_beta_tester: bool,
    pub custom_roles: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[derive(Default)]
pub struct SessionChallenge {
    pub request_id: String,
    pub expires_at: Option<String>,
    pub bot_username: Option<String>,
    pub code: Option<String>,
}

/// Состояние входа: waiting, confirm, number (нажать число в боте), confirmed, declined, expired.
#[derive(Debug, Clone, PartialEq)]
pub struct LoginStatus {
    pub status: String,
    pub number: Option<i32>,
    pub reason: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    /// Аккаунт привязан к другому устройству (409).
    #[error("{0}")]
    DeviceConflict(String),
    #[error("{0}")]
    Message(String),
}

/// Хранилище секретов: настоящие файлы под DPAPI или память (тесты).
pub trait SecretStore: Send + Sync {
    fn load(&self, name: &str) -> Option<Vec<u8>>;
    fn save(&self, name: &str, data: &[u8]);
    fn delete(&self, name: &str);
}

pub struct DpapiFiles;

impl SecretStore for DpapiFiles {
    fn load(&self, name: &str) -> Option<Vec<u8>> {
        let sealed = std::fs::read(crate::paths::user_data().join(name)).ok()?;
        dpapi::unprotect(&sealed).ok()
    }
    fn save(&self, name: &str, data: &[u8]) {
        if let Ok(sealed) = dpapi::protect(data) {
            let _ = std::fs::write(crate::paths::user_data().join(name), sealed);
        }
    }
    fn delete(&self, name: &str) {
        let _ = std::fs::remove_file(crate::paths::user_data().join(name));
    }
}

#[derive(Default)]
pub struct MemorySecrets(Mutex<std::collections::HashMap<String, Vec<u8>>>);

impl SecretStore for MemorySecrets {
    fn load(&self, name: &str) -> Option<Vec<u8>> {
        self.0.lock().unwrap().get(name).cloned()
    }
    fn save(&self, name: &str, data: &[u8]) {
        self.0.lock().unwrap().insert(name.into(), data.to_vec());
    }
    fn delete(&self, name: &str) {
        self.0.lock().unwrap().remove(name);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct StoredAccount {
    user_id: i64,
    display_name: String,
    role: String,
    is_beta_tester: bool,
    custom_roles: Vec<String>,
    token: String,
}

/// http разрешён только для своего же компьютера, иначе — только https.
/// Имя пользователя или бота Telegram: 5–32 символа, латиница, цифры и «_».
pub fn is_telegram_username(name: &str) -> bool {
    (5..=32).contains(&name.len()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Одна и та же точка назначения: схема, хост и порт (с портом по умолчанию).
pub fn same_origin(a: &str, b: &str) -> bool {
    match (url::Url::parse(a.trim()), url::Url::parse(b.trim())) {
        (Ok(x), Ok(y)) => {
            x.scheme().eq_ignore_ascii_case(y.scheme())
                && x.host_str().map(str::to_lowercase) == y.host_str().map(str::to_lowercase)
                && x.host_str().is_some()
                && x.port_or_known_default() == y.port_or_known_default()
        }
        _ => false,
    }
}

pub fn is_secure_url(url: &str) -> bool {
    let Ok(u) = url::Url::parse(url.trim()) else { return false };
    match u.scheme() {
        "https" => true,
        "http" => match u.host() {
            Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        },
        _ => false,
    }
}

pub struct SessionService {
    base_url: String,
    secure: bool,
    http: reqwest::Client,
    secrets: Arc<dyn SecretStore>,
    current: Mutex<Option<SessionUser>>,
    /// Serializes short state commits, never held over a network await.
    transition: Mutex<u64>,
    restricted: std::sync::atomic::AtomicBool,
    device_id: String,
    device_label: String,
}

async fn message_of(response: reqwest::Response, fallback: &str) -> String {
    let status = response.status().as_u16();
    let text = response.text().await.unwrap_or_default();
    serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| v.get("message").and_then(|m| m.as_str()).filter(|m| !m.is_empty()).map(str::to_string))
        .unwrap_or_else(|| format!("{fallback} (HTTP {status})"))
}

fn net(e: reqwest::Error) -> SessionError {
    let timeout = e.is_timeout();
    eh_shared::diagnostics::warn("auth.http", &e.without_url().to_string());
    SessionError::Message(if timeout {
        t("Сервер не ответил вовремя.", "The server did not respond in time.").into()
    } else {
        t("Не удалось связаться с сервером. Проверьте подключение.", "Could not reach the server. Check your connection.").into()
    })
}

impl SessionService {
    pub fn new(base_url: &str, secrets: Arc<dyn SecretStore>, device_id: String, device_label: String) -> Arc<SessionService> {
        let base = base_url.trim().trim_end_matches('/').to_string();
        Arc::new(SessionService {
            secure: is_secure_url(&base),
            base_url: base,
            http: reqwest::Client::builder().timeout(Duration::from_secs(20)).build().expect("http"),
            secrets,
            current: Mutex::new(None),
            transition: Mutex::new(0),
            restricted: std::sync::atomic::AtomicBool::new(false),
            device_id,
            device_label,
        })
    }

    /// Сессия этого компьютера: DPAPI-файлы и настоящий идентификатор устройства.
    pub fn system(base_url: &str) -> Arc<SessionService> {
        Self::new(base_url, Arc::new(DpapiFiles), crate::device::device_id(), crate::device::device_label())
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn current_user(&self) -> Option<SessionUser> {
        self.current.lock().unwrap().clone()
    }

    fn set_current(&self, user: Option<SessionUser>) {
        *self.current.lock().unwrap() = user;
    }

    fn snapshot(&self) -> (u64, Option<String>) {
        let generation = self.transition.lock().unwrap();
        (*generation, self.token())
    }

    fn apply_snapshot<T>(&self, snapshot: &(u64, Option<String>), apply: impl FnOnce() -> T) -> Option<T> {
        let generation = self.transition.lock().unwrap();
        if *generation != snapshot.0 || self.token() != snapshot.1 {
            return None;
        }
        Some(apply())
    }

    pub fn is_authenticated(&self) -> bool {
        !self.is_restricted() && self.current_user().is_some_and(|u| !u.is_blocked) && self.token().is_some()
    }

    pub fn is_restricted(&self) -> bool {
        self.restricted.load(std::sync::atomic::Ordering::Relaxed)
    }
    /// Проверка перед установкой и для живого окна. Сетевая ошибка не означает бан,
    /// но запуск новой защищённой операции без подтверждения запрещён.
    pub async fn ensure_access(&self) -> Result<(), String> {
        self.ensure_secure().map_err(|e| e.to_string())?;
        let snapshot = self.snapshot();
        let token = snapshot.1.clone().ok_or_else(|| t("Войдите через Telegram перед выполнением операции.", "Sign in with Telegram first.").to_string())?;
        let r = self
            .http
            .get(format!("{}/api/v1/auth/session", self.base_url))
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|_| t("Не удалось проверить доступ к аккаунту.", "Could not verify access to the account.").to_string())?;
        let status = r.status().as_u16();
        if status == 423 || status == 403 {
            self.apply_snapshot(&snapshot, || {
                self.restricted.store(true, std::sync::atomic::Ordering::Relaxed);
                self.set_current(None);
            });
            return Err(t(
                "Ваш доступ к Editor Helper ограничен. Для уточнения причины обратитесь в поддержку",
                "Your access to Editor Helper is restricted. Contact support to find out why",
            )
            .into());
        }
        if status == 401 {
            self.apply_snapshot(&snapshot, || {
                self.restricted.store(false, std::sync::atomic::Ordering::Relaxed);
                self.secrets.delete("session.bin");
                self.forget_token(&token);
                self.set_current(None);
            });
            return Err(t("Сессия отозвана. Войдите через Telegram заново.", "The session was revoked. Sign in with Telegram again.").into());
        }
        if !r.status().is_success() {
            return Err(t("Не удалось проверить доступ к аккаунту.", "Could not verify access to the account.").into());
        }
        let text = r.text().await.map_err(|_| t("Неверный ответ проверки доступа.", "Invalid access check response.").to_string())?;
        let user: SessionUser =
            crate::json::from_str_ci(&text).map_err(|_| t("Неверный ответ проверки доступа.", "Invalid access check response.").to_string())?;
        self.apply_snapshot(&snapshot, || {
            self.restricted.store(false, std::sync::atomic::Ordering::Relaxed);
            self.set_current(Some(user));
        })
        .ok_or_else(|| {
            t("Аккаунт изменился во время проверки доступа. Повторите операцию.", "The account changed during the access check. Try again.").to_string()
        })?;
        Ok(())
    }

    fn ensure_secure(&self) -> Result<(), SessionError> {
        if self.secure {
            Ok(())
        } else {
            Err(SessionError::Message(
                t(
                    "Адрес сервера должен начинаться с https:// (http допустим только для localhost).",
                    "The server address must start with https:// (http is allowed only for localhost).",
                )
                .into(),
            ))
        }
    }

    pub fn token(&self) -> Option<String> {
        let mut clear = self.secrets.load("session.bin")?;
        let token = String::from_utf8_lossy(&clear).to_string();
        dpapi::zero(&mut clear);
        (!token.trim().is_empty()).then_some(token)
    }

    fn save_token(&self, token: &str) {
        self.secrets.save("session.bin", token.as_bytes());
    }

    /// Заголовок авторизации для запросов к серверу. Токен уходит только на свой сервер
    /// (та же схема, хост и порт) и только по безопасному адресу: ссылка из ответа,
    /// ведущая на чужой хост, сессию не получит.
    pub fn authorize(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if !self.secure {
            return request;
        }
        let (client, built) = request.build_split();
        // Запрос не собрался (битый адрес): отправка всё равно завершится ошибкой, токен не нужен
        let Ok(mut built) = built else { return client.get("about:invalid") };
        eh_shared::diagnostics::debug("http", &format!("{} {}", built.method(), built.url().path()));
        if same_origin(built.url().as_str(), &self.base_url) {
            if let Some(t) = self.token() {
                if let Ok(mut v) = reqwest::header::HeaderValue::from_str(&format!("Bearer {t}")) {
                    v.set_sensitive(true);
                    built.headers_mut().insert(reqwest::header::AUTHORIZATION, v);
                }
            }
        }
        reqwest::RequestBuilder::from_parts(client, built)
    }

    /// Прямой контакт поддержки; старый параметр diagnostics не отправляется.
    pub async fn support_link(&self, diagnostics: Option<Value>) -> Result<String, SessionError> {
        let _ = diagnostics;
        Ok(eh_shared::links::SUPPORT_URL.into())
    }

    pub async fn start_telegram_login(&self) -> Result<SessionChallenge, SessionError> {
        eh_shared::diagnostics::info("auth", "Начат вход через Telegram");
        self.ensure_secure()?;
        let mut request = self
            .http
            .post(format!("{}/api/v1/auth/telegram/start", self.base_url))
            .json(&json!({ "deviceId": self.device_id, "deviceLabel": self.device_label }));
        if self.can_use_several_accounts() {
            // Stored role selects a proof candidate; only the server can authorize it.
            let owner = self
                .current_user()
                .filter(|u| u.is_owner())
                .and_then(|_| self.token())
                .or_else(|| self.load_accounts().into_iter().find(|a| a.role.eq_ignore_ascii_case("Owner")).map(|a| a.token));
            if let Some(owner) = owner {
                if let Ok(mut value) = reqwest::header::HeaderValue::from_str(&owner) {
                    value.set_sensitive(true);
                    request = request.header("X-Owner-Session", value);
                }
            }
        }
        let r = request.send().await.map_err(net)?;
        if !r.status().is_success() {
            return Err(SessionError::Message(message_of(r, t("Не удалось начать Telegram-вход.", "Could not start the Telegram sign-in.")).await));
        }
        r.json::<Value>()
            .await
            .ok()
            .and_then(|v| crate::json::from_str_ci(&v.to_string()).ok())
            .ok_or_else(|| SessionError::Message(t("Сервер вернул пустой запрос входа.", "The server returned an empty sign-in request.").into()))
    }

    pub async fn login_status(&self, request_id: &str) -> Result<LoginStatus, SessionError> {
        self.ensure_secure()?;
        let url =
            format!("{}/api/v1/auth/telegram/status/{}", self.base_url, percent_encoding::utf8_percent_encode(request_id, percent_encoding::NON_ALPHANUMERIC));
        let r = self.http.get(url).header("X-Device-Id", &self.device_id).send().await.map_err(net)?;
        if !r.status().is_success() {
            return Err(SessionError::Message(message_of(r, t("Не удалось проверить Telegram-вход.", "Could not check the Telegram sign-in.")).await));
        }
        let v: Value = r.json().await.map_err(net)?;
        Ok(LoginStatus {
            status: v.get("status").and_then(|s| s.as_str()).unwrap_or("unknown").to_string(),
            number: v.get("number").and_then(|n| n.as_i64()).map(|n| n as i32),
            reason: v.get("reason").and_then(|n| n.as_str()).map(str::to_string),
        })
    }

    pub async fn cancel_telegram_login(&self, request_id: &str) -> Result<(), SessionError> {
        self.ensure_secure()?;
        let r = self
            .http
            .post(format!("{}/api/v1/auth/telegram/cancel", self.base_url))
            .json(&json!({ "requestId": request_id, "deviceId": self.device_id }))
            .send()
            .await
            .map_err(net)?;
        if !r.status().is_success() {
            return Err(SessionError::Message(message_of(r, t("Не удалось отменить вход.", "Could not cancel the sign-in.")).await));
        }
        Ok(())
    }

    async fn finish(&self, r: reqwest::Response, fallback: &str, snapshot: (u64, Option<String>)) -> Result<SessionUser, SessionError> {
        eh_shared::diagnostics::debug("auth.http", &format!("Завершение входа: HTTP {}", r.status().as_u16()));
        if r.status().as_u16() == 409 {
            return Err(SessionError::DeviceConflict(
                message_of(r, t("Аккаунт привязан к другому компьютеру. Если вы сменили компьютер, напишите в поддержку @editorhelper_support и укажите свой Telegram ID — устройство отвяжут.", "The account is linked to another computer. If you changed computers, write to support @editorhelper_support with your Telegram ID — the device will be unlinked.")).await,
            ));
        }
        if !r.status().is_success() {
            return Err(SessionError::Message(message_of(r, fallback).await));
        }
        let v: Value = r.json().await.map_err(net)?;
        let token = v
            .get("token")
            .and_then(|t| t.as_str())
            .filter(|t| !t.is_empty())
            .ok_or_else(|| SessionError::Message(t("Сервер вернул пустую сессию.", "The server returned an empty session.").into()))?
            .to_string();
        let user: SessionUser = crate::json::from_str_ci(&v.get("user").cloned().unwrap_or(Value::Null).to_string())
            .map_err(|_| SessionError::Message(t("Сервер вернул пустую сессию.", "The server returned an empty session.").into()))?;
        let mut generation = self.transition.lock().unwrap();
        if *generation != snapshot.0 || self.token() != snapshot.1 {
            return Err(SessionError::Message(
                t("Аккаунт изменился во время входа. Повторите авторизацию.", "The account changed during sign-in. Sign in again.").into(),
            ));
        }
        *generation += 1;
        self.save_token(&token);
        self.set_current(Some(user.clone()));
        self.restricted.store(false, std::sync::atomic::Ordering::Relaxed);
        self.remember(&token, &user);
        eh_shared::diagnostics::info("auth", "Авторизация успешно завершена");
        Ok(user)
    }

    pub async fn complete_telegram_login(&self, request_id: &str) -> Result<SessionUser, SessionError> {
        eh_shared::diagnostics::info("auth", "Проверка подтверждения Telegram и привязки устройства");
        self.ensure_secure()?;
        let snapshot = self.snapshot();
        let r = self
            .http
            .post(format!("{}/api/v1/auth/telegram/complete", self.base_url))
            .json(&json!({ "requestId": request_id, "deviceId": self.device_id, "deviceLabel": self.device_label }))
            .send()
            .await
            .map_err(net)?;
        self.finish(r, t("Telegram-авторизация не подтверждена.", "The Telegram sign-in was not confirmed."), snapshot).await
    }

    pub async fn start_development_login(&self, display_name: &str) -> Result<SessionChallenge, SessionError> {
        self.ensure_secure()?;
        let r = self.http.post(format!("{}/api/v1/auth/dev/start", self.base_url)).json(&json!({ "displayName": display_name })).send().await.map_err(net)?;
        if !r.status().is_success() {
            return Err(SessionError::Message(message_of(r, t("Локальный Development-вход недоступен.", "Local Development sign-in is unavailable.")).await));
        }
        r.json::<Value>()
            .await
            .ok()
            .and_then(|v| crate::json::from_str_ci(&v.to_string()).ok())
            .ok_or_else(|| SessionError::Message(t("Сервер вернул пустой запрос входа.", "The server returned an empty sign-in request.").into()))
    }

    pub async fn complete_development_login(&self, request_id: &str, code: &str) -> Result<SessionUser, SessionError> {
        self.ensure_secure()?;
        let snapshot = self.snapshot();
        let r = self
            .http
            .post(format!("{}/api/v1/auth/dev/complete", self.base_url))
            .json(&json!({ "requestId": request_id, "code": code }))
            .send()
            .await
            .map_err(net)?;
        self.finish(r, t("Код Development-входа недействителен или истёк.", "The Development sign-in code is invalid or has expired."), snapshot).await
    }

    /// Проверка сохранённой сессии. Сервер недоступен — это не отзыв: токен остаётся.
    pub async fn restore(&self) -> Option<SessionUser> {
        eh_shared::diagnostics::info("auth", "Restore saved session");
        let snapshot = self.snapshot();
        let (true, Some(token)) = (self.secure, snapshot.1.as_deref()) else {
            eh_shared::diagnostics::debug("auth", "No saved session");
            return None;
        };
        let response = self.http.get(format!("{}/api/v1/auth/session", self.base_url)).bearer_auth(token).send().await;
        let status = response.as_ref().map(|r| r.status().as_u16()).unwrap_or(0);
        let user = match response {
            Ok(r) if r.status().is_success() => r.text().await.ok().and_then(|text| crate::json::from_str_ci::<SessionUser>(&text).ok()),
            _ => None,
        };
        // Итог восстановления — в журнал: без него не понять, почему пришлось входить заново
        let outcome = match (status, user.is_some()) {
            (_, true) => "Saved session restored".to_string(),
            (401, _) => "Saved session was rejected by the server (HTTP 401): sign-in required".to_string(),
            (403 | 423, _) => format!("Account access is restricted (HTTP {status})"),
            (0, _) => "Server is unreachable: saved session kept for the next attempt".to_string(),
            (s, _) => format!("Saved session not restored: unexpected response HTTP {s}"),
        };
        if user.is_some() {
            eh_shared::diagnostics::info("auth", &outcome);
        } else {
            eh_shared::diagnostics::warn("auth", &outcome);
        }
        self.apply_snapshot(&snapshot, || {
            if status == 401 {
                self.restricted.store(false, std::sync::atomic::Ordering::Relaxed);
                self.secrets.delete("session.bin");
                self.forget_token(token);
            } else if status == 423 || status == 403 {
                self.restricted.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            if let Some(user) = &user {
                self.restricted.store(false, std::sync::atomic::Ordering::Relaxed);
                self.remember(token, user);
            }
            self.set_current(user.clone());
            user
        })
        .flatten()
    }

    pub async fn logout(&self) {
        eh_shared::diagnostics::info("auth", "Sign out");
        // Clear locally before awaiting the server: a delayed response must not erase a newer login.
        let token = {
            let mut generation = self.transition.lock().unwrap();
            *generation += 1;
            let token = self.token();
            self.secrets.delete("session.bin");
            if let Some(token) = &token {
                self.forget_token(token);
            }
            self.set_current(None);
            self.restricted.store(false, std::sync::atomic::Ordering::Relaxed);
            token
        };
        if let (true, Some(token)) = (self.secure, token) {
            let _ = self.http.post(format!("{}/api/v1/auth/logout", self.base_url)).bearer_auth(token).send().await;
        }
    }

    /// Return from a sponsored account to its Owner only after a fresh server verification.
    pub async fn logout_to_saved_owner(&self) -> Option<SessionUser> {
        let owner = self
            .current_user()
            .filter(|user| !user.is_owner() && user.can_use_several_accounts)
            .and_then(|_| self.load_accounts().into_iter().find(|account| account.role.eq_ignore_ascii_case("Owner")))
            .map(|a| a.token);
        self.logout().await;
        if !self.secure {
            return None;
        }
        let snapshot = self.snapshot();
        if snapshot.1.is_some() {
            return None;
        }
        let token = owner?;
        let response = self.http.get(format!("{}/api/v1/auth/session", self.base_url)).bearer_auth(&token).send().await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        let user: SessionUser = crate::json::from_str_ci(&response.text().await.ok()?).ok()?;
        if !user.is_owner() || user.is_blocked {
            return None;
        }
        let mut generation = self.transition.lock().unwrap();
        if *generation != snapshot.0 || self.token() != snapshot.1 {
            return None;
        }
        *generation += 1;
        self.save_token(&token);
        self.set_current(Some(user.clone()));
        self.remember(&token, &user);
        Some(user)
    }

    // ------------------------------------------------------------ несколько аккаунтов

    fn load_accounts(&self) -> Vec<StoredAccount> {
        let Some(mut clear) = self.secrets.load("accounts.bin") else { return vec![] };
        // Обе версии пишут PascalCase: читаем как есть, без приведения имён
        let list = serde_json::from_slice::<Vec<StoredAccount>>(&clear).unwrap_or_default();
        dpapi::zero(&mut clear);
        list
    }

    fn save_accounts(&self, accounts: &[StoredAccount]) {
        if let Ok(mut clear) = serde_json::to_vec(accounts) {
            self.secrets.save("accounts.bin", &clear);
            dpapi::zero(&mut clear);
        }
    }

    fn remember(&self, token: &str, user: &SessionUser) {
        let mut accounts = self.load_accounts();
        accounts.retain(|a| a.user_id != user.id && a.token != token);
        // Без владельца на этом компьютере хранится только текущий вход
        if !user.is_owner() && !user.can_use_several_accounts {
            accounts.clear();
        }
        accounts.insert(
            0,
            StoredAccount {
                user_id: user.id,
                display_name: user.display_name.clone(),
                role: user.role.clone(),
                is_beta_tester: user.is_beta_tester,
                custom_roles: user.custom_roles.clone(),
                token: token.to_string(),
            },
        );
        self.save_accounts(&accounts);
    }

    fn forget_token(&self, token: &str) {
        let mut accounts = self.load_accounts();
        let before = accounts.len();
        accounts.retain(|a| a.token != token);
        if accounts.len() != before {
            self.save_accounts(&accounts);
        }
    }

    /// Несколько аккаунтов — инструмент владельца для проверки ролей.
    pub fn can_use_several_accounts(&self) -> bool {
        !self.is_restricted() && self.current_user().is_some_and(|u| u.can_use_several_accounts)
    }

    pub fn other_accounts(&self) -> Vec<SavedAccount> {
        if !self.can_use_several_accounts() {
            return vec![];
        }
        let current = self.current_user().map(|u| u.id);
        self.load_accounts()
            .into_iter()
            .filter(|a| Some(a.user_id) != current)
            .map(|a| SavedAccount {
                user_id: a.user_id,
                display_name: a.display_name,
                role: a.role,
                is_beta_tester: a.is_beta_tester,
                custom_roles: a.custom_roles,
            })
            .collect()
    }

    /// Переключение на сохранённый аккаунт; не вышло — остаётся прежний.
    pub async fn switch_to(&self, user_id: i64) -> Option<SessionUser> {
        if !self.can_use_several_accounts() {
            return None;
        }
        let target = self.load_accounts().into_iter().find(|a| a.user_id == user_id)?;
        let (revision, previous, previous_user) = {
            let mut generation = self.transition.lock().unwrap();
            let previous = self.token();
            let previous_user = self.current_user();
            *generation += 1;
            self.save_token(&target.token);
            self.set_current(None);
            (*generation, previous, previous_user)
        };
        if let Some(user) = self.restore().await {
            return Some(user);
        }
        let mut generation = self.transition.lock().unwrap();
        if *generation == revision {
            *generation += 1;
            match previous {
                Some(token) => self.save_token(&token),
                None => self.secrets.delete("session.bin"),
            }
            self.set_current(previous_user);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn telegram_identity_survives_restore_and_account_switch() {
        use axum::{http::HeaderMap, routing::get, Json, Router};
        let app = Router::new().route(
            "/api/v1/auth/session",
            get(|headers: HeaderMap| async move {
                let (id, telegram, role) = match headers.get("authorization").and_then(|h| h.to_str().ok()) {
                    Some("Bearer fixture-a") => (7, Some(4_503_599_627_370_495_i64), "Owner"),
                    Some("Bearer fixture-b") => (8, Some(1_234_567_890_123_i64), "User"),
                    _ => (9, None, "User"),
                };
                Json(json!({"id":id,"telegramId":telegram,"displayName":"fixture","role":role,"canUseSeveralAccounts":id==7 || id==8}))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let secrets = Arc::new(MemorySecrets::default());
        let first = SessionService::new(&base, secrets.clone(), "d".repeat(20), "fixture".into());
        first.save_token("fixture-a");
        assert_eq!(first.restore().await.unwrap().telegram_id_text().as_deref(), Some("4503599627370495"));
        drop(first);
        let reopened = SessionService::new(&base, secrets, "d".repeat(20), "fixture".into());
        assert_eq!(reopened.restore().await.unwrap().telegram_id_text().as_deref(), Some("4503599627370495"));
        reopened.save_token("fixture-b");
        assert_eq!(reopened.restore().await.unwrap().telegram_id_text().as_deref(), Some("1234567890123"));
        assert_eq!(reopened.switch_to(7).await.unwrap().telegram_id_text().as_deref(), Some("4503599627370495"));
        reopened.save_token("fixture-local");
        let local = reopened.restore().await.unwrap();
        assert_eq!(local.id, 9);
        assert_eq!(local.telegram_id_text(), None, "never show the internal user id");
        server.abort();
    }

    #[tokio::test]
    async fn live_access_restriction_preserves_credentials_but_revocation_removes_them() {
        use axum::{extract::State, routing::get, Json, Router};
        use std::sync::atomic::{AtomicU16, Ordering};
        let status = Arc::new(AtomicU16::new(200));
        let app = Router::new()
            .route(
                "/api/v1/auth/session",
                get(|State(status): State<Arc<AtomicU16>>| async move {
                    (
                        axum::http::StatusCode::from_u16(status.load(Ordering::Relaxed)).unwrap(),
                        Json(serde_json::json!({"id":7,"displayName":"fixture","role":"User","isBlocked":false})),
                    )
                }),
            )
            .with_state(status.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let secrets = Arc::new(MemorySecrets::default());
        let session = SessionService::new(&base, secrets.clone(), "d".repeat(20), "fixture".into());
        session.save_token("test-only-opaque-session");
        session.ensure_access().await.unwrap();
        assert!(session.is_authenticated());
        for code in [423, 403] {
            status.store(code, Ordering::Relaxed);
            assert!(session.ensure_access().await.is_err());
            assert!(session.is_restricted());
            assert!(!session.is_authenticated());
            assert!(session.token().is_some(), "IP restriction must not erase stored identity");
        }
        // An IP rule can be lifted without revoking this valid session.
        status.store(200, Ordering::Relaxed);
        session.ensure_access().await.unwrap();
        assert!(session.is_authenticated());
        assert!(!session.is_restricted());
        status.store(401, Ordering::Relaxed);
        assert!(session.ensure_access().await.is_err());
        assert!(!session.is_authenticated());
        assert!(!session.is_restricted());
        assert!(session.token().is_none());
        assert!(secrets.load("session.bin").is_none());
        server.abort();
    }

    #[test]
    fn secure_urls() {
        for ok in ["https://80.47.238.32", "http://localhost:5080", "http://127.0.0.1:5080", "http://[::1]:5"] {
            assert!(is_secure_url(ok), "{ok}");
        }
        for bad in ["http://80.47.238.32", "ftp://x", "", "localhost", "http://localhost.evil.com"] {
            assert!(!is_secure_url(bad), "{bad}");
        }
    }

    /// Токен сессии уходит только на свой сервер: ссылка на чужой хост (или тот же хост
    /// по другому порту и схеме) его не получает.
    #[test]
    fn token_goes_only_to_own_server() {
        let s = SessionService::new("https://eh.example:443", Arc::new(MemorySecrets::default()), "d".repeat(20), "pc".into());
        s.save_token("secret-session");
        let http = reqwest::Client::new();
        let auth = |url: &str| s.authorize(http.get(url)).build().unwrap().headers().get("authorization").map(|v| v.to_str().unwrap().to_string());
        assert_eq!(auth("https://eh.example/api/v1/resources/a/files/0").as_deref(), Some("Bearer secret-session"));
        assert_eq!(auth("https://EH.example:443/x").as_deref(), Some("Bearer secret-session"));
        for foreign in ["https://evil.example/x", "https://eh.example.evil.example/x", "https://eh.example:8443/x", "http://eh.example/x"] {
            assert_eq!(auth(foreign), None, "{foreign}");
        }
        // Небезопасный адрес сервера: токен не уходит вообще
        let plain = SessionService::new("http://eh.example", Arc::new(MemorySecrets::default()), "d".repeat(20), "pc".into());
        plain.save_token("t");
        assert!(plain.authorize(http.get("http://eh.example/x")).build().unwrap().headers().get("authorization").is_none());
        assert!(same_origin("https://a.b/x", "https://a.b:443/") && !same_origin("https://a.b", "not a url"));
        // Имя бота из ответа сервера не уводит ссылку t.me на чужой хост
        assert!(is_telegram_username("editor_helper_bot"));
        for bad in ["x@evil.example", "evil.example/", "a", "bot?start=1", "имябота", "a b c d e"] {
            assert!(!is_telegram_username(bad), "{bad}");
        }
    }

    /// Формат accounts.bin совпадает с C#: PascalCase-список.
    #[test]
    fn accounts_format_matches_csharp() {
        let s = SessionService::new("https://h", Arc::new(MemorySecrets::default()), "d".repeat(20), "pc".into());
        let csharp = br#"[{"UserId":2,"DisplayName":"@owner","Role":"Owner","IsBetaTester":true,"CustomRoles":["qa"],"Token":"T2"}]"#;
        s.secrets.save("accounts.bin", csharp);
        let accounts = s.load_accounts();
        assert_eq!(accounts[0].token, "T2");
        assert!(!s.can_use_several_accounts(), "cached Owner role cannot grant access");
        s.remember("T3", &SessionUser { id: 3, display_name: "u".into(), ..Default::default() });
        let raw = String::from_utf8(s.secrets.load("accounts.bin").unwrap()).unwrap();
        assert!(raw.contains("\"UserId\":3") && !raw.contains("\"Token\":\"T2\""), "{raw}");
        s.secrets.save("accounts.bin", csharp);
        let verified = SessionUser { id: 3, can_use_several_accounts: true, ..Default::default() };
        s.set_current(Some(verified.clone()));
        s.remember("T3", &verified);
        assert!(s.can_use_several_accounts());
        assert_eq!(s.other_accounts().len(), 1);
    }
}
