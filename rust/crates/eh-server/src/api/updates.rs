//! Обновления приложения. Клиент не ходит в GitHub сам: он спрашивает сервер со своей
//! сессией, а сервер решает, что можно показать. Скачивание установщика проксируется:
//! токен GitHub остаётся на сервере.
//!
//! Stable-канал — только стабильные версии публичного репозитория. Beta-канал (флаг
//! is_beta_tester, читается на каждый запрос) — доступ ко всем обновлениям: новейший по
//! SemVer релиз из публичного и приватного репозиториев, стабильный или предварительный.
//! После перехода на стабильную версию тестировщик остаётся тестировщиком.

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

use eh_shared::release_notes::ReleaseNotes;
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
    /// О чём уже написано в журнал: одна запись на событие, а не на каждый запрос.
    flags: Mutex<std::collections::HashSet<String>>,
}
impl ReleaseCache {
    pub fn clear(&self) { self.entries.lock().unwrap_or_else(|e| e.into_inner()).clear(); }

    /// true — событие наступило только что. `on = false` снимает отметку.
    pub fn flag(&self, key: &str, on: bool) -> bool {
        let mut flags = self.flags.lock().unwrap_or_else(|e| e.into_inner());
        if !on {
            flags.remove(key);
            return false;
        }
        if flags.len() > 256 {
            flags.clear();
        }
        flags.insert(key.to_string())
    }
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

/// Канал раздачи релиза — репозиторий, из которого он взят: пауза, проблемные версии и
/// откат считаются по нему, а не по типу релиза.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Stable,
    Beta,
}

impl Source {
    pub fn name(self) -> &'static str {
        match self {
            Source::Stable => "stable",
            Source::Beta => "beta",
        }
    }
}

/// Релиз, который можно ставить автообновлением.
#[derive(Debug, Clone)]
pub struct Candidate<'a> {
    pub release: &'a GitHubRelease,
    pub version: SemVer,
    pub published: chrono::DateTime<chrono::Utc>,
    pub source: Source,
}

impl Candidate<'_> {
    /// Предварительная версия: по отметке GitHub или по суффиксу в теге.
    pub fn is_prerelease(&self) -> bool {
        self.release.prerelease == Some(true) || self.version.is_pre_release()
    }

    pub fn tag(&self) -> &str {
        self.release.tag_name.as_deref().unwrap_or("")
    }
}

/// Опубликованный релиз с версией в теге и установщиком Windows именно этой версии, с
/// суммой и подписью. Черновики, посторонние теги и неполные релизы не подходят.
pub fn candidate(r: &GitHubRelease, source: Source) -> Option<Candidate<'_>> {
    if r.draft == Some(true) {
        return None;
    }
    let version = SemVer::parse(r.tag_name.as_deref()?)?;
    let published = r.published_at.as_deref().and_then(crate::time::parse_any)?;
    let installer = installer_asset(r.assets.as_deref().unwrap_or(&[]))?.name.as_deref()?;
    // установщик другой версии после установки снова предложил бы то же обновление
    if !is_installable(r) || !installer.eq_ignore_ascii_case(&eh_shared::update_policy::expected_installer_name(&version.to_string())) {
        return None;
    }
    Some(Candidate { release: r, version, published, source })
}

/// Итог выбора. `published_later` — релиз, опубликованный позже выбранного, но с меньшей
/// версией: его не предлагают, чтобы никого не понизить.
#[derive(Debug, Clone, Default)]
pub struct Pick<'a> {
    pub chosen: Option<Candidate<'a>>,
    pub published_later: Option<Candidate<'a>>,
}

