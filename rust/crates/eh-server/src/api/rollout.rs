//! Управление раздачей обновлений: остановка распространения, проблемные версии,
//! стабильная версия и глобальный откат клиентов на стабильную версию.
//!
//! Сервер решает, что предлагать в `updates/check`, и подписывает политику отдельным
//! ключом (`update-policy-key.pem`). Клиент верит только подписи: даже подменив ответ
//! сервера, нельзя заставить его поставить что-то кроме подписанного релиза.
//!
//! Откат в два шага: «подготовить» (сервер сам находит релиз, берёт его SHA-256 и список
//! затронутых версий), затем «тестовый откат» для выбранных аккаунтов или «откатить для
//! всех» с подтверждением версией. Любое изменение увеличивает номер политики, пишется в
//! историю и в аудит; глобальный откат дополнительно сообщается владельцу в Telegram.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Extension, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use eh_shared::update_policy::{self, RollbackOrder, SignedPolicy, UpdatePolicy};
use eh_shared::SemVer;

use crate::app::{internal, json_response, message, ok_json, require_body, Shared};
use crate::auth::models::AuthSession;
use crate::storage::store::JsonFileStore;

pub const CHANNELS: [&str; 2] = ["stable", "beta"];
const MAX_HISTORY: usize = 500;
const MAX_REPORTS: usize = 5000;

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct BlockedVersion {
    pub version: String,
    pub reason: String,
    pub at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ActiveRollback {
    pub order: RollbackOrder,
    /// "test" — только `test_users`, "all" — для всех.
    pub scope: String,
    pub test_users: Vec<i64>,
    pub started_at: String,
    pub started_by: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ChannelState {
    pub paused: bool,
    pub pause_reason: String,
    pub blocked: Vec<BlockedVersion>,
    /// Версия, отмеченная владельцем как стабильная (кандидат для отката).
    pub stable_version: Option<String>,
    pub prepared: Option<RollbackOrder>,
    pub active: Option<ActiveRollback>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct AdminAction {
    pub at: String,
    pub actor: Option<i64>,
    pub channel: String,
    pub action: String,
    pub details: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ClientReport {
    pub at: String,
    pub user_id: i64,
    pub channel: String,
    pub order_id: Option<String>,
    /// "rollback" или "update".
    pub kind: String,
    pub from_version: String,
    pub to_version: String,
    /// started | succeeded | failed | refused
    pub status: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct RolloutState {
    pub seq: u64,
    /// Явные поля, а не словарь: файл хранится в PascalCase, ключи словаря исказились бы.
    pub stable: ChannelState,
    pub beta: ChannelState,
    pub history: Vec<AdminAction>,
    pub reports: Vec<ClientReport>,
}

impl RolloutState {
    pub fn channel(&self, name: &str) -> ChannelState {
        if name.eq_ignore_ascii_case("beta") { self.beta.clone() } else { self.stable.clone() }
    }

    fn channel_mut(&mut self, name: &str) -> &mut ChannelState {
        if name.eq_ignore_ascii_case("beta") { &mut self.beta } else { &mut self.stable }
    }

    fn record(&mut self, actor: Option<i64>, channel: &str, action: &str, details: String) {
        self.seq += 1;
        self.history.push(AdminAction { at: crate::time::now_o(), actor, channel: channel.into(), action: action.into(), details });
        if self.history.len() > MAX_HISTORY {
            let extra = self.history.len() - MAX_HISTORY;
            self.history.drain(..extra);
        }
    }
}

/// Хранилище и ключ подписи политики.
pub struct Rollout {
    store: JsonFileStore<RolloutState>,
    key: Option<p256::ecdsa::SigningKey>,
    /// Подписанные политики по (канал, адресат): новая подпись — только когда меняется
    /// содержание или подпись старше часа. Запрос клиента сам по себе не вызывает
    /// операцию с закрытым ключом, поэтому подпись нельзя «наблюдать» по времени массово.
    signed: std::sync::Mutex<std::collections::HashMap<(String, Option<i64>), (String, i64, SignedPolicy)>>,
    /// Ключ сервера совпадает с одним из вшитых в клиент: иначе клиенты политику отвергнут.
    pub key_trusted: bool,
}

impl Rollout {
    /// `trust_any_key` — только для тестового стенда (Development): там ключ свой, не вшитый.
    pub fn open(data_dir: &std::path::Path, key_file: Option<&std::path::Path>, trust_any_key: bool) -> Arc<Rollout> {
        let path = key_file.map(std::path::Path::to_path_buf).unwrap_or_else(|| data_dir.join("update-policy-key.pem"));
        let key = std::fs::read_to_string(&path).ok().and_then(|pem| match eh_shared::update_signature::private_key_from_pem(&pem) {
            Ok(k) => Some(k),
            Err(e) => {
                tracing::error!("Ключ политики обновлений {} не читается: {e}", path.display());
                None
            }
        });
        let key_trusted = (trust_any_key && key.is_some()) || key.as_ref().is_some_and(|k| {
            let public = eh_shared::update_signature::public_key_to_pem(k.verifying_key()).unwrap_or_default();
            let body = |pem: &str| pem.lines().filter(|l| !l.starts_with("-----")).collect::<String>();
            update_policy::TRUSTED_POLICY_KEYS.iter().any(|t| body(t) == body(&public))
        });
        if key.is_some() && !key_trusted {
            tracing::warn!("Ключ политики обновлений не совпадает с ключом, вшитым в клиент: откат работать не будет.");
        }
        Arc::new(Rollout { store: JsonFileStore::new(data_dir.join("update-policy.json")), key, key_trusted, signed: Default::default() })
    }

    pub fn has_key(&self) -> bool {
        self.key.is_some()
    }

    pub async fn state(&self) -> RolloutState {
        self.store.load().await.unwrap_or_default()
    }

    /// Политика для этого пользователя: тестовый откат виден только выбранным аккаунтам
    /// и подписывается на конкретный аккаунт.
    pub fn policy_for(state: &RolloutState, channel: &str, user_id: i64, now: i64) -> UpdatePolicy {
        let ch = state.channel(channel);
        let mut policy = UpdatePolicy {
            seq: state.seq,
            channel: channel.into(),
            issued_at: now,
            expires_at: now + update_policy::LIFETIME_SECONDS,
            audience: None,
            paused: ch.paused,
            blocked: ch.blocked.iter().map(|b| b.version.clone()).collect(),
            rollback: None,
        };
        if let Some(active) = &ch.active {
            match active.scope.as_str() {
                "all" => policy.rollback = Some(active.order.clone()),
                "test" if active.test_users.contains(&user_id) => {
                    policy.rollback = Some(active.order.clone());
                    policy.audience = Some(user_id);
                }
                _ => {}
            }
        }
        policy
    }

    pub fn sign(&self, policy: &UpdatePolicy) -> Option<SignedPolicy> {
        let key = self.key.as_ref()?;
        // Содержание без отметок времени: одинаковая политика переподписывается раз в час
        let content = serde_json::to_string(&UpdatePolicy { issued_at: 0, expires_at: 0, ..policy.clone() }).unwrap_or_default();
        let slot = (policy.channel.clone(), policy.audience);
        let mut cache = self.signed.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((c, at, signed)) = cache.get(&slot) {
            if *c == content && policy.issued_at - *at < 3600 {
                return Some(signed.clone());
            }
        }
        let signed = update_policy::sign(key, policy);
        // Персональных (тестовых) политик немного; кэш не растёт без предела
        if cache.len() > 1000 {
            cache.clear();
        }
        cache.insert(slot, (content, policy.issued_at, signed.clone()));
        Some(signed)
    }
}

/// Для `updates/check`: что можно предлагать пользователю в канале.
#[derive(Debug, Clone, Default)]
pub struct Offer {
    pub paused: bool,
    pub blocked: Vec<String>,
    /// Активный откат для этого пользователя: выше этой версии не предлагать.
    pub cap: Option<String>,
}

impl Offer {
    pub fn for_user(state: &RolloutState, channel: &str, user_id: i64) -> Offer {
        let ch = state.channel(channel);
        let cap = ch.active.as_ref().filter(|a| a.scope == "all" || a.test_users.contains(&user_id)).map(|a| a.order.target_version.clone());
        Offer { paused: ch.paused, blocked: ch.blocked.iter().map(|b| b.version.clone()).collect(), cap }
    }

    pub fn is_blocked(&self, version: &str) -> bool {
        let v = version.trim().trim_start_matches(['v', 'V']);
        self.blocked.iter().any(|b| SemVer::parse(b).zip(SemVer::parse(v)).map(|(a, c)| a == c).unwrap_or_else(|| b.trim_start_matches(['v', 'V']).eq_ignore_ascii_case(v)))
    }

    pub fn allows(&self, version: &str) -> bool {
        if self.paused || self.is_blocked(version) {
            return false;
        }
        match &self.cap {
            Some(cap) => !SemVer::is_newer(version.trim_start_matches(['v', 'V']), cap),
            None => true,
        }
    }
}

// ------------------------------------------------------------------------- маршруты

pub fn routes(state: &Shared) -> Router<Shared> {
    let admin = Router::new()
        .route("/admin/api/updates", get(overview))
        .route("/admin/api/updates/stable/installer-check", post(installer_check))
        .route("/admin/api/updates/{channel}/pause", post(pause))
        .route("/admin/api/updates/{channel}/block", post(block))
        .route("/admin/api/updates/{channel}/stable", post(mark_stable))
        .route("/admin/api/updates/{channel}/rollback/prepare", post(prepare))
        .route("/admin/api/updates/{channel}/rollback/test", post(start_test))
        .route("/admin/api/updates/{channel}/rollback/all", post(start_all))
        .route("/admin/api/updates/{channel}/rollback/cancel", post(cancel))
        .route_layer(middleware::from_fn_with_state(state.clone(), crate::auth::endpoints::require_owner));
    Router::new().route("/api/v1/updates/policy", get(policy)).route("/api/v1/updates/report", post(report)).merge(admin)
}

fn clean_channel(channel: &str) -> Option<&'static str> {
    CHANNELS.iter().copied().find(|c| c.eq_ignore_ascii_case(channel.trim()))
}

/// Та же проверка, что у кнопки бота, без отправки сообщений пользователям.
async fn installer_check(State(state): State<Shared>) -> Response {
    state.stable_installer.invalidate().await;
    match state.stable_installer.prepare().await {
        Ok(p) => ok_json(&json!({ "version": p.version, "installerName": p.name, "sha256": p.sha256, "sizeBytes": p.size, "url": p.url, "signatureVerified": true })),
        Err(e) => message(StatusCode::CONFLICT, e),
    }
}

/// Короткая строка без управляющих символов: в журнал и отчёты ничего лишнего.
fn clean_text(value: &str, max: usize) -> String {
    value.chars().filter(|c| !c.is_control()).take(max).collect::<String>().trim().to_string()
}

fn clean_version(value: &str) -> Option<String> {
    let v = value.trim().trim_start_matches(['v', 'V']);
    SemVer::parse(v).map(|s| s.to_string())
}

#[derive(Deserialize, Default)]
struct ChannelQuery {
    channel: Option<String>,
}

/// Подписанная политика для клиента. Без входа не выдаётся: она зависит от аккаунта.
async fn policy(State(state): State<Shared>, headers: HeaderMap, axum::extract::Query(q): axum::extract::Query<ChannelQuery>) -> Response {
    let session = match state.current_session(&headers).await {
        Ok(Some(s)) => s,
        Ok(None) => return message(StatusCode::UNAUTHORIZED, "Требуется вход в аккаунт."),
        Err(r) => return r,
    };
    let wanted = q.channel.as_deref().unwrap_or("stable");
    let Some(channel) = clean_channel(wanted) else { return message(StatusCode::UNPROCESSABLE_ENTITY, "Неизвестный канал обновлений.") };
    // Бета-политика — только тем, кому сервер выдал бету
    let channel = if channel == "beta" && !session.user.is_beta_tester { "stable" } else { channel };
    let st = state.rollout.state().await;
    let policy = Rollout::policy_for(&st, channel, session.user.id, chrono::Utc::now().timestamp());
    match state.rollout.sign(&policy) {
        Some(signed) => {
            let mut r = ok_json(&signed);
            r.headers_mut().insert(header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"));
            r
        }
        None => message(StatusCode::NOT_FOUND, "Политика обновлений на сервере не настроена."),
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ReportInput {
    channel: String,
    order_id: Option<String>,
    kind: String,
    from_version: String,
    to_version: String,
    status: String,
    error: Option<String>,
}

/// Итог обновления или отката с клиента: для статистики в админке.
async fn report(State(state): State<Shared>, headers: HeaderMap, body: Bytes) -> Response {
    let session = match state.current_session(&headers).await {
        Ok(Some(s)) => s,
        Ok(None) => return message(StatusCode::UNAUTHORIZED, "Требуется вход в аккаунт."),
        Err(r) => return r,
    };
    let input: ReportInput = match require_body(&body) {
        Ok(i) => i,
        Err(r) => return r,
    };
    let Some(channel) = clean_channel(&input.channel) else { return message(StatusCode::UNPROCESSABLE_ENTITY, "Неизвестный канал.") };
    if !matches!(input.kind.as_str(), "rollback" | "update") || !matches!(input.status.as_str(), "started" | "succeeded" | "failed" | "refused") {
        return message(StatusCode::UNPROCESSABLE_ENTITY, "Неизвестный тип или итог.");
    }
    let (Some(from), Some(to)) = (clean_version(&input.from_version), clean_version(&input.to_version)) else {
        return message(StatusCode::UNPROCESSABLE_ENTITY, "Версия не разбирается.");
    };
    let order_id = input.order_id.as_deref().map(|o| clean_text(o, 64)).filter(|o| !o.is_empty() && o.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
    let entry = ClientReport {
        at: crate::time::now_o(),
        user_id: session.user.id,
        channel: channel.into(),
        order_id,
        kind: input.kind,
        from_version: from,
        to_version: to,
        status: input.status,
        error: input.error.as_deref().map(|e| clean_text(e, 300)).filter(|e| !e.is_empty()),
    };
    let r = state
        .rollout
        .store
        .update(move |s| {
            s.reports.push(entry);
            if s.reports.len() > MAX_REPORTS {
                let extra = s.reports.len() - MAX_REPORTS;
                s.reports.drain(..extra);
            }
        })
        .await;
    match r {
        Ok(()) => crate::app::status_only(StatusCode::NO_CONTENT),
        Err(e) => internal(e),
    }
}

// ------------------------------------------------------------------------- админка

fn actor(session: &Option<AuthSession>) -> Option<i64> {
    session.as_ref().map(|s| s.user.id)
}

async fn releases_for(state: &Shared, channel: &str) -> Option<Vec<crate::api::updates::GitHubRelease>> {
    let (repo, token) = match channel {
        "beta" => (state.config.beta_repository.clone(), state.config.beta_repository_token.clone()),
        _ => (state.config.stable_repository.clone(), None),
    };
    if repo.trim().is_empty() {
        return Some(vec![]);
    }
    crate::api::updates::list_releases(&state.http, &state.config, &state.releases, &repo, token.as_deref()).await
}

#[derive(Default)]
struct OrderStats {
    started: usize,
    succeeded: usize,
    failed: usize,
    refused: usize,
    users: std::collections::BTreeSet<i64>,
}

fn stats_of(reports: &[ClientReport], channel: &str) -> Value {
    // Итог по последнему отчёту каждого пользователя в рамках команды
    let mut last: BTreeMap<(String, i64), &ClientReport> = BTreeMap::new();
    for r in reports.iter().filter(|r| r.channel == channel) {
        let key = r.order_id.clone().unwrap_or_else(|| format!("update:{}", r.to_version));
        last.insert((key, r.user_id), r);
    }
    let mut by: BTreeMap<String, OrderStats> = BTreeMap::new();
    for ((key, user), r) in last {
        let s = by.entry(key).or_default();
        s.users.insert(user);
        match r.status.as_str() {
            "started" => s.started += 1,
            "succeeded" => s.succeeded += 1,
            "failed" => s.failed += 1,
            _ => s.refused += 1,
        }
    }
    Value::Object(
        by.into_iter()
            .map(|(k, s)| (k, json!({ "users": s.users.len(), "inProgress": s.started, "succeeded": s.succeeded, "failed": s.failed, "refused": s.refused })))
            .collect(),
    )
}

async fn overview(State(state): State<Shared>) -> Response {
    let st = state.rollout.state().await;
    let mut channels = serde_json::Map::new();
    for channel in CHANNELS {
        let ch = st.channel(channel);
        let releases = releases_for(&state, channel).await;
        let offer = Offer { paused: ch.paused, blocked: ch.blocked.iter().map(|b| b.version.clone()).collect(), cap: ch.active.as_ref().filter(|a| a.scope == "all").map(|a| a.order.target_version.clone()) };
        let list: Vec<Value> = releases
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .filter(|r| r.draft != Some(true))
            .filter_map(|r| {
                let tag = r.tag_name.clone()?;
                let version = clean_version(&tag)?;
                Some(json!({
                    "tag": tag,
                    "version": version,
                    "prerelease": r.prerelease.unwrap_or(false),
                    "publishedAt": r.published_at,
                    "installable": crate::api::updates::is_installable(r),
                    "blocked": offer.is_blocked(&version),
                    "stable": ch.stable_version.as_deref() == Some(version.as_str()),
                }))
            })
            .collect();
        let offered = releases.as_deref().and_then(|r| crate::api::updates::latest_allowed(r, channel == "beta", &offer)).and_then(|r| r.tag_name.clone());
        let errors: Vec<&ClientReport> = st.reports.iter().rev().filter(|r| r.channel == channel && r.status == "failed").take(20).collect();
        channels.insert(
            channel.into(),
            json!({
                "state": ch,
                "releases": list,
                "releasesAvailable": releases.is_some(),
                "offered": offered,
                "stats": stats_of(&st.reports, channel),
                "errors": errors,
            }),
        );
    }
    let history: Vec<&AdminAction> = st.history.iter().rev().take(50).collect();
    json_response(
        StatusCode::OK,
        json!({
            "seq": st.seq,
            "keyConfigured": state.rollout.has_key(),
            "keyTrusted": state.rollout.key_trusted,
            "rollbackFloor": update_policy::ROLLBACK_FLOOR,
            "channels": channels,
            "history": history,
        }),
    )
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct PauseInput {
    paused: bool,
    reason: String,
}

async fn pause(State(state): State<Shared>, Extension(session): Extension<Option<AuthSession>>, Path(channel): Path<String>, body: Bytes) -> Response {
    let Some(channel) = clean_channel(&channel) else { return message(StatusCode::NOT_FOUND, "Неизвестный канал.") };
    let input: PauseInput = match require_body(&body) {
        Ok(i) => i,
        Err(r) => return r,
    };
    let reason = clean_text(&input.reason, 200);
    let who = actor(&session);
    let r = state
        .rollout
        .store
        .update(move |s| {
            let ch = s.channel_mut(channel);
            ch.paused = input.paused;
            ch.pause_reason = if input.paused { reason.clone() } else { String::new() };
            s.record(who, channel, if input.paused { "pause" } else { "resume" }, reason);
        })
        .await;
    match r {
        Ok(()) => message(StatusCode::OK, if input.paused { "Распространение остановлено." } else { "Распространение возобновлено." }),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct BlockInput {
    version: String,
    blocked: bool,
    reason: String,
}

async fn block(State(state): State<Shared>, Extension(session): Extension<Option<AuthSession>>, Path(channel): Path<String>, body: Bytes) -> Response {
    let Some(channel) = clean_channel(&channel) else { return message(StatusCode::NOT_FOUND, "Неизвестный канал.") };
    let input: BlockInput = match require_body(&body) {
        Ok(i) => i,
        Err(r) => return r,
    };
    let Some(version) = clean_version(&input.version) else { return message(StatusCode::UNPROCESSABLE_ENTITY, "Версия не разбирается.") };
    let reason = clean_text(&input.reason, 200);
    let who = actor(&session);
    let v = version.clone();
    let r = state
        .rollout
        .store
        .update(move |s| {
            let ch = s.channel_mut(channel);
            if ch.active.as_ref().is_some_and(|a| a.order.target_version == v) && input.blocked {
                return Err("Эта версия — цель активного отката: сначала отмените откат.");
            }
            ch.blocked.retain(|b| b.version != v);
            if input.blocked {
                ch.blocked.push(BlockedVersion { version: v.clone(), reason: reason.clone(), at: crate::time::now_o() });
            }
            s.record(who, channel, if input.blocked { "block" } else { "unblock" }, format!("{v} {reason}").trim().to_string());
            Ok(())
        })
        .await;
    match r {
        Ok(Ok(())) => message(StatusCode::OK, if input.blocked { format!("Версия {version} отмечена проблемной.") } else { format!("Версия {version} снова доступна.") }),
        Ok(Err(m)) => message(StatusCode::CONFLICT, m),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct StableInput {
    version: String,
}

async fn mark_stable(State(state): State<Shared>, Extension(session): Extension<Option<AuthSession>>, Path(channel): Path<String>, body: Bytes) -> Response {
    let Some(channel) = clean_channel(&channel) else { return message(StatusCode::NOT_FOUND, "Неизвестный канал.") };
    let input: StableInput = match require_body(&body) {
        Ok(i) => i,
        Err(r) => return r,
    };
    let Some(version) = clean_version(&input.version) else { return message(StatusCode::UNPROCESSABLE_ENTITY, "Версия не разбирается.") };
    state.releases.clear();
    let who = actor(&session);
    let v = version.clone();
    match state
        .rollout
        .store
        .update(move |s| {
            s.channel_mut(channel).stable_version = Some(v.clone());
            s.record(who, channel, "stable", v);
        })
        .await
    {
        Ok(()) => message(StatusCode::OK, format!("Стабильная версия: {version}.")),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct PrepareInput {
    target_tag: String,
    reason: String,
}

/// Подготовка отката: сервер сам находит релиз, его установщик и SHA-256 и составляет
/// список версий, с которых нужно уйти. Клиентам ничего не уходит до запуска.
async fn prepare(State(state): State<Shared>, Extension(session): Extension<Option<AuthSession>>, Path(channel): Path<String>, body: Bytes) -> Response {
    let Some(channel) = clean_channel(&channel) else { return message(StatusCode::NOT_FOUND, "Неизвестный канал.") };
    let input: PrepareInput = match require_body(&body) {
        Ok(i) => i,
        Err(r) => return r,
    };
    if !state.rollout.has_key() {
        return message(StatusCode::SERVICE_UNAVAILABLE, "На сервере нет ключа политики обновлений (update-policy-key.pem): откат невозможен.");
    }
    if !state.rollout.key_trusted {
        return message(StatusCode::SERVICE_UNAVAILABLE, "Ключ политики на сервере не совпадает с ключом в приложении: клиенты не примут откат.");
    }
    let reason = clean_text(&input.reason, 300);
    if reason.is_empty() {
        return message(StatusCode::UNPROCESSABLE_ENTITY, "Укажите причину отката: её увидят в истории.");
    }
    let Some(target) = clean_version(&input.target_tag) else { return message(StatusCode::UNPROCESSABLE_ENTITY, "Версия не разбирается.") };
    if SemVer::parse(&target).zip(SemVer::parse(update_policy::ROLLBACK_FLOOR)).is_some_and(|(t, f)| t < f) {
        return message(StatusCode::UNPROCESSABLE_ENTITY, format!("Откат ниже версии {} не поддерживается клиентами.", update_policy::ROLLBACK_FLOOR));
    }
    let st = state.rollout.state().await;
    if st.channel(channel).blocked.iter().any(|b| b.version == target) {
        return message(StatusCode::CONFLICT, "Целевая версия отмечена проблемной.");
    }
    let Some(releases) = releases_for(&state, channel).await else { return message(StatusCode::BAD_GATEWAY, "Не удалось получить список релизов.") };
    let Some(release) = releases.iter().find(|r| r.draft != Some(true) && r.tag_name.as_deref().and_then(clean_version).as_deref() == Some(target.as_str())) else {
        return message(StatusCode::NOT_FOUND, format!("Релиз {target} не найден в канале {channel}."));
    };
    if !crate::api::updates::is_installable(release) {
        return message(StatusCode::CONFLICT, "В релизе нет установщика, суммы или подписи: на него откатиться нельзя.");
    }
    let assets = release.assets.as_deref().unwrap_or(&[]);
    let installer = crate::api::updates::installer_asset(assets).and_then(|a| a.name.clone()).unwrap_or_default();
    if installer != update_policy::expected_installer_name(&target) {
        return message(StatusCode::CONFLICT, format!("Имя установщика «{installer}» не совпадает с версией {target}."));
    }
    let token = if channel == "beta" { state.config.beta_repository_token.clone() } else { None };
    let sha = match crate::api::updates::fetch_checksum(&state, assets, token.as_deref()).await {
        Some(s) => s,
        None => return message(StatusCode::BAD_GATEWAY, "Не удалось прочитать контрольную сумму установщика."),
    };
    let affected: Vec<String> = releases
        .iter()
        .filter(|r| r.draft != Some(true))
        .filter_map(|r| r.tag_name.as_deref().and_then(clean_version))
        .filter(|v| SemVer::is_newer(v, &target))
        .collect();
    if affected.is_empty() {
        return message(StatusCode::CONFLICT, format!("Новее {target} в канале нет версий: откатывать нечего."));
    }
    let seq = st.seq + 1;
    let order = RollbackOrder {
        id: format!("rb-{channel}-{seq}"),
        target_version: target.clone(),
        target_tag: release.tag_name.clone().unwrap_or_default(),
        installer_name: installer,
        installer_sha256: sha,
        affected,
        reason,
        test: false,
    };
    let who = actor(&session);
    let o = order.clone();
    match state
        .rollout
        .store
        .update(move |s| {
            s.channel_mut(channel).prepared = Some(o.clone());
            s.record(who, channel, "rollback.prepare", format!("{} → {} ({})", o.affected.join(", "), o.target_version, o.reason));
        })
        .await
    {
        Ok(()) => ok_json(&order),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct TestInput {
    user_ids: Vec<i64>,
}

async fn start_test(State(state): State<Shared>, Extension(session): Extension<Option<AuthSession>>, Path(channel): Path<String>, body: Bytes) -> Response {
    let Some(channel) = clean_channel(&channel) else { return message(StatusCode::NOT_FOUND, "Неизвестный канал.") };
    let input: TestInput = match require_body(&body) {
        Ok(i) => i,
        Err(r) => return r,
    };
    let mut users = input.user_ids.clone();
    users.sort_unstable();
    users.dedup();
    if users.is_empty() || users.len() > 50 {
        return message(StatusCode::UNPROCESSABLE_ENTITY, "Укажите от 1 до 50 тестовых аккаунтов.");
    }
    let who = actor(&session);
    let r = state
        .rollout
        .store
        .update(move |s| {
            let ch = s.channel_mut(channel);
            let Some(mut order) = ch.prepared.clone() else { return Err("Сначала подготовьте откат.") };
            if ch.active.as_ref().is_some_and(|a| a.scope == "all") {
                return Err("Откат для всех уже запущен.");
            }
            order.test = true;
            ch.active = Some(ActiveRollback { order: order.clone(), scope: "test".into(), test_users: users.clone(), started_at: crate::time::now_o(), started_by: who });
            s.record(who, channel, "rollback.test", format!("{} → {} для {:?}", order.id, order.target_version, users));
            Ok(order)
        })
        .await;
    match r {
        Ok(Ok(order)) => json_response(StatusCode::OK, json!({ "message": "Тестовый откат запущен.", "order": order })),
        Ok(Err(m)) => message(StatusCode::CONFLICT, m),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct AllInput {
    /// Подтверждение: целевая версия, набранная вручную.
    confirm: String,
}

async fn start_all(State(state): State<Shared>, Extension(session): Extension<Option<AuthSession>>, Path(channel): Path<String>, body: Bytes) -> Response {
    let Some(channel) = clean_channel(&channel) else { return message(StatusCode::NOT_FOUND, "Неизвестный канал.") };
    let input: AllInput = match require_body(&body) {
        Ok(i) => i,
        Err(r) => return r,
    };
    if !state.rollout.has_key() || !state.rollout.key_trusted {
        return message(StatusCode::SERVICE_UNAVAILABLE, "Ключ политики не настроен или не совпадает с приложением: откат невозможен.");
    }
    let confirm = clean_version(&input.confirm);
    let who = actor(&session);
    let r = state
        .rollout
        .store
        .update(move |s| {
            let ch = s.channel_mut(channel);
            let Some(mut order) = ch.prepared.clone() else { return Err("Сначала подготовьте откат.".to_string()) };
            if confirm.as_deref() != Some(order.target_version.as_str()) {
                return Err(format!("Для подтверждения введите целевую версию {} точно.", order.target_version));
            }
            order.test = false;
            ch.active = Some(ActiveRollback { order: order.clone(), scope: "all".into(), test_users: vec![], started_at: crate::time::now_o(), started_by: who });
            s.record(who, channel, "rollback.all", format!("{} → {} ({})", order.id, order.target_version, order.reason));
            Ok(order)
        })
        .await;
    match r {
        Ok(Ok(order)) => {
            if let Some(owner) = state.config.owner_telegram_id {
                let bot = state.telegram.clone();
                let text = format!(
                    "⚠️ Запущен глобальный откат Editor Helper ({channel}): {} → {}.\nПричина: {}\nЕсли это были не вы — сразу отмените откат в админке и закройте сессии.",
                    order.affected.join(", "),
                    order.target_version,
                    order.reason
                );
                tokio::spawn(async move {
                    let _ = bot.send_message(&owner.to_string(), &text, None).await;
                });
            }
            json_response(StatusCode::OK, json!({ "message": "Откат для всех запущен.", "order": order }))
        }
        Ok(Err(m)) => message(StatusCode::CONFLICT, m),
        Err(e) => internal(e),
    }
}

async fn cancel(State(state): State<Shared>, Extension(session): Extension<Option<AuthSession>>, Path(channel): Path<String>) -> Response {
    let Some(channel) = clean_channel(&channel) else { return message(StatusCode::NOT_FOUND, "Неизвестный канал.") };
    let who = actor(&session);
    match state
        .rollout
        .store
        .update(move |s| {
            let ch = s.channel_mut(channel);
            let had = ch.active.take().map(|a| a.order.id).or_else(|| ch.prepared.as_ref().map(|p| p.id.clone()));
            ch.prepared = None;
            s.record(who, channel, "rollback.cancel", had.clone().unwrap_or_default());
            had
        })
        .await
    {
        Ok(Some(id)) => message(StatusCode::OK, format!("Откат {id} отменён. Уже откатившиеся клиенты остаются на своей версии.")),
        Ok(None) => message(StatusCode::OK, "Отменять нечего."),
        Err(e) => internal(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Состояние переживает запись на диск (PascalCase) и чтение обратно без потерь.
    #[tokio::test]
    async fn state_survives_storage_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonFileStore::<RolloutState>::new(dir.path().join("update-policy.json"));
        let order = RollbackOrder { id: "rb-beta-2".into(), target_version: "0.6.0-beta.11".into(), installer_sha256: "ab".repeat(32), affected: vec!["0.6.0-beta.12".into()], ..Default::default() };
        store
            .update(|s| {
                s.beta.paused = true;
                s.beta.pause_reason = "x".into();
                s.beta.prepared = Some(order.clone());
                s.beta.active = Some(ActiveRollback { order: order.clone(), scope: "test".into(), test_users: vec![3], ..Default::default() });
                s.beta.blocked.push(BlockedVersion { version: "0.6.0-beta.12".into(), ..Default::default() });
                s.reports.push(ClientReport { user_id: 3, channel: "beta".into(), order_id: Some("rb-beta-2".into()), from_version: "1.0.0".into(), ..Default::default() });
                s.record(Some(1), "beta", "rollback.test", "d".into());
            })
            .await
            .unwrap();
        let back = JsonFileStore::<RolloutState>::new(dir.path().join("update-policy.json")).load().await.unwrap();
        assert_eq!(back.beta.prepared, Some(order.clone()));
        assert_eq!(back.beta.active.as_ref().unwrap().test_users, vec![3]);
        assert!(back.beta.paused && back.beta.blocked.len() == 1 && back.reports[0].order_id.is_some() && back.history.len() == 1 && back.seq == 1);
    }

    #[test]
    fn same_policy_is_not_signed_again_within_an_hour() {
        let dir = tempfile::tempdir().unwrap();
        let key = eh_shared::update_signature::generate_key();
        std::fs::write(dir.path().join("update-policy-key.pem"), eh_shared::update_signature::private_key_to_pem(&key).unwrap()).unwrap();
        let r = Rollout::open(dir.path(), None, true);
        let st = RolloutState { seq: 4, ..Default::default() };
        let a = r.sign(&Rollout::policy_for(&st, "beta", 1, 1000)).unwrap();
        let b = r.sign(&Rollout::policy_for(&st, "beta", 1, 1500)).unwrap();
        assert_eq!(a, b, "та же политика в течение часа — та же подпись");
        let c = r.sign(&Rollout::policy_for(&st, "beta", 1, 1000 + 3700)).unwrap();
        assert_ne!(a, c, "через час — свежая подпись");
        let changed = RolloutState { seq: 5, ..Default::default() };
        assert_ne!(r.sign(&Rollout::policy_for(&changed, "beta", 1, 1600)).unwrap().payload, a.payload, "изменение — сразу новая политика");
    }

    #[test]
    fn offer_respects_pause_block_and_cap() {
        let mut o = Offer::default();
        assert!(o.allows("v0.6.0-beta.12"));
        o.blocked = vec!["0.6.0-beta.12".into()];
        assert!(!o.allows("v0.6.0-beta.12") && o.allows("0.6.0-beta.11"));
        o.cap = Some("0.6.0-beta.10".into());
        assert!(!o.allows("0.6.0-beta.11") && o.allows("0.6.0-beta.10") && o.allows("0.6.0-beta.9"));
        o.paused = true;
        assert!(!o.allows("0.6.0-beta.9"));
    }

    #[test]
    fn test_rollback_is_personal() {
        let mut st = RolloutState { seq: 3, ..Default::default() };
        let order = RollbackOrder { id: "rb-beta-3".into(), target_version: "0.6.0-beta.11".into(), ..Default::default() };
        st.channel_mut("beta").active = Some(ActiveRollback { order: order.clone(), scope: "test".into(), test_users: vec![5], ..Default::default() });
        let mine = Rollout::policy_for(&st, "beta", 5, 100);
        assert_eq!((mine.rollback.as_ref(), mine.audience), (Some(&order), Some(5)));
        let other = Rollout::policy_for(&st, "beta", 6, 100);
        assert!(other.rollback.is_none() && other.audience.is_none());
        assert!(Offer::for_user(&st, "beta", 5).cap.is_some() && Offer::for_user(&st, "beta", 6).cap.is_none());
        assert_eq!(clean_text("a\u{0}b\nc", 10), "abc");
    }
}
