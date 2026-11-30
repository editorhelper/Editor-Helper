//! Обновления приложения. Клиент не ходит в GitHub сам: он спрашивает сервер со своей
//! сессией, а сервер решает, что можно показать. Бета живёт в приватном репозитории и
//! выдаётся только при флаге is_beta_tester, который читается на каждый запрос.
//! Скачивание установщика проксируется: токен GitHub остаётся на сервере.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use futures_util::TryStreamExt;
use serde::Deserialize;
use serde_json::{json, Value};

use eh_shared::SemVer;

use crate::app::{internal, json_response, message, Shared};
use crate::auth::models::AuthUser;
use crate::api::rollout::Offer;
use crate::config::ServerConfig;

#[derive(Debug, Clone, Deserialize)]
pub struct GitHubRelease {
    pub tag_name: Option<String>,
    pub name: Option<String>,
    pub body: Option<String>,
    pub html_url: Option<String>,
    pub prerelease: Option<bool>,
    pub draft: Option<bool>,
    pub published_at: Option<String>,
    pub assets: Option<Vec<GitHubAsset>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GitHubAsset {
    pub name: Option<String>,
    pub url: Option<String>,
    #[serde(default)]
    pub size: i64,
}

/// Кэш списков релизов: без токена у GitHub 60 запросов в час на адрес.
#[derive(Default)]
pub struct ReleaseCache {
    entries: Mutex<HashMap<String, (Instant, Vec<GitHubRelease>)>>,
}
impl ReleaseCache {
    pub fn clear(&self) { self.entries.lock().unwrap_or_else(|e| e.into_inner()).clear(); }
}

pub fn routes() -> Router<Shared> {
    Router::new().route("/api/v1/updates/check", get(check)).route("/api/v1/updates/download", get(download))
}

pub fn installer_asset(assets: &[GitHubAsset]) -> Option<&GitHubAsset> {
    assets.iter().find(|a| {
        a.name.as_deref().is_some_and(|n| {
            let l = n.to_lowercase();
            l.starts_with("editorhelper-setup-") && l.ends_with(".exe")
        })
    })
}

fn sibling_asset<'a>(assets: &'a [GitHubAsset], suffix: &str) -> Option<&'a GitHubAsset> {
    let installer = installer_asset(assets)?.name.clone()?;
    let wanted = format!("{installer}{suffix}").to_lowercase();
    assets.iter().find(|a| a.name.as_deref().is_some_and(|n| n.to_lowercase() == wanted))
}

/// Предлагать можно только полноценный релиз: установщик, сумма и подпись.
pub fn is_installable(r: &GitHubRelease) -> bool {
    let assets = r.assets.as_deref().unwrap_or(&[]);
    installer_asset(assets).is_some() && sibling_asset(assets, ".sha256").is_some() && sibling_asset(assets, ".sig").is_some()
}

/// Самый новый релиз, который разрешено предлагать: не проблемный, не выше цели
/// активного отката и только если распространение не остановлено.
pub fn latest_allowed<'a>(releases: &'a [GitHubRelease], allow_prerelease: bool, offer: &Offer) -> Option<&'a GitHubRelease> {
    releases
        .iter()
        .filter(|r| r.draft != Some(true) && (allow_prerelease || r.prerelease != Some(true)) && r.tag_name.as_deref().is_some_and(|t| !t.trim().is_empty()))
        .filter(|r| is_installable(r))
        .filter(|r| offer.allows(r.tag_name.as_deref().unwrap_or("")))
        .max_by(|a, b| SemVer::compare_str(a.tag_name.as_deref(), b.tag_name.as_deref()))
}

fn escape(s: &str) -> String {
    crate::api::public::escape(s)
}

fn to_public(r: &GitHubRelease, channel: &str) -> Value {
    let assets = r.assets.as_deref().unwrap_or(&[]);
    let installer = installer_asset(assets);
    json!({
        "tag": r.tag_name,
        "title": r.name.clone().or_else(|| r.tag_name.clone()),
        "notes": r.body.clone().unwrap_or_default(),
        "publishedAt": r.published_at.as_deref().and_then(crate::time::parse_any).map(crate::time::format_json),
        "prerelease": r.prerelease,
        // Ссылки ведут на сервер: права проверяются при каждой загрузке
        "installerUrl": format!("/api/v1/updates/download?channel={channel}&tag={}", escape(r.tag_name.as_deref().unwrap_or(""))),
        "installerName": installer.and_then(|a| a.name.clone()),
        "sizeBytes": installer.map(|a| a.size).unwrap_or(0),
        "htmlUrl": r.html_url,
    })
}