/// Наибольшая версия по SemVer, а не самая поздняя публикация. При равных версиях —
/// релиз стабильного репозитория, затем опубликованный позже.
fn pick(candidates: Vec<Candidate<'_>>) -> Pick<'_> {
    let chosen = candidates
        .iter()
        .max_by(|a, b| {
            a.version
                .cmp(&b.version)
                .then_with(|| (a.source == Source::Stable).cmp(&(b.source == Source::Stable)))
                .then_with(|| a.published.cmp(&b.published))
        })
        .cloned();
    let published_later =
        chosen.as_ref().and_then(|c| candidates.iter().filter(|x| x.published > c.published && x.version < c.version).max_by_key(|x| x.published).cloned());
    Pick { chosen, published_later }
}

/// Пригодные релизы репозитория, которые раздача сейчас разрешает: не проблемные, не выше
/// цели активного отката и только если распространение не остановлено.
fn allowed<'a>(releases: &'a [GitHubRelease], source: Source, offer: &Offer) -> Vec<Candidate<'a>> {
    releases.iter().filter_map(|r| candidate(r, source)).filter(|c| offer.allows(&c.version.to_string())).collect()
}

/// Самый новый релиз одного репозитория (для админки). Без `allow_prerelease` — только
/// стабильные версии.
pub fn latest_allowed<'a>(releases: &'a [GitHubRelease], allow_prerelease: bool, offer: &Offer) -> Option<&'a GitHubRelease> {
    let source = if allow_prerelease { Source::Beta } else { Source::Stable };
    pick(allowed(releases, source, offer).into_iter().filter(|c| allow_prerelease || !c.is_prerelease()).collect()).chosen.map(|c| c.release)
}

/// Что сервер предлагает аккаунту.
#[derive(Debug, Clone, Default)]
pub struct Selection<'a> {
    /// Стабильный канал: только стабильные версии публичного репозитория.
    pub stable: Pick<'a>,
    /// Бета-канал: новейший релиз из обоих репозиториев, стабильный или предварительный.
    /// None — бета-доступа нет.
    pub tester: Option<Pick<'a>>,
}

impl Selection<'_> {
    /// Пары «опубликован позже, но версия меньше» и «предложен» — для журнала.
    pub fn conflicts(&self) -> Vec<(String, String)> {
        [Some(&self.stable), self.tester.as_ref()]
            .into_iter()
            .flatten()
            .filter_map(|p| {
                let (chosen, late) = (p.chosen.as_ref()?, p.published_later.as_ref()?);
                Some((format!("{} ({})", late.tag(), late.source.name()), format!("{} ({})", chosen.tag(), chosen.source.name())))
            })
            .collect()
    }
}

/// Выбор релизов. Список None — репозиторий недоступен или не настроен: тестировщику
/// тогда достаётся новейший релиз из оставшегося.
pub fn select<'a>(
    stable: Option<&'a [GitHubRelease]>,
    beta: Option<&'a [GitHubRelease]>,
    tester: bool,
    stable_offer: &Offer,
    beta_offer: &Offer,
) -> Selection<'a> {
    let from_stable = stable.map(|s| allowed(s, Source::Stable, stable_offer)).unwrap_or_default();
    let tester = tester.then(|| {
        let mut all = from_stable.clone();
        all.extend(beta.map(|b| allowed(b, Source::Beta, beta_offer)).unwrap_or_default());
        pick(all)
    });
    Selection { stable: pick(from_stable.into_iter().filter(|c| !c.is_prerelease()).collect()), tester }
}

fn escape(s: &str) -> String {
    crate::api::public::escape(s)
}

fn to_public(c: &Candidate<'_>) -> Value {
    let r = c.release;
    let installer = installer_asset(r.assets.as_deref().unwrap_or(&[]));
    let channel = c.source.name();
    let notes = ReleaseNotes::parse(r.body.as_deref().unwrap_or_default());
    json!({
        "tag": r.tag_name,
        "title": r.name.clone().or_else(|| r.tag_name.clone()),
        // прежний клиент читает только notes: ему достаётся русская часть
        "notes": notes.pick(false),
        "notesEn": notes.en,
        "publishedAt": crate::time::format_json(c.published),
        "prerelease": c.is_prerelease(),
        // канал раздачи релиза: по нему клиент применяет паузу и проблемные версии
        "channel": channel,
        // Ссылки ведут на сервер: права проверяются при каждой загрузке
        "installerUrl": format!("/api/v1/updates/download?channel={channel}&tag={}", escape(c.tag())),
        "installerName": installer.and_then(|a| a.name.clone()),
        "sizeBytes": installer.map(|a| a.size).unwrap_or(0),
        "htmlUrl": r.html_url,
    })
}

