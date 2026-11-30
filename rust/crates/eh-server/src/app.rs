//! Сборка веб-приложения: состояние, промежуточные слои и маршруты. Вынесено из main,
//! чтобы тесты поднимали такой же сервер в своём процессе.
//!
//! Порядок слоёв как у C#-сервера: доверенный прокси → заголовки безопасности →
//! ограничение админки по сети → лимиты размера тела → лимиты частоты → маршруты.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::Router;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};

use crate::api::rate_limit::RateLimiter;
use crate::api::updates::ReleaseCache;
use crate::auth::identity::IdentityStore;
use crate::auth::models::AuthSession;
use crate::config::ServerConfig;
use crate::sources::FileSourceResolver;
use crate::storage::CatalogRepository;
use crate::telegram::bot_api::BotApi;
use crate::telegram::posts::PostStore;

pub struct AppState {
    pub diagnostics: Arc<crate::diagnostics::Diagnostics>,
    pub config: Arc<ServerConfig>,
    pub identity: Arc<IdentityStore>,
    pub catalog: Arc<CatalogRepository>,
    pub sources: Arc<FileSourceResolver>,
    /// Бот для оповещений и проверки подписки (токен может быть пустым).
    pub telegram: Arc<BotApi>,
    pub posts: Arc<dyn PostStore>,
    pub limiter: RateLimiter,
    pub releases: ReleaseCache,
    pub admin_page: Option<String>,
    pub http: reqwest::Client,
    pub autoimport: Arc<crate::autoimport::AutoImport>,
    pub rollout: Arc<crate::api::rollout::Rollout>,
    pub stable_installer: Arc<crate::telegram::releases::StableInstallerService>,
}

pub type Shared = Arc<AppState>;

/// Адрес и схема клиента с учётом доверенного прокси.
#[derive(Debug, Clone, Copy)]
pub struct ClientInfo {
    pub ip: Option<IpAddr>,
    pub https: bool,
}

// ---------------------------------------------------------------- ответы

/// JSON-ответ как у ASP.NET: тот же Content-Type с charset.
pub fn json_response(status: StatusCode, value: Value) -> Response {
    with_json_charset((status, axum::Json(value)).into_response())
}

fn with_json_charset(mut r: Response) -> Response {
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
    r
}

pub fn message(status: StatusCode, text: impl Into<String>) -> Response {
    json_response(status, json!({ "message": text.into() }))
}

pub fn ok_json<T: serde::Serialize>(value: &T) -> Response {
    with_json_charset((StatusCode::OK, axum::Json(value)).into_response())
}

pub fn status_only(status: StatusCode) -> Response {
    status.into_response()
}

pub fn internal(e: impl std::fmt::Display) -> Response {
    tracing::error!("Ошибка обработки запроса: {e}");
    message(StatusCode::INTERNAL_SERVER_ERROR, "Внутренняя ошибка сервера.")
}

/// Разбор JSON-тела без учёта регистра имён. Пустое тело — `None` (для nullable-моделей).
pub fn parse_body<T: DeserializeOwned>(body: &[u8]) -> Result<Option<T>, Response> {
    if body.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(None);
    }
    crate::json_ci::from_slice_ci::<T>(body).map(Some).map_err(|_| status_only(StatusCode::BAD_REQUEST))
}

/// Обязательное JSON-тело: пустое или битое — 400, как у minimal API.
pub fn require_body<T: DeserializeOwned>(body: &[u8]) -> Result<T, Response> {
    parse_body(body)?.ok_or_else(|| status_only(StatusCode::BAD_REQUEST))
}

pub fn bearer_token(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    if value.len() >= 7 && value[..7].eq_ignore_ascii_case("bearer ") {
        Some(value[7..].trim().to_string())
    } else {
        None
    }
}