pub fn build_response(user: &AuthUser, stable: &[GitHubRelease], beta: Option<&[GitHubRelease]>) -> Value {
    build_response_with(user, stable, beta, &Offer::default(), &Offer::default())
}

pub fn build_response_with(user: &AuthUser, stable: &[GitHubRelease], beta: Option<&[GitHubRelease]>, stable_offer: &Offer, beta_offer: &Offer) -> Value {
    let stable_section = latest_allowed(stable, false, stable_offer).map(|r| to_public(r, "stable"));
    let beta_section = if user.is_beta_tester {
        match beta.and_then(|b| latest_allowed(b, true, beta_offer)) {
            Some(r) => json!({ "allowed": true, "release": to_public(r, "beta") }),
            None => json!({ "allowed": true, "release": null }),
        }
    } else {
        Value::Null
    };
    json!({ "stable": stable_section, "beta": beta_section })
}

impl AppState {
    async fn list_releases(&self, repository: &str, token: Option<&str>) -> Option<Vec<GitHubRelease>> {
        list_releases(&self.http, &self.config, &self.releases, repository, token).await
    }
}

use crate::app::AppState;

pub async fn list_releases(
    http: &reqwest::Client,
    config: &ServerConfig,
    cache: &ReleaseCache,
    repository: &str,
    token: Option<&str>,
) -> Option<Vec<GitHubRelease>> {
    let parts: Vec<&str> = repository.trim().trim_end_matches('/').split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() < 2 {
        return None;
    }
    // Полный адрес github.com/owner/repo — берём два последних сегмента, как и owner/repo
    let (owner, repo) = if parts.len() > 2 { (parts[parts.len() - 2], parts[parts.len() - 1]) } else { (parts[0], parts[1]) };
    let url = format!("{}/repos/{owner}/{repo}/releases?per_page=20", config.github_api_base);
    let ttl = Duration::from_secs(config.update_cache_seconds);
    if !ttl.is_zero() {
        if let Some((at, data)) = cache.entries.lock().unwrap_or_else(|e| e.into_inner()).get(&url) {
            if at.elapsed() < ttl {
                return Some(data.clone());
            }
        }
    }
    let stale = || -> Option<Vec<GitHubRelease>> {
        if ttl.is_zero() {
            return None;
        }
        let map = cache.entries.lock().unwrap_or_else(|e| e.into_inner());
        map.get(&url).filter(|(at, _)| at.elapsed() < Duration::from_secs(3600)).map(|(_, d)| d.clone())
    };
    let mut request =
        http.get(&url).header(header::USER_AGENT, "EditorHelper-Server").header(header::ACCEPT, "application/vnd.github+json").timeout(Duration::from_secs(30));
    if let Some(t) = token {
        request = request.bearer_auth(t);
    }
    let Ok(response) = request.send().await else { return stale() };
    if !response.status().is_success() {
        return stale();
    }
    match response.json::<Vec<GitHubRelease>>().await {
        Ok(list) => {
            if !ttl.is_zero() {
                cache.entries.lock().unwrap_or_else(|e| e.into_inner()).insert(url, (Instant::now(), list.clone()));
            }
            Some(list)
        }
        Err(_) => stale(),
    }
}

#[derive(Deserialize, Default)]
struct CheckQuery {
    channel: Option<String>,
    tag: Option<String>,
}

async fn fetch(state: &Shared, include_beta: bool) -> Result<(Vec<GitHubRelease>, Option<Vec<GitHubRelease>>), String> {
    let stable = state.list_releases(&state.config.stable_repository, None).await.ok_or("Не удалось получить список стабильных релизов.")?;
    let mut beta = None;
    if include_beta && !state.config.beta_repository.trim().is_empty() {
        beta = Some(
            state
                .list_releases(&state.config.beta_repository, state.config.beta_repository_token.as_deref())
                .await
                .ok_or("Не удалось получить список бета-релизов.")?,
        );
    }
    Ok((stable, beta))
}

