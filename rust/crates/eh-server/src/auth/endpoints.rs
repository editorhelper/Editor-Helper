//! Маршруты входа, сессии, избранного, пользователей и аудита (перенос AuthEndpoints.cs).

use axum::body::Bytes;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post, put};
use axum::{Extension, Router};
use chrono::Duration;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use super::models::*;
use crate::app::{internal, json_response, message, ok_json, parse_body, require_body, status_only, ClientInfo, Shared};
use crate::json_ci::null_default;

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct TelegramLoginStart {
    device_id: Option<String>,
    device_label: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct TelegramLoginComplete {
    #[serde(deserialize_with = "null_default")]
    request_id: String,
    device_id: Option<String>,
    device_label: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct TelegramLoginCancel {
    #[serde(deserialize_with = "null_default")]
    request_id: String,
    device_id: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct DevelopmentLogin {
    #[serde(deserialize_with = "null_default")]
    display_name: String,
    telegram_id: Option<i64>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct DevelopmentComplete {
    #[serde(deserialize_with = "null_default")]
    request_id: String,
    #[serde(deserialize_with = "null_default")]
    code: String,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct RoleInput {
    #[serde(deserialize_with = "null_default")]
    role: String,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct BlockInput {
    blocked: bool,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct BetaInput {
    allowed: bool,
}

/// DeviceId от клиента: 16–128 символов, буквы/цифры/«-_.». Мусор — не идентификатор.
pub fn clean_device_id(value: Option<&str>) -> Option<String> {
    let id = value?.trim();
    if id.len() < 16 || id.len() > 128 {
        return None;
    }
    id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')).then(|| id.to_string())
}

/// В базе хранится только SHA-256 идентификатора устройства.
pub fn device_identity_hash(device_id: &str) -> String {
    hex::encode_upper(Sha256::digest(device_id.as_bytes()))
}

fn valid_favorite_id(v: &str) -> bool {
    !v.is_empty() && v.chars().count() <= 160 && v.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn is_loopback(info: &ClientInfo) -> bool {
    info.ip.is_some_and(|i| i.is_loopback())
}

pub fn routes(state: &Shared) -> Router<Shared> {
    let users = Router::new()
        .route("/admin/api/users", get(list_users))
        .route("/admin/api/users/{id}/role", put(change_role))
        .route("/admin/api/users/{id}/beta", put(change_beta))
        .route("/admin/api/users/{id}/block", put(block_user))
        .route("/admin/api/users/{id}/unbind-device", post(unbind_device))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_owner));

    Router::new()
        .route("/api/v1/auth/dev/bootstrap-owner", post(dev_bootstrap_owner))
        .route("/api/v1/auth/telegram/start", post(telegram_start))
        .route("/api/v1/auth/telegram/status/{request_id}", get(telegram_status))
        .route("/api/v1/auth/telegram/complete", post(telegram_complete))
        .route("/api/v1/auth/telegram/cancel", post(telegram_cancel))
        .route("/api/v1/auth/dev/start", post(dev_start))
        .route("/api/v1/auth/dev/complete", post(dev_complete))
        .route("/api/v1/auth/session", get(session))
        .route("/api/v1/auth/logout", post(logout))
        .route("/api/v1/me/favorites", get(favorites))
        .route("/api/v1/me/favorites/{resource_id}", put(add_favorite).delete(remove_favorite))
        .route("/admin/api/audit", get(audit))
        .merge(users)
}

/// Проверка роли владельца для группы маршрутов админки. Для изменяющих запросов после
/// выполнения пишется запись аудита `admin.<метод>` с путём запроса.
pub async fn require_owner(State(state): State<Shared>, mut request: Request, next: Next) -> Response {
    let session = match state.current_session(request.headers()).await {
        Ok(s) => s,
        Err(r) => return r,
    };
    if let Some(session) = session.as_ref().filter(|s| s.user.role == UserRole::Owner) {
        let method = request.method().clone();
        let path = request.uri().path().to_string();
        let user_id = session.user.id;
        request.extensions_mut().insert(Some(session.clone()));
        let response = next.run(request).await;
        if method != Method::GET && method != Method::HEAD {
            let action = format!("admin.{}", method.as_str().to_lowercase());
            let _ = state.identity.run(move |s| s.add_audit(Some(user_id), &action, Some(&path), None)).await;
        }
        return response;
    }
    if session.is_none() && state.legacy_admin_allowed(request.headers()) {
        request.extensions_mut().insert(None::<AuthSession>);
        return next.run(request).await;
    }
    message(if session.is_none() { StatusCode::UNAUTHORIZED } else { StatusCode::FORBIDDEN }, "Требуется соответствующая роль.")
}

async fn dev_bootstrap_owner(State(state): State<Shared>, Extension(info): Extension<ClientInfo>, headers: HeaderMap, body: Bytes) -> Response {
    let input: DevelopmentLogin = match require_body(&body) {
        Ok(i) => i,
        Err(r) => return r,
    };
    if !state.config.is_development || !state.config.enable_development_login || !is_loopback(&info) {
        return status_only(StatusCode::NOT_FOUND);
    }
    if !state.legacy_admin_allowed(&headers) {
        return status_only(StatusCode::UNAUTHORIZED);
    }
    if input.display_name.trim().is_empty() {
        return message(StatusCode::UNPROCESSABLE_ENTITY, "Укажите имя владельца.");
    }
    let owner = state.config.owner_telegram_id;
    let name = input.display_name.clone();
    match state.identity.run(move |s| s.bootstrap_owner(&name, owner)).await {
        Ok((true, id)) => json_response(
            StatusCode::CREATED,
            json!({ "userId": id, "message": "Owner создан. Удалите legacy-токен и сохраните его только в серверных секретах." }),
        ),
        Ok(_) => message(StatusCode::CONFLICT, "Owner уже настроен."),
        Err(e) => internal(e),
    }
}

async fn telegram_start(State(state): State<Shared>, Extension(info): Extension<ClientInfo>, headers: HeaderMap, body: Bytes) -> Response {
    let input: Option<TelegramLoginStart> = match parse_body(&body) {
        Ok(i) => i,
        Err(r) => return r,
    };
    if state.config.telegram_token.is_none() {
        return message(StatusCode::SERVICE_UNAVAILABLE, "Telegram bot is not configured.");
    }
    let input = input.unwrap_or_default();
    // Вход всегда привязан к устройству, которое его начало
    let Some(device_id) = clean_device_id(input.device_id.as_deref()) else {
        return message(StatusCode::UNPROCESSABLE_ENTITY, "Эта версия Editor Helper не поддерживает безопасный вход. Обновите приложение.");
    };
    let hash = device_identity_hash(&device_id);
    let label = input.device_label.clone();
    let ip = info.ip.map(|i| i.to_string());
    let owner = headers.get("X-Owner-Session").and_then(|v| v.to_str().ok()).map(str::to_owned);
    match state
        .identity
        .run(move |s| {
            let ch = s.start_telegram_auth(Duration::minutes(5), &hash, label.as_deref(), ip.as_deref())?;
            if let Some(owner) = owner {
                if !s.sponsor_challenge(&ch.request_id, &hash, &owner)? {
                    s.cancel_telegram_challenge(&ch.request_id, &hash)?;
                    return Ok(None);
                }
            }
            Ok(Some(ch))
        })
        .await
    {
        Ok(Some(ch)) => json_response(
            StatusCode::OK,
            json!({ "requestId": ch.request_id, "expiresAt": crate::time::format_json(ch.expires_at), "botUsername": state.config.telegram_bot_username }),
        ),
        Ok(None) => message(StatusCode::FORBIDDEN, "Мультиаккаунт доступен только с действующей сессией Owner на этом устройстве."),
        Err(e) => internal(e),
    }
}

async fn telegram_status(State(state): State<Shared>, Path(request_id): Path<String>, headers: HeaderMap) -> Response {
    let device = clean_device_id(headers.get("X-Device-Id").and_then(|v| v.to_str().ok()));
    let state_row = match device {
        None => None,
        Some(d) => {
            let hash = device_identity_hash(&d);
            match state.identity.run(move |s| s.get_telegram_login_state(&request_id, &hash)).await {
                Ok(s) => s,
                Err(e) => return internal(e),
            }
        }
    };
    match state_row {
        None => json_response(StatusCode::OK, json!({ "status": "expired" })),
        Some(s) => json_response(
            StatusCode::OK,
            json!({ "status": s.status, "number": s.number, "reason": s.reason, "expiresAt": crate::time::format_json(s.expires_at) }),
        ),
    }
}

/// Сообщение владельцу о входе или попытке входа; в фоне, чтобы Telegram не тормозил вход.
fn alert_owner(state: &Shared, owner: i64, text: String) {
    let bot = state.telegram.clone();
    tokio::spawn(async move {
        let markup = json!({ "inline_keyboard": [[{ "text": "🚨 Закрыть все мои сессии", "callback_data": "ownerpanic" }]] });
        let _ = bot.send_message(&owner.to_string(), &text, Some(markup)).await;
    });
}

async fn telegram_complete(State(state): State<Shared>, Extension(info): Extension<ClientInfo>, body: Bytes) -> Response {
    let input: TelegramLoginComplete = match require_body(&body) {
        Ok(i) => i,
        Err(r) => return r,
    };
    let Some(device_id) = clean_device_id(input.device_id.as_deref()) else {
        return message(StatusCode::UNPROCESSABLE_ENTITY, "Не удалось определить устройство. Обновите Editor Helper.");
    };
    let device_hash = device_identity_hash(&device_id);
    let rid = input.request_id.clone();
    let confirmed = match state.identity.run(move |s| s.get_confirmed_login(&rid)).await {
        Ok(c) => c,
        Err(e) => return internal(e),
    };
    let Some(confirmed) = confirmed.filter(|c| super::identity::same_hash(c.device_hash.as_deref(), Some(&device_hash))) else {
        return message(StatusCode::UNAUTHORIZED, "Подтверждение не получено, истекло или уже использовано.");
    };
    // Второй замок: подписку проверяем и здесь, на случай если её сняли после подтверждения
    if let Some(channel) = state.config.telegram_channel.as_deref() {
        match state.telegram.get_chat_member_strict(channel, confirmed.telegram_id).await {
            Err(_) => return message(StatusCode::SERVICE_UNAVAILABLE, "Не удалось завершить вход. Повторите попытку через минуту."),
            Ok(m) if !m.has_active_membership() => return message(StatusCode::UNAUTHORIZED, "Вход не подтверждён. Завершите его в Telegram."),
            Ok(_) => {}
        }
    }
    let owner = state.config.owner_telegram_id;
    let rid = input.request_id.clone();
    let hash = device_hash.clone();
    let label = input.device_label.clone();
    let outcome = match state.identity.run(move |s| s.complete_telegram_auth(&rid, owner, Some(&hash), label.as_deref())).await {
        Ok(o) => o,
        Err(e) => return internal(e),
    };
    let is_owner_account = owner == Some(confirmed.telegram_id);
    let label_text = match input.device_label.as_deref().filter(|l| !l.trim().is_empty()) {
        None => "не указано".to_string(),
        Some(l) => l.chars().filter(|c| !c.is_control()).take(60).collect(),
    };
    let ip = info.ip.map(|i| i.to_string()).unwrap_or_default();
    let place = format!("IP {ip}, устройство: {label_text}");
    match outcome {
        TelegramAuthOutcome::NeedDevice => message(StatusCode::UNPROCESSABLE_ENTITY, "Не удалось определить устройство. Обновите Editor Helper."),
        TelegramAuthOutcome::Conflict(b) => {
            if is_owner_account {
                alert_owner(&state, confirmed.telegram_id, format!("🚫 Попытка входа в аккаунт владельца с другого устройства заблокирована.\n{place}"));
            }
            json_response(
                StatusCode::CONFLICT,
                json!({
                    // Сам пользователь устройство не отвязывает — только владелец по обращению в поддержку
                    "message": "Аккаунт уже привязан к другому компьютеру. Если вы сменили компьютер, напишите в поддержку @editorhelper_support и укажите свой Telegram ID — устройство отвяжут, после этого войдите снова.",
                    "boundAt": crate::time::format_json(b.bound_at),
                    "lastSeenAt": crate::time::format_json(b.last_seen_at),
                    "deviceLabel": b.device_label
                }),
            )
        }
        TelegramAuthOutcome::Session(session) => {
            if session.user.role == UserRole::Owner {
                let when = chrono::Utc::now().format("%Y-%m-%d %H:%M");
                alert_owner(
                    &state,
                    confirmed.telegram_id,
                    format!("🔐 Вход в админку Editor Helper.\n{place}\nВремя (UTC): {when}\nЕсли это были не вы, закройте все сессии кнопкой ниже."),
                );
            }
            login_response(&state, session).await
        }
        TelegramAuthOutcome::Failed => message(StatusCode::UNAUTHORIZED, "Сессия уже использована или истекла."),
    }
}

async fn telegram_cancel(State(state): State<Shared>, body: Bytes) -> Response {
    let input: TelegramLoginCancel = match require_body(&body) {
        Ok(i) => i,
        Err(r) => return r,
    };
    if let Some(device) = clean_device_id(input.device_id.as_deref()) {
        let hash = device_identity_hash(&device);
        let rid = input.request_id.clone();
        if let Err(e) = state.identity.run(move |s| s.cancel_telegram_challenge(&rid, &hash)).await {
            return internal(e);
        }
    }
    status_only(StatusCode::NO_CONTENT)
}

async fn dev_start(State(state): State<Shared>, body: Bytes) -> Response {
    let input: DevelopmentLogin = match require_body(&body) {
        Ok(i) => i,
        Err(r) => return r,
    };
    if !state.config.is_development || !state.config.enable_development_login {
        return status_only(StatusCode::NOT_FOUND);
    }
    if input.display_name.trim().is_empty() {
        return message(StatusCode::UNPROCESSABLE_ENTITY, "Укажите имя тестового пользователя.");
    }
    let name = input.display_name.clone();
    match state.identity.run(move |s| s.start_development_login(&name, Duration::minutes(5))).await {
        Ok(r) => ok_json(&r),
        Err(e) => internal(e),
    }
}

async fn dev_complete(State(state): State<Shared>, body: Bytes) -> Response {
    let input: DevelopmentComplete = match require_body(&body) {
        Ok(i) => i,
        Err(r) => return r,
    };
    if !state.config.is_development || !state.config.enable_development_login {
        return status_only(StatusCode::NOT_FOUND);
    }
    match state.identity.run(move |s| s.complete_development_login(&input.request_id, &input.code)).await {
        Ok(Some(r)) => login_response(&state, r).await,
        Ok(None) => message(StatusCode::UNAUTHORIZED, "Код недействителен или уже использован."),
        Err(e) => internal(e),
    }
}

async fn login_response(state: &Shared, result: LoginResult) -> Response {
    let token = result.token.clone();
    match state.identity.run(move |store| store.can_use_several_accounts(&token)).await {
        Ok(allowed) => {
            let mut value = serde_json::to_value(&result).expect("login JSON");
            value["user"]["canUseSeveralAccounts"] = json!(allowed);
            ok_json(&value)
        }
        Err(error) => internal(error),
    }
}

async fn session(State(state): State<Shared>, headers: HeaderMap) -> Response {
    match state.current_session(&headers).await {
        Ok(Some(s)) => {
            let token = s.token.clone();
            match state.identity.run(move |store| store.can_use_several_accounts(&token)).await {
                Ok(allowed) => {
                    let mut value = serde_json::to_value(&s.user).expect("user JSON");
                    value["canUseSeveralAccounts"] = json!(allowed);
                    ok_json(&value)
                }
                Err(e) => internal(e),
            }
        }
        Ok(None) => status_only(StatusCode::UNAUTHORIZED),
        Err(r) => r,
    }
}

async fn logout(State(state): State<Shared>, headers: HeaderMap) -> Response {
    let Some(token) = crate::app::bearer_token(&headers) else { return status_only(StatusCode::UNAUTHORIZED) };
    match state.identity.run(move |s| s.revoke_session(&token)).await {
        Ok(()) => status_only(StatusCode::NO_CONTENT),
        Err(e) => internal(e),
    }
}

async fn favorites(State(state): State<Shared>, headers: HeaderMap) -> Response {
    let s = match state.current_session(&headers).await {
        Ok(Some(s)) => s,
        Ok(None) => return status_only(StatusCode::UNAUTHORIZED),
        Err(r) => return r,
    };
    match state.identity.run(move |st| st.get_favorites(s.user.id)).await {
        Ok(f) => ok_json(&f),
        Err(e) => internal(e),
    }
}

async fn change_favorite(state: Shared, headers: HeaderMap, resource_id: String, add: bool) -> Response {
    let s = match state.current_session(&headers).await {
        Ok(Some(s)) => s,
        Ok(None) => return status_only(StatusCode::UNAUTHORIZED),
        Err(r) => return r,
    };
    if !valid_favorite_id(&resource_id) {
        return message(StatusCode::UNPROCESSABLE_ENTITY, "Недопустимый идентификатор избранного.");
    }
    let r = state.identity.run(move |st| st.mutate_favorite_checked(&s.token, &resource_id, add)).await;
    match r {
        Ok(true) => status_only(StatusCode::NO_CONTENT),
        Ok(false) => status_only(StatusCode::UNAUTHORIZED),
        Err(e) => internal(e),
    }
}

async fn add_favorite(State(state): State<Shared>, Path(resource_id): Path<String>, headers: HeaderMap) -> Response {
    change_favorite(state, headers, resource_id, true).await
}

async fn remove_favorite(State(state): State<Shared>, Path(resource_id): Path<String>, headers: HeaderMap) -> Response {
    change_favorite(state, headers, resource_id, false).await
}

async fn audit(State(state): State<Shared>, headers: HeaderMap) -> Response {
    let session = match state.current_session(&headers).await {
        Ok(s) => s,
        Err(r) => return r,
    };
    if session.map(|s| s.user.role) != Some(UserRole::Owner) && !state.legacy_admin_allowed(&headers) {
        return status_only(StatusCode::UNAUTHORIZED);
    }
    match state.identity.run(|s| s.list_audit()).await {
        Ok(a) => ok_json(&a),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize)]
struct UsersQuery {
    q: Option<String>,
}

async fn list_users(State(state): State<Shared>, Extension(session): Extension<Option<AuthSession>>, Query(q): Query<UsersQuery>) -> Response {
    if session.is_none() {
        return status_only(StatusCode::UNAUTHORIZED);
    }
    match state
        .identity
        .run(move |s| {
            let users = s.list_users(q.q.as_deref())?;
            let access = s.admin_access_states(&users.iter().map(|u| u.id).collect::<Vec<_>>())?;
            // Привязанное устройство: название и даты (хэш устройства наружу не отдаётся)
            let mut devices = std::collections::HashMap::new();
            for u in &users {
                if let Some(d) = s.get_device(u.id)? {
                    devices.insert(u.id, json!({ "label": d.device_label, "boundAt": crate::time::format_json(d.bound_at), "lastSeenAt": crate::time::format_json(d.last_seen_at) }));
                }
            }
            Ok(users
                .into_iter()
                .map(|u| {
                    let a = access.get(&u.id).cloned().unwrap_or_else(|| super::access::AccessState {
                        status: if u.is_blocked { super::access::UserStatus::Banned } else { super::access::UserStatus::Active },
                        ..Default::default()
                    });
                    let device = devices.remove(&u.id).unwrap_or(serde_json::Value::Null);
                    let mut v = serde_json::to_value(u).unwrap();
                    v["status"] = json!(a.status);
                    v["isBlocked"] = json!(a.status != super::access::UserStatus::Active);
                    v["access"] = json!(a);
                    v["device"] = device;
                    v
                })
                .collect::<Vec<_>>())
        })
        .await
    {
        Ok(u) => ok_json(&u),
        Err(e) => internal(e),
    }
}

fn parse_long(id: &str) -> Option<i64> {
    id.parse().ok()
}

async fn admin_change(
    state: Shared,
    session: Option<AuthSession>,
    id: String,
    op: impl FnOnce(&super::identity::IdentityStore, i64, i64) -> anyhow::Result<Outcome> + Send + 'static,
    extra: Option<serde_json::Value>,
) -> Response {
    let Some(target) = parse_long(&id) else { return status_only(StatusCode::NOT_FOUND) };
    let Some(session) = session else { return status_only(StatusCode::UNAUTHORIZED) };
    let actor = session.user.id;
    match state.identity.run(move |s| op(s, actor, target)).await {
        Ok((true, text)) => {
            let mut body = json!({ "message": text });
            if let Some(serde_json::Value::Object(map)) = extra {
                for (k, v) in map {
                    body[k] = v;
                }
            }
            json_response(StatusCode::OK, body)
        }
        Ok((false, text)) => message(StatusCode::FORBIDDEN, text),
        Err(e) => internal(e),
    }
}

async fn change_role(State(state): State<Shared>, Extension(session): Extension<Option<AuthSession>>, Path(id): Path<String>, body: Bytes) -> Response {
    let input: RoleInput = match require_body(&body) {
        Ok(i) => i,
        Err(r) => return r,
    };
    if parse_long(&id).is_none() {
        return status_only(StatusCode::NOT_FOUND);
    }
    if session.is_none() {
        return status_only(StatusCode::UNAUTHORIZED);
    }
    let Some(role) = UserRole::parse(&input.role) else { return message(StatusCode::UNPROCESSABLE_ENTITY, "Неизвестная роль.") };
    admin_change(state, session, id, move |s, a, t| s.change_role(a, t, role), None).await
}

async fn change_beta(State(state): State<Shared>, Extension(session): Extension<Option<AuthSession>>, Path(id): Path<String>, body: Bytes) -> Response {
    let input: BetaInput = match require_body(&body) {
        Ok(i) => i,
        Err(r) => return r,
    };
    let allowed = input.allowed;
    admin_change(state, session, id, move |s, a, t| s.change_beta_access(a, t, allowed), Some(json!({ "allowed": allowed }))).await
}

/// Отвязка устройства пользователя — только владелец с настоящей сессией (ключ старой
/// админки не подходит: в журнале должен быть человек). Роль проверяется и здесь
/// (require_owner), и в хранилище по базе. Аккаунт, подписка, блокировка и настройки
/// не меняются; сессии пользователя закрываются, запись — в журнал аудита.
async fn unbind_device(State(state): State<Shared>, Extension(session): Extension<Option<AuthSession>>, Path(id): Path<String>) -> Response {
    if session.as_ref().is_none_or(|s| s.user.role != UserRole::Owner) {
        return message(StatusCode::FORBIDDEN, "Отвязать устройство может только владелец.");
    }
    admin_change(state, session, id, |s, a, t| s.unbind_device_by_owner(a, t), None).await
}

async fn block_user(State(state): State<Shared>, Extension(session): Extension<Option<AuthSession>>, Path(id): Path<String>, body: Bytes) -> Response {
    let input: BlockInput = match require_body(&body) {
        Ok(i) => i,
        Err(r) => return r,
    };
    let blocked = input.blocked;
    admin_change(state, session, id, move |s, a, t| s.set_blocked(a, t, blocked), None).await
}