impl AppState {
    pub async fn current_session(&self, headers: &HeaderMap) -> Result<Option<AuthSession>, Response> {
        let Some(token) = bearer_token(headers) else { return Ok(None) };
        if let Ok(cached) = crate::auth::access_http::CACHED_SESSION.try_with(Clone::clone) {
            if cached.as_ref().is_none_or(|s| s.token == token) {
                return Ok(cached);
            }
        }
        self.identity.run(move |s| s.authenticate(&token)).await.map_err(internal)
    }

    /// Вход в админку по статичному токену — только в Development с разрешающим флагом.
    pub fn legacy_admin_allowed(&self, headers: &HeaderMap) -> bool {
        if !(self.config.is_development && self.config.allow_legacy_admin_token) || self.config.admin_token.is_empty() {
            return false;
        }
        let Some(provided) = headers.get("X-Admin-Token").and_then(|v| v.to_str().ok()).filter(|v| !v.is_empty()) else {
            return false;
        };
        use subtle::ConstantTimeEq;
        let a = provided.as_bytes();
        let b = self.config.admin_token.as_bytes();
        a.len() == b.len() && bool::from(a.ct_eq(b))
    }

    pub fn base_url(&self, headers: &HeaderMap, client: &ClientInfo) -> String {
        if let Some(b) = self.config.public_base_url.as_deref().filter(|b| !b.trim().is_empty()) {
            return b.trim_end_matches('/').to_string();
        }
        let host = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("localhost");
        format!("{}://{host}", if client.https { "https" } else { "http" })
    }
}

// ---------------------------------------------------------------- слои

/// Заголовки принимаются только от доверенного peer; цепочка разбирается справа.
async fn forwarded(State(state): State<Shared>, mut request: Request, next: Next) -> Response {
    let peer = request.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0.ip());
    let mut info = ClientInfo { ip: peer, https: false };
    if state.config.behind_proxy && peer.is_some_and(|ip| state.config.trusted_proxies.iter().any(|r| IpRule::parse(r).is_ok_and(|r| r.contains(ip)))) {
        let headers = request.headers();
        let joined = headers.get_all("x-forwarded-for").iter().map(|v| v.to_str()).collect::<Result<Vec<_>, _>>();
        let Ok(joined) = joined else {
            return status_only(StatusCode::BAD_REQUEST);
        };
        if joined.iter().map(|s| s.len()).sum::<usize>() > 2048 {
            return status_only(StatusCode::BAD_REQUEST);
        }
        let parts: Vec<_> = joined.iter().flat_map(|v| v.split(',')).map(str::trim).collect();
        if parts.len() > 1 && parts.iter().any(|v| v.is_empty()) {
            return status_only(StatusCode::BAD_REQUEST);
        }
        let parts: Vec<_> = parts.into_iter().filter(|v| !v.is_empty()).collect();
        if parts.len() > 32 {
            return status_only(StatusCode::BAD_REQUEST);
        }
        let values = parts.into_iter().map(str::parse::<IpAddr>).collect::<Result<Vec<_>, _>>();
        let Ok(values) = values else {
            return status_only(StatusCode::BAD_REQUEST);
        };
        if let Some(ip) = values.into_iter().rev().find(|ip| !state.config.trusted_proxies.iter().any(|r| IpRule::parse(r).is_ok_and(|r| r.contains(*ip)))) {
            info.ip = Some(ip);
        }
        if let Some(proto) = last_value(headers, "x-forwarded-proto") {
            info.https = proto.eq_ignore_ascii_case("https");
        }
    }
    request.extensions_mut().insert(info);
    next.run(request).await
}

fn last_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let joined: Vec<String> = headers.get_all(name).iter().filter_map(|v| v.to_str().ok()).map(str::to_string).collect();
    joined.join(",").split(',').map(str::trim).rfind(|s| !s.is_empty()).map(str::to_string)
}