async fn check(State(state): State<Shared>, headers: HeaderMap, Query(q): Query<CheckQuery>) -> Response {
    let session = match state.current_session(&headers).await {
        Ok(Some(s)) => s,
        Ok(None) => return message(StatusCode::UNAUTHORIZED, "Войдите в аккаунт, чтобы проверять обновления."),
        Err(r) => return r,
    };
    if state.config.stable_repository.trim().is_empty() {
        return message(StatusCode::SERVICE_UNAVAILABLE, "Обновления не настроены на сервере.");
    }
    let wants_beta = q.channel.as_deref().is_some_and(|c| c.eq_ignore_ascii_case("beta")) && session.user.is_beta_tester;
    let rollout = state.rollout.state().await;
    let (stable_offer, beta_offer) = (Offer::for_user(&rollout, "stable", session.user.id), Offer::for_user(&rollout, "beta", session.user.id));
    match fetch(&state, wants_beta).await {
        Ok((stable, beta)) => json_response(StatusCode::OK, build_response_with(&session.user, &stable, beta.as_deref(), &stable_offer, &beta_offer)),
        Err(e) => message(StatusCode::BAD_GATEWAY, e),
    }
}

#[derive(PartialEq)]
enum Artifact {
    Installer,
    Checksum,
    Signature,
}

async fn download(State(state): State<Shared>, headers: HeaderMap, Query(q): Query<CheckQuery>) -> Response {
    let session = match state.current_session(&headers).await {
        Ok(Some(s)) => s,
        Ok(None) => return message(StatusCode::UNAUTHORIZED, "Требуется вход в аккаунт."),
        Err(r) => return r,
    };
    let channel = q.channel.as_deref().unwrap_or("stable").trim().to_lowercase();
    if channel != "stable" && channel != "beta" {
        return message(StatusCode::UNPROCESSABLE_ENTITY, "Неизвестный канал обновлений.");
    }
    let mut tag = q.tag.unwrap_or_default();
    if tag.trim().is_empty() {
        return message(StatusCode::UNPROCESSABLE_ENTITY, "Не указан тег релиза.");
    }
    let mut artifact = Artifact::Installer;
    if tag.to_lowercase().ends_with(".sha256") {
        artifact = Artifact::Checksum;
        tag.truncate(tag.len() - 7);
    } else if tag.to_lowercase().ends_with(".sig") {
        artifact = Artifact::Signature;
        tag.truncate(tag.len() - 4);
    }
    // Запрос беты без права — явный отказ, а не подмена стейблом
    let token = match channel.as_str() {
        "beta" if !session.user.is_beta_tester => return message(StatusCode::FORBIDDEN, "Канал обновлений недоступен."),
        "beta" => state.config.beta_repository_token.clone(),
        _ => None,
    };
    let (stable, beta) = match fetch(&state, channel == "beta").await {
        Ok(v) => v,
        Err(e) => return message(StatusCode::BAD_GATEWAY, e),
    };
    let list = if channel == "beta" { beta.unwrap_or_default() } else { stable };
    let Some(release) = list.iter().find(|r| r.tag_name.as_deref().is_some_and(|t| t.eq_ignore_ascii_case(&tag)) && r.draft != Some(true)) else {
        return message(StatusCode::FORBIDDEN, "Релиз недоступен для вашего аккаунта.");
    };
    // Проблемная версия и версии выше цели активного отката не раздаются (остановка
    // распространения сама по себе скачивание отката не блокирует)
    let mut offer = Offer::for_user(&state.rollout.state().await, &channel, session.user.id);
    offer.paused = false;
    if artifact == Artifact::Installer && !offer.allows(&tag) {
        return message(StatusCode::FORBIDDEN, "Эта версия снята с раздачи.");
    }
    let assets = release.assets.as_deref().unwrap_or(&[]);
    let asset = match artifact {
        Artifact::Checksum => sibling_asset(assets, ".sha256"),
        Artifact::Signature => sibling_asset(assets, ".sig"),
        Artifact::Installer => installer_asset(assets),
    };
    let Some(asset) = asset else {
        let what = match artifact {
            Artifact::Checksum => "контрольной суммы установщика",
            Artifact::Signature => "подписи установщика",
            Artifact::Installer => "установщика (требуется EditorHelper-Setup-*.exe)",
        };
        return message(StatusCode::NOT_FOUND, format!("В релизе нет {what}."));
    };
    if artifact == Artifact::Installer {
        let uid = session.user.id;
        let target = format!("{channel}:{}", release.tag_name.clone().unwrap_or_default());
        if let Err(e) = state.identity.run(move |s| s.add_audit(Some(uid), "update.download", Some(&target), None)).await {
            return internal(e);
        }
    }
    proxy_asset(&state, asset, token.as_deref()).await
}

