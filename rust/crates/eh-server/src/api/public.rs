//! Публичный каталог: список, карточка, скачивание файла, обложка, health.

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use axum::routing::get;
use axum::{Extension, Router};
use futures_util::StreamExt;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde::Serialize;
use serde_json::json;

use crate::app::{internal, json_response, message, ok_json, status_only, ClientInfo, Shared};
use crate::auth::models::UserRole;
use crate::sources::SourceError;
use crate::storage::{CatalogData, FileSourceRef, InstallDetection, InstallPackage, ResourceLink, ResourceRecord};
use crate::time::NetDate;

/// Ресурс, каким его видит клиент. Служебные поля (черновик, источник, заметка) не попадают.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct PublicResource {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub description: String,
    pub long_description: Option<String>,
    #[serde(rename = "type")]
    pub kind_compat: String,
    /// Настоящий тип: старые клиенты не знают Program, им уходит Other в `type`.
    pub kind: String,
    pub application: String,
    pub category: String,
    pub thumbnail: Option<String>,
    pub version: String,
    pub author: Option<String>,
    pub tags: Vec<String>,
    /// Английские тексты; прежние клиенты поле не читают.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub en: Option<PublicTexts>,
    pub file_name: Option<String>,
    pub file_size: i64,
    pub download_url: Option<String>,
    pub documentation_url: Option<String>,
    pub links: Vec<ResourceLink>,
    pub installation_type: String,
    pub supported_versions: Vec<String>,
    pub published_at: NetDate,
    pub updated_at: NetDate,
    pub is_featured: bool,
    pub is_free: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub owner_only: bool,
    pub checksum: Option<String>,
    pub package: Option<PublicPackage>,
    pub packages: Vec<PublicPackage>,
}

/// Тексты карточки на английском; пустого поля в ответе нет — клиент покажет основное.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct PublicTexts {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub long_description: Option<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub category: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