async fn security_headers(request: Request, next: Next) -> Response {
    let path = request.uri().path().to_lowercase();
    let https = request.extensions().get::<ClientInfo>().is_some_and(|c| c.https);
    let mut response = next.run(request).await;
    let h = response.headers_mut();
    let set = |h: &mut HeaderMap, k: &'static str, v: &'static str| {
        h.insert(k, HeaderValue::from_static(v));
    };
    set(h, "x-content-type-options", "nosniff");
    set(h, "referrer-policy", "no-referrer");
    set(h, "x-frame-options", "DENY");
    set(h, "cross-origin-opener-policy", "same-origin");
    set(h, "cross-origin-resource-policy", "same-origin");
    set(h, "permissions-policy", "camera=(), microphone=(), geolocation=(), payment=()");
    // API отдаёт только JSON и файлы: страницам из него делать нечего
    if !h.contains_key("content-security-policy") {
        set(h, "content-security-policy", "default-src 'none'; frame-ancestors 'none'; base-uri 'none'");
    }
    if https {
        set(h, "strict-transport-security", "max-age=31536000; includeSubDomains");
    }
    if !h.contains_key(header::CACHE_CONTROL)
        && (path.starts_with("/admin") || path.starts_with("/api/v1/auth") || path.starts_with("/api/v1/me") || path.starts_with("/api/v1/updates"))
    {
        set(h, "cache-control", "no-store");
    }
    response
}

/// Админка открывается только с разрешённых сетей; остальным — 404.
async fn admin_network(State(state): State<Shared>, request: Request, next: Next) -> Response {
    let rules = &state.config.admin_allowed_networks;
    if rules.is_empty() {
        return next.run(request).await;
    }
    let path = request.uri().path().to_lowercase();
    if path == "/admin" || path.starts_with("/admin/") {
        let ip = request.extensions().get::<ClientInfo>().and_then(|c| c.ip);
        let allowed = ip.is_some_and(|ip| rules.iter().filter_map(|r| IpRule::parse(r).ok()).any(|r| r.contains(ip)));
        if !allowed {
            tracing::warn!(
                "Admin request from a disallowed address {}: {} {}",
                ip.map(|i| i.to_string()).unwrap_or_else(|| "unknown".into()),
                request.method(),
                request.uri().path()
            );
            return status_only(StatusCode::NOT_FOUND);
        }
    }
    next.run(request).await
}

pub const BANNER_BYTES: u64 = 5 * 1024 * 1024;
pub const FILE_BYTES: u64 = 100 * 1024 * 1024;
pub const TELEGRAM_BYTES: u64 = 50 * 1024 * 1024;
pub const MULTIPART_OVERHEAD: u64 = 1024 * 1024;
pub const MAX_REQUEST_BODY: u64 = FILE_BYTES + MULTIPART_OVERHEAD;
pub const JSON_BODY_BYTES: u64 = 256 * 1024;

fn body_limit_for(method: &Method, path: &str) -> u64 {
    if method == Method::GET || method == Method::HEAD {
        return MAX_REQUEST_BODY;
    }
    let p = path.to_lowercase();
    if p.ends_with("/files/upload") {
        MAX_REQUEST_BODY
    } else if p.ends_with("/telegram/upload") {
        TELEGRAM_BYTES + MULTIPART_OVERHEAD
    } else if p.ends_with("/banner") {
        BANNER_BYTES + MULTIPART_OVERHEAD
    } else if p.starts_with("/admin/api") || p.starts_with("/api/v1/") {
        JSON_BODY_BYTES
    } else {
        MAX_REQUEST_BODY
    }
}

/// Потолок тела запроса по маршруту: JSON-форма не принимает тело размером с архив.
async fn body_limits(request: Request, next: Next) -> Response {
    let limit = body_limit_for(request.method(), request.uri().path());
    if let Some(len) = request.headers().get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<u64>().ok()) {
        if len > limit {
            return status_only(StatusCode::PAYLOAD_TOO_LARGE);
        }
    }
    let (parts, body) = request.into_parts();
    let limited = Body::new(http_body_util::Limited::new(body, limit as usize));
    next.run(Request::from_parts(parts, limited)).await
}

#[derive(Clone, Copy, PartialEq)]
enum Tier {
    Public,
    AuthCompletion,
    AuthPolling,
    Owner,
    Updates,
}