/// Поток GitHub → клиент без буферизации в память. User-Agent обязателен для GitHub API.
async fn proxy_asset(state: &Shared, asset: &GitHubAsset, token: Option<&str>) -> Response {
    let mut request =
        state.http.get(asset.url.as_deref().unwrap_or("")).header(header::USER_AGENT, "EditorHelper-Server").header(header::ACCEPT, "application/octet-stream");
    if let Some(t) = token {
        request = request.bearer_auth(t);
    }
    let upstream = match request.send().await {
        Ok(r) => r,
        Err(_) => return message(StatusCode::BAD_GATEWAY, "Хранилище обновлений недоступно."),
    };
    if !upstream.status().is_success() {
        return message(StatusCode::BAD_GATEWAY, "Файл обновления недоступен.");
    }
    let length = upstream.content_length();
    let disposition = upstream
        .headers()
        .get(header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .and_then(|d| d.split(';').map(str::trim).find_map(|p| p.strip_prefix("filename=").map(|f| f.trim_matches('"').to_string())));
    let mut response = Response::new(Body::from_stream(upstream.bytes_stream().map_err(std::io::Error::other)));
    let h = response.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Some(l) = length {
        h.insert(header::CONTENT_LENGTH, HeaderValue::from(l));
    }
    if let Some(name) = disposition {
        if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")) {
            h.insert(header::CONTENT_DISPOSITION, v);
        }
    }
    response
}

/// Содержимое «<установщик>.sha256» релиза: первые 64 hex-символа. Для подготовки отката
/// сервер сам берёт сумму из релиза, а не из формы админки.
pub async fn fetch_checksum(state: &Shared, assets: &[GitHubAsset], token: Option<&str>) -> Option<String> {
    let asset = sibling_asset(assets, ".sha256")?;
    let mut request = state
        .http
        .get(asset.url.as_deref().unwrap_or(""))
        .header(header::USER_AGENT, "EditorHelper-Server")
        .header(header::ACCEPT, "application/octet-stream")
        .timeout(Duration::from_secs(30));
    if let Some(t) = token {
        request = request.bearer_auth(t);
    }
    let response = request.send().await.ok().filter(|r| r.status().is_success())?;
    let text = response.text().await.ok()?;
    let hash = text.split_whitespace().next()?.to_lowercase();
    (hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit())).then_some(hash)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::models::UserRole;

    fn release(tag: &str, pre: bool, full: bool) -> GitHubRelease {
        let name = format!("EditorHelper-Setup-{}.exe", tag.trim_start_matches('v'));
        let mut assets = vec![GitHubAsset { name: Some(name.clone()), url: Some("u".into()), size: 10 }];
        if full {
            assets.push(GitHubAsset { name: Some(format!("{name}.sha256")), url: Some("u".into()), size: 1 });
            assets.push(GitHubAsset { name: Some(format!("{name}.sig")), url: Some("u".into()), size: 1 });
        }
        GitHubRelease {
            tag_name: Some(tag.into()),
            name: None,
            body: None,
            html_url: None,
            prerelease: Some(pre),
            draft: Some(false),
            published_at: Some("2026-11-15T12:00:00Z".into()),
            assets: Some(assets),
        }
    }

    fn user(beta: bool) -> AuthUser {
        AuthUser {
            id: 1,
            telegram_id: None,
            display_name: "u".into(),
            role: UserRole::User,
            is_blocked: false,
            created_at: chrono::Utc::now(),
            last_login_at: None,
            is_beta_tester: beta,
            custom_roles: vec![],
        }
    }

    #[test]
    fn picks_latest_complete_release() {
        let stable = vec![release("v0.9.0", false, true), release("v0.10.0", false, true), release("v0.11.0", false, false), release("v1.0.0", true, true)];
        let r = build_response(&user(false), &stable, None);
        assert_eq!(r["stable"]["tag"], "v0.10.0", "релиз без суммы и подписи не перекрывает полноценный");
        assert!(r["beta"].is_null(), "без права бета-секции нет вовсе");
        assert_eq!(r["stable"]["installerUrl"], "/api/v1/updates/download?channel=stable&tag=v0.10.0");
        let beta = vec![release("v0.5.4-beta.9", true, true), release("v0.5.4-beta.10", true, true)];
        let r = build_response(&user(true), &stable, Some(&beta));
        assert_eq!(r["beta"]["release"]["tag"], "v0.5.4-beta.10");
        let r = build_response(&user(true), &stable, None);
        assert_eq!(r["beta"], json!({ "allowed": true, "release": null }));
    }
}