impl PublicTexts {
    fn of(t: &crate::storage::ResourceTexts) -> PublicTexts {
        PublicTexts { description: t.description.clone(), long_description: t.long_description.clone(), category: t.category.clone(), author: t.author.clone(), tags: t.tags.clone() }
    }
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct PublicPackage {
    pub id: String,
    pub version: Option<String>,
    pub mode: String,
    pub installer_path: Option<String>,
    pub detection: InstallDetection,
    pub files: Vec<PublicPackageFile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub portable_exe: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installer_args: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<eh_shared::install_recipe::PluginTarget>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Для пользователя — только тип сборки, автор, архитектура и предупреждения о файлах.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build: Option<PublicBuild>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct PublicBuild {
    pub kind: eh_shared::build_info::BuildKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<eh_shared::build_info::Finding>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct PublicPackageFile {
    pub name: String,
    pub size_bytes: i64,
    pub url: String,
    /// Проверенный сервером SHA-256: клиент сверяет скачанный файл и не запустит подменённый.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogEnvelope {
    pub version: String,
    pub last_updated: NetDate,
    pub resources: Vec<PublicResource>,
}

/// Как Uri.EscapeDataString: всё, кроме unreserved, кодируется.
pub fn escape(s: &str) -> String {
    const UNRESERVED: &percent_encoding::AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~');
    utf8_percent_encode(s, UNRESERVED).to_string()
}

fn to_public_package(p: &InstallPackage, files_url: &str) -> PublicPackage {
    PublicPackage {
        id: p.id.clone(),
        version: p.version.clone(),
        mode: p.mode.clone(),
        installer_path: p.installer_path.clone(),
        detection: p.detection.clone(),
        files: p
            .files
            .iter()
            .enumerate()
            .map(|(i, f)| PublicPackageFile { name: f.name.clone(), size_bytes: f.size_bytes, url: format!("{files_url}{i}"), sha256: f.sha256.clone() })
            .collect(),
        method: p.method.clone(),
        portable_exe: p.portable_exe.clone(),
        installer_args: p.installer_args.clone(),
        target: p.target.clone(),
        host: p.host.clone(),
        build: p.build.as_ref().map(|b| PublicBuild { kind: b.kind, author: b.author.clone(), arch: b.arch.clone(), findings: b.findings.clone() }),
    }
}

impl PublicResource {
    pub fn from_record(r: &ResourceRecord, base_url: &str) -> PublicResource {
        let id = escape(&r.id);
        PublicResource {
            id: r.id.clone(),
            slug: r.slug.clone(),
            title: r.title.clone(),
            description: r.description.clone(),
            long_description: r.long_description.clone(),
            kind_compat: if r.kind == "Program" { "Other".into() } else { r.kind.clone() },
            kind: r.kind.clone(),
            application: r.application.clone(),
            category: r.category.clone(),
            thumbnail: r.banner.as_ref().map(|_| format!("{base_url}/api/v1/resources/{id}/banner")),
            version: r.version.clone(),
            author: r.author.clone(),
            tags: r.tags.clone(),
            en: r.en.as_ref().map(PublicTexts::of),
            file_name: r.file_name.clone().or_else(|| r.source.file_name.clone()),
            file_size: if r.file_size > 0 { r.file_size } else { r.source.size_bytes },
            download_url: Some(format!("{base_url}/api/v1/resources/{id}/download")),
            documentation_url: r.documentation_url.clone(),
            links: r.links.clone(),
            installation_type: r.installation_type.clone(),
            supported_versions: r.supported_versions.clone(),
            published_at: r.published_at,
            updated_at: r.updated_at,
            is_featured: r.is_featured,
            is_free: r.is_free,
            owner_only: r.status == "private",
            checksum: r.checksum.clone().or_else(|| r.source.sha256.as_ref().filter(|s| !s.is_empty()).map(|s| format!("sha256:{s}"))),
            // Непроверенные версии в каталог не попадают; основной становится первая проверенная
            package: r
                .all_packages()
                .into_iter()
                .find(|p| !p.pending)
                .filter(|p| !p.files.is_empty())
                .map(|p| to_public_package(p, &format!("{base_url}/api/v1/resources/{id}/files/"))),
            packages: r
                .all_packages()
                .into_iter()
                .filter(|p| !p.files.is_empty() && !p.id.is_empty() && !p.pending)
                .map(|p| to_public_package(p, &format!("{base_url}/api/v1/resources/{id}/packages/{}/files/", escape(&p.id))))
                .collect(),
        }
    }
}

pub fn build_envelope(catalog: &CatalogData, base_url: &str) -> CatalogEnvelope {
    build_envelope_for(catalog, base_url, false)
}

fn build_envelope_for(catalog: &CatalogData, base_url: &str, owner: bool) -> CatalogEnvelope {
    CatalogEnvelope {
        version: catalog.version.clone(),
        last_updated: catalog.last_updated,
        resources: catalog.resources.iter().filter(|r| r.visible_in_catalog(owner)).map(|r| PublicResource::from_record(r, base_url)).collect(),
    }
}

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/v1/catalog", get(catalog))
        .route("/api/v1/resources", get(resources))
        .route("/api/v1/resources/{id}", get(resource))
        .route("/api/v1/resources/{id}/download", get(download))
        .route("/api/v1/resources/{id}/banner", get(banner))
        .route("/api/v1/health", get(health))
}

pub fn private_response(mut response: Response) -> Response {
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    response.headers_mut().insert(header::VARY, HeaderValue::from_static("Authorization"));
    response
}

async fn is_owner(state: &Shared, headers: &HeaderMap) -> Result<bool, Response> {
    Ok(state.current_session(headers).await?.is_some_and(|s| s.user.role == UserRole::Owner))
}

#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct CatalogOptions {
    #[serde(default)]
    include_private: bool,
}

async fn catalog(State(state): State<Shared>, Extension(info): Extension<ClientInfo>, headers: HeaderMap, Query(q): Query<CatalogOptions>) -> Response {
    let owner = match is_owner(&state, &headers).await {
        Ok(owner) => owner && q.include_private,
        Err(r) => return r,
    };
    match state.catalog.load_catalog().await {
        Ok(c) => private_response(ok_json(&build_envelope_for(&c, &state.base_url(&headers, &info), owner))),
        Err(e) => internal(e),
    }
}

#[derive(serde::Deserialize, Default)]
struct Filters {
    #[serde(default, rename = "includePrivate")]
    include_private: bool,
    query: Option<String>,
    application: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    featured: Option<String>,
}

fn contains_ci(hay: &str, needle: &str) -> bool {
    hay.to_lowercase().contains(&needle.to_lowercase())
}

async fn resources(State(state): State<Shared>, Extension(info): Extension<ClientInfo>, headers: HeaderMap, Query(q): Query<Filters>) -> Response {
    let owner = match is_owner(&state, &headers).await {
        Ok(owner) => owner && q.include_private,
        Err(r) => return r,
    };
    let catalog = match state.catalog.load_catalog().await {
        Ok(c) => c,
        Err(e) => return internal(e),
    };
    let mut env = build_envelope_for(&catalog, &state.base_url(&headers, &info), owner);
    if let Some(query) = q.query.filter(|v| !v.trim().is_empty()) {
        env.resources.retain(|r| {
            contains_ci(&r.title, &query)
                || contains_ci(&r.description, &query)
                || contains_ci(&r.category, &query)
                || contains_ci(&r.application, &query)
                || contains_ci(&r.kind_compat, &query)
                || r.tags.iter().any(|t| contains_ci(t, &query))
        });
    }
    if let Some(app) = q.application.filter(|v| !v.trim().is_empty()) {
        env.resources.retain(|r| r.application.eq_ignore_ascii_case(&app) || r.application.to_lowercase() == app.to_lowercase());
    }
    if let Some(t) = q.kind.filter(|v| !v.trim().is_empty()) {
        env.resources.retain(|r| r.kind_compat.to_lowercase() == t.to_lowercase());
    }
    if q.featured.as_deref().is_some_and(|f| f.trim().eq_ignore_ascii_case("true")) {
        env.resources.retain(|r| r.is_featured);
    }
    private_response(ok_json(&env))
}

async fn resource(State(state): State<Shared>, Extension(info): Extension<ClientInfo>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let owner = match is_owner(&state, &headers).await {
        Ok(owner) => owner,
        Err(r) => return r,
    };
    match state.catalog.find(&id).await {
        Ok(Some(r)) if r.visible_in_catalog(owner) => private_response(ok_json(&PublicResource::from_record(&r, &state.base_url(&headers, &info)))),
        Ok(_) => message(StatusCode::NOT_FOUND, "Ресурс не найден."),
        Err(e) => internal(e),
    }
}

/// Файл карточки отдаётся только с сессией, как и файлы версий: без входа сервер не
/// должен работать анонимным проксирующим зеркалом для Telegram и внешних ссылок.
async fn download(State(state): State<Shared>, Path(id): Path<String>, headers: HeaderMap) -> Response {
    let owner = match state.current_session(&headers).await {
        Ok(Some(s)) => s.user.role == UserRole::Owner,
        Ok(None) => return message(StatusCode::UNAUTHORIZED, "Войдите в аккаунт, чтобы скачивать программы."),
        Err(r) => return r,
    };
    let record = match state.catalog.find(&id).await {
        Ok(Some(r)) if r.visible_in_catalog(owner) => r,
        Ok(_) => return message(StatusCode::NOT_FOUND, "Ресурс не найден."),
        Err(e) => return internal(e),
    };
    if let Some(u) = state.sources.describe_unsupported(&record.source) {
        return message(StatusCode::SERVICE_UNAVAILABLE, u);
    }
    let name = record.file_name.clone().or_else(|| record.source.file_name.clone()).unwrap_or_else(|| format!("{}.zip", record.slug));
    let response = stream_source(&state, &record.source, "application/octet-stream", Some(name)).await;
    if record.status == "private" {
        private_response(response)
    } else {
        response
    }
}

async fn banner(State(state): State<Shared>, Path(id): Path<String>, headers: HeaderMap) -> Response {
    let owner = match is_owner(&state, &headers).await {
        Ok(owner) => owner,
        Err(r) => return r,
    };
    match state.catalog.find(&id).await {
        Ok(Some(r)) if r.visible_in_catalog(owner) && r.banner.is_some() => {
            let b = r.banner.unwrap();
            let response = stream_source(&state, &b, content_type_for_image(b.file_name.as_deref()), None).await;
            if r.status == "private" {
                private_response(response)
            } else {
                response
            }
        }
        Ok(_) => status_only(StatusCode::NOT_FOUND),
        Err(e) => internal(e),
    }
}

async fn health(State(state): State<Shared>) -> Response {
    json_response(StatusCode::OK, json!({ "ok": true, "telegram": state.config.telegram_configured(), "diagnostics":state.diagnostics.snapshot() }))
}

pub fn content_type_for_image(name: Option<&str>) -> &'static str {
    let ext = name.and_then(|n| n.rsplit_once('.').map(|(_, e)| e.to_lowercase())).unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        _ => "application/octet-stream",
    }
}