fn classify(path: &str) -> Tier {
    let p = path.to_lowercase();
    if p.starts_with("/api/v1/auth") {
        return if p.ends_with("/complete") || p.ends_with("/start") || p.ends_with("/logout") { Tier::AuthCompletion } else { Tier::AuthPolling };
    }
    if p.starts_with("/api/v1/updates") {
        return Tier::Updates;
    }
    if p.starts_with("/admin/api") {
        Tier::Owner
    } else {
        Tier::Public
    }
}

fn is_bulk_transfer(path: &str) -> bool {
    let p = path.to_lowercase();
    p.starts_with("/api/v1/resources/") && (p.ends_with("/download") || p.contains("/files/") || p.ends_with("/banner"))
}

async fn rate_limiting(State(state): State<Shared>, request: Request, next: Next) -> Response {
    if !state.config.enable_rate_limiting {
        return next.run(request).await;
    }
    let tier = classify(request.uri().path());
    let c = &state.config;
    let bulk = is_bulk_transfer(request.uri().path());
    let limit = if bulk {
        (c.rate_limit_per_minute as i64 * 20).max(1200)
    } else {
        (match tier {
            Tier::AuthCompletion => c.auth_rate_limit_per_minute,
            Tier::Owner => c.owner_rate_limit_per_minute,
            Tier::Updates => c.update_rate_limit_per_minute,
            _ => c.rate_limit_per_minute,
        }) as i64
    };
    let tier_name = if bulk {
        "Bulk"
    } else {
        match tier {
            Tier::Public => "Public",
            Tier::AuthCompletion => "AuthCompletion",
            Tier::AuthPolling => "AuthPolling",
            Tier::Owner => "Owner",
            Tier::Updates => "Updates",
        }
    };
    let ip = request.extensions().get::<ClientInfo>().and_then(|c| c.ip).map(|i| i.to_string()).unwrap_or_else(|| "unknown".into());
    let now = chrono::Utc::now().timestamp();
    let session_tier = bulk || matches!(tier, Tier::Owner | Tier::Updates);
    // Лимит по адресу есть всегда: токен задаёт клиент, перебор токенов давал бы новые вёдра
    let mut decision = state.limiter.allow(&format!("ip:{tier_name}:{ip}"), if session_tier { limit * 5 } else { limit }, now);
    if decision.allowed && session_tier {
        if let Some(token) = bearer_token(request.headers()).filter(|t| !t.trim().is_empty()) {
            decision = state.limiter.allow(&format!("session:{tier_name}:{}", crate::auth::identity::hash(&token)), limit, now);
        }
    }
    state.limiter.cleanup_expired(now);
    if !decision.allowed {
        let mut r = message(StatusCode::TOO_MANY_REQUESTS, "Слишком много запросов. Повторите попытку через несколько секунд.");
        r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(decision.retry_after_seconds));
        return r;
    }
    let mut response = next.run(request).await;
    response.headers_mut().insert("x-ratelimit-remaining", HeaderValue::from(decision.remaining));
    response
}

// ---------------------------------------------------------------- сети админки

/// Адрес или сеть: «203.0.113.5» или «10.0.0.0/8» (IPv4 и IPv6).
pub struct IpRule {
    network: Vec<u8>,
    prefix: usize,
}

fn octets(ip: IpAddr) -> Vec<u8> {
    match ip {
        IpAddr::V4(v4) => v4.octets().to_vec(),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.octets().to_vec(),
            None => v6.octets().to_vec(),
        },
    }
}