/// Ответ `updates/check`. `incomplete` — один из списков релизов получить не удалось.
pub fn response(selection: &Selection<'_>, incomplete: bool) -> Value {
    let beta = match &selection.tester {
        Some(pick) => {
            let mut section = json!({ "allowed": true, "release": pick.chosen.as_ref().map(to_public) });
            if incomplete {
                section["unavailable"] = json!(true);
            }
            section
        }
        None => Value::Null,
    };
    json!({ "stable": selection.stable.chosen.as_ref().map(to_public), "beta": beta })
}

pub fn build_response(user: &AuthUser, stable: &[GitHubRelease], beta: Option<&[GitHubRelease]>) -> Value {
    build_response_with(user, stable, beta, &Offer::default(), &Offer::default())
}

pub fn build_response_with(user: &AuthUser, stable: &[GitHubRelease], beta: Option<&[GitHubRelease]>, stable_offer: &Offer, beta_offer: &Offer) -> Value {
    response(&select(Some(stable), beta, user.is_beta_tester, stable_offer, beta_offer), false)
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

/// Релизы одного канала. None — список получить не удалось.
async fn releases_of(state: &Shared, source: Source) -> Option<Vec<GitHubRelease>> {
    match source {
        Source::Stable => state.list_releases(&state.config.stable_repository, None).await,
        Source::Beta => state.list_releases(&state.config.beta_repository, state.config.beta_repository_token.as_deref()).await,
    }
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
    let tester = q.channel.as_deref().is_some_and(|c| c.eq_ignore_ascii_case("beta")) && session.user.is_beta_tester;
    let beta_configured = tester && !state.config.beta_repository.trim().is_empty();
    let stable = releases_of(&state, Source::Stable).await;
    let beta = if beta_configured { releases_of(&state, Source::Beta).await } else { None };
    // тестировщику хватает одного источника: сбой бета-репозитория не прячет стабильный релиз
    if stable.is_none() && beta.is_none() {
        return message(StatusCode::BAD_GATEWAY, "Не удалось получить список стабильных релизов.");
    }
    if tester {
        for (source, missing) in [(Source::Stable, stable.is_none()), (Source::Beta, beta_configured && beta.is_none())] {
            if state.releases.flag(&format!("unavailable:{}", source.name()), missing) {
                tracing::warn!("Обновления: список релизов канала {} недоступен, тестировщикам предлагается остальное", source.name());
            }
        }
    }
    let rollout = state.rollout.state().await;
    let (stable_offer, beta_offer) = (Offer::for_user(&rollout, "stable", session.user.id), Offer::for_user(&rollout, "beta", session.user.id));
    let selection = select(stable.as_deref(), beta.as_deref(), tester, &stable_offer, &beta_offer);
    for (late, chosen) in selection.conflicts() {
        if state.releases.flag(&format!("conflict:{late}:{chosen}"), true) {
            tracing::warn!("Обновления: {late} опубликован позже {chosen}, но его версия меньше — понижение не предлагается");
        }
    }
    json_response(StatusCode::OK, response(&selection, stable.is_none() || (beta_configured && beta.is_none())))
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
    let list = if channel == "beta" {
        if state.config.beta_repository.trim().is_empty() {
            vec![]
        } else {
            match releases_of(&state, Source::Beta).await {
                Some(list) => list,
                None => return message(StatusCode::BAD_GATEWAY, "Не удалось получить список бета-релизов."),
            }
        }
    } else {
        match releases_of(&state, Source::Stable).await {
            Some(list) => list,
            None => return message(StatusCode::BAD_GATEWAY, "Не удалось получить список стабильных релизов."),
        }
    };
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