/// `attachment; filename*=UTF-8''...` — как ContentDispositionHeaderValue с FileNameStar.
pub fn attachment(name: &str) -> HeaderValue {
    const SET: &percent_encoding::AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~');
    let encoded = utf8_percent_encode(name, SET).to_string();
    HeaderValue::from_str(&format!("attachment; filename*=UTF-8''{encoded}")).unwrap_or_else(|_| HeaderValue::from_static("attachment"))
}

/// Отдача файла источника потоком, без загрузки в память.
pub async fn stream_source(state: &Shared, source: &FileSourceRef, content_type: &'static str, attachment_name: Option<String>) -> Response {
    if !state.sources.is_supported(source) {
        return status_only(StatusCode::NOT_FOUND);
    }
    match state.sources.open(source).await {
        Ok(opened) => {
            let mut response = Response::new(Body::from_stream(opened.stream.map(|r| r.map_err(axum::Error::new))));
            let h = response.headers_mut();
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
            if let Some(len) = opened.length.filter(|l| *l > 0) {
                h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
            }
            // Скачивание — вложение с именем; обложка показывается как картинка
            if let Some(name) = attachment_name.filter(|n| !n.is_empty()) {
                h.insert(header::CONTENT_DISPOSITION, attachment(&name));
            }
            response
        }
        Err(SourceError::Telegram(m)) => {
            tracing::warn!("Telegram не отдал файл: {m}");
            message(StatusCode::BAD_GATEWAY, format!("Хранилище недоступно: {m}"))
        }
        Err(SourceError::Http(m)) => {
            tracing::warn!("Внешний источник недоступен: {m}");
            message(StatusCode::BAD_GATEWAY, format!("Источник файла недоступен: {m}"))
        }
        Err(SourceError::NotFound(_)) => message(StatusCode::NOT_FOUND, "Файл источника не найден на сервере."),
        Err(SourceError::Io(m)) => message(StatusCode::BAD_GATEWAY, format!("Источник файла недоступен: {m}")),
    }
}