impl IpRule {
    pub fn parse(text: &str) -> Result<IpRule, String> {
        let value = text.trim();
        let (addr, bits) = match value.split_once('/') {
            Some((a, b)) => (a, Some(b)),
            None => (value, None),
        };
        let ip: IpAddr = addr.parse().map_err(|_| format!("Не удалось разобрать адрес в EDITORHELPER_ADMIN_ALLOWED_IPS: \"{text}\"."))?;
        let network = octets(ip);
        let max = network.len() * 8;
        let prefix = match bits {
            None => max,
            Some(b) => {
                b.parse::<usize>().ok().filter(|b| *b <= max).ok_or_else(|| format!("Неверная длина сети в EDITORHELPER_ADMIN_ALLOWED_IPS: \"{text}\"."))?
            }
        };
        Ok(IpRule { network, prefix })
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        let bytes = octets(ip);
        if bytes.len() != self.network.len() {
            return false;
        }
        let full = self.prefix / 8;
        if bytes[..full] != self.network[..full] {
            return false;
        }
        let rest = self.prefix % 8;
        if rest == 0 {
            return true;
        }
        let mask = 0xFFu8 << (8 - rest);
        (bytes[full] & mask) == (self.network[full] & mask)
    }
}

// ---------------------------------------------------------------- сборка

pub fn build_router(state: Shared) -> Router {
    let routes = Router::new()
        .merge(crate::auth::endpoints::routes(&state))
        .merge(crate::auth::access_http::routes(&state))
        .merge(crate::api::public::routes())
        .merge(crate::api::packages::routes(&state))
        .merge(crate::api::import::routes(&state))
        .merge(crate::api::autoimport::routes(&state))
        .merge(crate::api::covers::routes(&state))
        .merge(crate::api::installer_meta::routes(&state))
        .merge(crate::api::updates::routes())
        .merge(crate::api::rollout::routes(&state))
        .merge(crate::api::support::routes())
        .merge(crate::api::admin::routes(&state))
        .merge(crate::api::admin_page::routes());

    routes
        .layer(axum::extract::DefaultBodyLimit::disable())
        .layer(middleware::from_fn_with_state(state.clone(), crate::auth::access_http::gate))
        .layer(middleware::from_fn_with_state(state.clone(), rate_limiting))
        .layer(middleware::from_fn(body_limits))
        .layer(middleware::from_fn_with_state(state.clone(), admin_network))
        .layer(middleware::from_fn(security_headers))
        .layer(middleware::from_fn_with_state(state.clone(), forwarded))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ip_rules() {
        let r = IpRule::parse("10.0.0.0/8").unwrap();
        assert!(r.contains("10.200.1.1".parse().unwrap()));
        assert!(!r.contains("11.0.0.1".parse().unwrap()));
        assert!(r.contains("::ffff:10.1.1.1".parse().unwrap()));
        let one = IpRule::parse("203.0.113.5").unwrap();
        assert!(one.contains("203.0.113.5".parse().unwrap()) && !one.contains("203.0.113.6".parse().unwrap()));
        let v6 = IpRule::parse("2001:db8::/32").unwrap();
        assert!(v6.contains("2001:db8:1::5".parse().unwrap()));
        let odd = IpRule::parse("192.168.1.0/23").unwrap();
        assert!(odd.contains("192.168.0.9".parse().unwrap()) && !odd.contains("192.168.2.1".parse().unwrap()));
        assert!(IpRule::parse("x").is_err() && IpRule::parse("1.2.3.4/33").is_err());
    }

    #[test]
    fn tiers_and_limits() {
        assert!(classify("/api/v1/auth/telegram/complete") == Tier::AuthCompletion);
        assert!(classify("/api/v1/auth/telegram/status/x") == Tier::AuthPolling);
        assert!(classify("/admin/api/resources") == Tier::Owner);
        assert!(is_bulk_transfer("/api/v1/resources/a/files/0"));
        assert!(!is_bulk_transfer("/api/v1/resources/a"));
        assert_eq!(body_limit_for(&Method::POST, "/admin/api/resources"), JSON_BODY_BYTES);
        assert_eq!(body_limit_for(&Method::POST, "/admin/api/resources/x/banner"), BANNER_BYTES + MULTIPART_OVERHEAD);
        assert_eq!(body_limit_for(&Method::POST, "/admin/api/files/upload"), MAX_REQUEST_BODY);
    }
}
