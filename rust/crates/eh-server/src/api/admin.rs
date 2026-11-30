//! Админ-API карточек, файлов и Telegram (перенос Endpoints.MapAdminEndpoints).

use axum::body::Bytes;
use axum::extract::{Multipart, Path, State};
use axum::http::StatusCode;
use axum::middleware;
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use chrono::Utc;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use super::packages::{self, PackageInput};
use super::public::{content_type_for_image, stream_source};
use crate::app::{internal, json_response, message, ok_json, require_body, status_only, Shared};
use crate::json_ci::null_default;
use crate::sources::ssrf;
use crate::storage::{FileSourceRef, InstallPackage, ResourceLink, ResourceRecord};
use crate::telegram::bot_api::{MAX_BOT_DOWNLOAD_BYTES, MAX_BOT_UPLOAD_BYTES};
use crate::time::NetDate;

const RESOURCE_TYPES: [&str; 10] = ["Plugin", "Script", "Program", "Preset", "Overlay", "Sound", "Texture", "Template", "Extension", "Other"];
const INSTALLATION_TYPES: [&str; 5] = ["Manual", "CopyToFolder", "Installer", "Script", "Extension"];
/// Программы, для которых бывают ресурсы. Для плагина или скрипта это ещё и нужная
/// программа: клиент проверит её перед установкой (`eh_client::requirements::EDITORS`).
const APPLICATIONS: [&str; 7] = ["After Effects", "Premiere Pro", "Photoshop", "Illustrator", "DaVinci Resolve", "Blender", "Cinema 4D"];

/// Каноническое название программы («after effects» → «After Effects»).
pub fn application_name(name: &str) -> Option<&'static str> {
    APPLICATIONS.iter().find(|a| a.eq_ignore_ascii_case(name.trim())).copied()
}

#[derive(Deserialize, Default, Clone)]
#[serde(rename_all = "camelCase", default)]
pub struct AdminResourceInput {
    pub slug: Option<String>,
    #[serde(deserialize_with = "null_default")]
    pub title: String,
    pub description: Option<String>,
    pub long_description: Option<String>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    #[serde(deserialize_with = "null_default")]
    pub application: String,
    pub category: Option<String>,
    pub version: Option<String>,
    pub author: Option<String>,
    pub tags: Option<Vec<String>>,
    pub supported_versions: Option<Vec<String>>,
    pub installation_type: Option<String>,
    pub file_name: Option<String>,
    pub file_size: Option<i64>,
    pub checksum: Option<String>,
    pub is_featured: bool,
    pub is_free: Option<bool>,
    pub source: Option<FileSourceRef>,
    pub package: Option<PackageInput>,
    pub packages: Option<Vec<PackageInput>>,
    pub note: Option<String>,
    pub documentation_url: Option<String>,
    pub links: Option<Vec<Option<ResourceLink>>>,
    pub status: Option<String>,
    #[serde(with = "crate::time::opt_json")]
    pub scheduled_at: Option<chrono::DateTime<Utc>>,
}

/// Карточка для админки: всё, что нужно форме, включая черновики и источник.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdminView {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub description: String,
    pub long_description: Option<String>,
    #[serde(rename = "type")]
    pub kind: String,
    pub application: String,
    pub category: Option<String>,
    pub version: Option<String>,
    pub author: Option<String>,
    pub tags: Vec<String>,
    pub supported_versions: Vec<String>,
    pub installation_type: String,
    pub file_name: Option<String>,
    pub file_size: i64,
    pub checksum: Option<String>,
    pub is_featured: bool,
    pub is_free: bool,
    pub status: String,
    #[serde(with = "crate::time::opt_json")]
    pub scheduled_at: Option<chrono::DateTime<Utc>>,
    pub schedule_error: Option<String>,
    pub note: Option<String>,
    pub documentation_url: Option<String>,
    pub links: Vec<ResourceLink>,
    pub published_at: NetDate,
    pub updated_at: NetDate,
    pub package: Option<InstallPackage>,
    pub extra_packages: Vec<InstallPackage>,
    pub source: FileSourceRef,
    pub banner: Option<FileSourceRef>,
}

impl AdminView {
    pub fn of(r: &ResourceRecord) -> AdminView {
        AdminView {
            id: r.id.clone(),
            slug: r.slug.clone(),
            title: r.title.clone(),
            description: r.description.clone(),
            long_description: r.long_description.clone(),
            kind: r.kind.clone(),
            application: r.application.clone(),
            category: Some(r.category.clone()),
            version: Some(r.version.clone()),
            author: r.author.clone(),
            tags: r.tags.clone(),
            supported_versions: r.supported_versions.clone(),
            installation_type: r.installation_type.clone(),
            file_name: r.file_name.clone().or_else(|| r.source.file_name.clone()),
            file_size: if r.file_size > 0 { r.file_size } else { r.source.size_bytes },
            checksum: r.checksum.clone(),
            is_featured: r.is_featured,
            is_free: r.is_free,
            status: r.status.clone(),
            scheduled_at: r.scheduled_at,
            schedule_error: r.schedule_error.clone(),
            note: r.note.clone(),
            documentation_url: r.documentation_url.clone(),
            links: r.links.clone(),
            published_at: r.published_at,
            updated_at: r.updated_at,
            package: r.package.clone(),
            extra_packages: r.extra_packages.clone(),
            source: r.source.clone(),
            banner: r.banner.clone(),
        }
    }
}

pub fn routes(state: &Shared) -> Router<Shared> {
    Router::new()
        .route("/admin/api/resources", get(list).post(create))
        .route("/admin/api/resources/{id}", get(get_one).put(update).delete(delete))
        .route("/admin/api/resources/{id}/duplicate", post(duplicate))
        .route("/admin/api/trash", get(trash))
        .route("/admin/api/trash/{name}/restore", post(restore))
        .route("/admin/api/resources/{id}/publish", post(publish))
        .route("/admin/api/resources/{id}/unpublish", post(unpublish))
        .route("/admin/api/resources/{id}/hide", post(hide))
        .route("/admin/api/resources/{id}/banner", get(get_banner).post(upload_banner))
        .route("/admin/api/telegram/status", get(telegram_status))
        .route("/admin/api/telegram/documents", get(telegram_documents))
        .route("/admin/api/telegram/check-link", post(check_link))
        .route("/admin/api/telegram/verify-file", post(verify_file))
        .route("/admin/api/telegram/upload", post(telegram_upload))
        .route("/admin/api/files/check-external", post(check_external))
        .route("/admin/api/files/upload", post(upload_file))
        .route("/admin/api/sources/hash", post(source_hash))
        .route_layer(middleware::from_fn_with_state(state.clone(), crate::auth::endpoints::require_owner))
}

// ---------------------------------------------------------------- slug и id

/// Как Slugify в C#: буквы, цифры, «_» и «.», остальное — один дефис.
pub fn slugify(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last_dash = true;
    for ch in text.to_lowercase().chars() {
        if ch.is_alphanumeric() || ch == '_' || ch == '.' {
            out.push(ch);
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

pub fn new_id(slug: Option<&str>, title: &str) -> String {
    let mut basis = match slug.filter(|s| !s.trim().is_empty()) {
        Some(s) => slugify(s),
        None => slugify(title),
    };
    if basis.is_empty() {
        basis = "resource".into();
    }
    let full = format!("{basis}-{}", uuid::Uuid::new_v4().simple());
    let take = (basis.chars().count() + 9).min(48);
    full.chars().take(take).collect()
}

fn capitalize(allowed: &[&str], value: &str) -> String {
    allowed.iter().find(|a| a.eq_ignore_ascii_case(value)).map(|s| s.to_string()).unwrap_or_else(|| value.to_string())
}

fn normalize_links(input: Option<&Vec<Option<ResourceLink>>>) -> Result<Vec<ResourceLink>, String> {
    let Some(input) = input else { return Ok(vec![]) };
    if input.len() > 8 {
        return Err("Слишком много дополнительных ссылок — максимум 8.".into());
    }
    let mut out = vec![];
    for link in input.iter().flatten() {
        let url = link.url.trim();
        let label = link.label.trim();
        if url.is_empty() && label.is_empty() {
            continue;
        }
        if url.is_empty() || label.is_empty() {
            return Err("У дополнительной ссылки нужны и название, и адрес.".into());
        }
        if let Some(e) = ssrf::validate_url(Some(url)) {
            return Err(format!("Ссылка «{label}»: {e}"));
        }
        out.push(ResourceLink { label: label.chars().filter(|c| !c.is_control()).take(60).collect(), url: url.to_string() });
    }
    Ok(out)
}

async fn validate_source(source: &mut FileSourceRef, state: &Shared) -> Option<String> {
    match source.kind.to_lowercase().as_str() {
        "telegram" => {
            if source.telegram_file_id.as_deref().is_none_or(|f| f.trim().is_empty()) {
                return Some("Для источника Telegram нужен file_id — выберите файл из списка обнаруженных.".into());
            }
        }
        "http" => {
            let e = if state.sources.allow_local_external_urls() {
                ssrf::validate_url_syntax_only(source.external_url.as_deref())
            } else {
                ssrf::validate_resolved(source.external_url.as_deref().unwrap_or("")).await
            };
            if e.is_some() {
                return e;
            }
        }
        "local" => {
            if source.local_path.as_deref().is_none_or(|p| p.trim().is_empty()) {
                return Some("Для локального источника нужен путь к файлу.".into());
            }
        }
        _ => return Some(format!("Неизвестный источник \"{}\". Допустимые: telegram, http, local.", source.kind)),
    }
    source.kind = source.kind.to_lowercase();
    None
}

/// Публикует карточку, если файл реально можно отдать. Возвращает причину отказа.
pub async fn try_publish(record: &mut ResourceRecord, state: &Shared) -> Option<String> {
    if record.package.is_some() {
        if let Some(problem) = packages::publish_problem(record) {
            return Some(format!("Файл недоступен: {problem}"));
        }
        record.status = "published".into();
        record.scheduled_at = None;
        if record.published_at.is_default() {
            record.published_at = NetDate::now();
        }
        return None;
    }
    if let Some(u) = state.sources.describe_unsupported(&record.source) {
        return Some(u);
    }
    let probe = state.sources.probe(&record.source).await;
    if !probe.available {
        return Some(format!("Файл недоступен: {}", probe.error.unwrap_or_default()));
    }
    record.status = "published".into();
    record.scheduled_at = None;
    if record.published_at.is_default() {
        record.published_at = NetDate::now();
    }
    record.source.size_bytes = probe.size_bytes;
    if record.file_name.as_deref().is_none_or(|n| n.is_empty()) {
        record.file_name = probe.file_name;
    }
    if record.file_size <= 0 {
        record.file_size = probe.size_bytes;
    }
    None
}

async fn apply_input(record: &mut ResourceRecord, input: &AdminResourceInput, state: &Shared) -> Option<String> {
    if input.title.trim().is_empty() {
        return Some("Название обязательно.".into());
    }
    let kind = input.kind.clone().unwrap_or_else(|| "Other".into());
    if !RESOURCE_TYPES.iter().any(|t| t.eq_ignore_ascii_case(&kind)) {
        return Some(format!("Неизвестный тип \"{kind}\". Допустимые: {}.", RESOURCE_TYPES.join(", ")));
    }
    let installation = input.installation_type.clone().unwrap_or_else(|| "Manual".into());
    if !INSTALLATION_TYPES.iter().any(|t| t.eq_ignore_ascii_case(&installation)) {
        return Some(format!("Неизвестный способ установки \"{installation}\". Допустимые: {}.", INSTALLATION_TYPES.join(", ")));
    }
    if !APPLICATIONS.iter().any(|a| a.eq_ignore_ascii_case(&input.application)) {
        return Some(format!("Неизвестная программа \"{}\". Допустимые: {}.", input.application, APPLICATIONS.join(", ")));
    }
    let documentation = input.documentation_url.as_deref().map(str::trim).filter(|d| !d.is_empty()).map(str::to_string);
    if let Some(d) = &documentation {
        if let Some(e) = ssrf::validate_url(Some(d)) {
            return Some(format!("Ссылка на документацию: {e}"));
        }
    }
    let links = match normalize_links(input.links.as_ref()) {
        Ok(l) => l,
        Err(e) => return Some(e),
    };
    // Поля slug, версий, «Бесплатно» и заметки в форме нет: не прислали — остаются прежними
    let mut slug = match input.slug.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(s) => slugify(s),
        None if !record.slug.is_empty() => record.slug.clone(),
        None => slugify(&input.title),
    };
    if slug.is_empty() {
        return Some("Не удалось построить slug из названия.".into());
    }
    let catalog = match state.catalog.load_catalog().await {
        Ok(c) => c,
        Err(e) => return Some(e.to_string()),
    };
    let taken = |candidate: &str| catalog.resources.iter().any(|r| r.id != record.id && r.slug.eq_ignore_ascii_case(candidate));
    let auto_slug = input.slug.as_deref().is_none_or(|s| s.trim().is_empty()) && record.slug.is_empty();
    // Та же программа другой версии получает адрес с номером версии; той же версии — дубликат
    if taken(&slug) && auto_slug && input.version.as_deref().is_some_and(|v| !v.trim().is_empty()) {
        let version = input.version.as_deref().unwrap().trim();
        if let Some(same) = catalog.resources.iter().find(|r| {
            r.id != record.id
                && r.title.trim().eq_ignore_ascii_case(input.title.trim())
                && r.version.trim().eq_ignore_ascii_case(version)
                && r.application.eq_ignore_ascii_case(&input.application)
        }) {
            return Some(format!("Карточка «{}» версии {} уже есть. Измените версию или название.", same.title, same.version));
        }
        let with_version = slugify(&format!("{} {version}", input.title));
        if !with_version.is_empty() {
            slug = with_version;
        }
    }
    if taken(&slug) {
        return Some(if auto_slug {
            format!("Карточка с названием «{}» уже есть. Измените название или версию.", input.title.trim())
        } else {
            format!("Slug \"{slug}\" уже занят другой карточкой.")
        });
    }
    drop(catalog);

    record.slug = slug;
    record.title = input.title.trim().to_string();
    record.description = input.description.as_deref().unwrap_or("").trim().to_string();
    record.long_description = input.long_description.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    record.kind = capitalize(&RESOURCE_TYPES, &kind);
    record.application = capitalize(&APPLICATIONS, &input.application);
    record.category = input.category.as_deref().unwrap_or("").trim().to_string();
    // Пустая версия — «не указана», а не придуманная 1.0.0
    record.version = input.version.as_deref().map(str::trim).unwrap_or("").to_string();
    record.author = input.author.as_deref().map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
    record.tags = {
        let mut seen: Vec<String> = vec![];
        for t in input.tags.iter().flatten().map(|t| t.trim()).filter(|t| !t.is_empty()) {
            if !seen.iter().any(|s| s == t) {
                seen.push(t.to_string());
            }
        }
        seen
    };
    if let Some(sv) = &input.supported_versions {
        record.supported_versions = sv.iter().map(|t| t.trim()).filter(|t| !t.is_empty()).map(str::to_string).collect();
    }
    record.installation_type = capitalize(&INSTALLATION_TYPES, &installation);
    record.is_featured = input.is_featured;
    if let Some(free) = input.is_free {
        record.is_free = free;
    }
    record.file_name = input.file_name.as_deref().map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
    record.checksum = input.checksum.as_deref().map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
    if let Some(note) = &input.note {
        record.note = Some(note.trim().to_string()).filter(|n| !n.is_empty());
    }
    record.documentation_url = documentation;
    record.links = links;

    if let Some(source) = &input.source {
        let mut source = source.clone();
        if let Some(e) = validate_source(&mut source, state).await {
            return Some(e);
        }
        record.source = source;
    }
    if let Some(size) = input.file_size.filter(|s| *s > 0) {
        record.file_size = size;
    } else if record.source.size_bytes > 0 {
        record.file_size = record.source.size_bytes;
    }
    // Новая админка шлёт все версии списком, старая — один пакет
    if let Some(list) = &input.packages {
        if let Some(e) = packages::apply_all(record, list, state.posts.as_ref()).await {
            return Some(e);
        }
    } else if let Some(p) = &input.package {
        if let Some(e) = packages::apply(record, p, state.posts.as_ref()).await {
            return Some(e);
        }
    }
    if let Some(status) = input.status.as_deref().filter(|s| !s.trim().is_empty()) {
        let status = status.trim().to_lowercase();
        match status.as_str() {
            "published" => {
                if let Some(e) = try_publish(record, state).await {
                    return Some(e);
                }
                record.scheduled_at = None;
            }
            "scheduled" => {
                let Some(at) = input.scheduled_at else { return Some("Укажите дату и время публикации.".into()) };
                if at > Utc::now() + chrono::Duration::days(5 * 365) {
                    return Some("Дата публикации слишком далеко в будущем.".into());
                }
                // Пакет без всех частей не опубликуется и по расписанию: говорим сразу
                if record.package.is_some() {
                    if let Some(problem) = packages::publish_problem(record) {
                        return Some(format!("Запланировать нельзя: {problem}"));
                    }
                }
                record.status = "scheduled".into();
                record.scheduled_at = Some(at);
                record.schedule_error = None;
            }
            "draft" | "hidden" => {
                record.status = status;
                record.scheduled_at = None;
            }
            _ => return Some(format!("Неизвестный статус \"{}\". Допустимые: draft, published, scheduled, hidden.", input.status.as_deref().unwrap_or(""))),
        }
    }
    mark_document_bound(state, record).await;
    None
}

/// Журнал обнаруженных документов помнит, к какой карточке привязан файл.
async fn mark_document_bound(state: &Shared, record: &ResourceRecord) {
    let bound = if record.source.kind == "telegram" { record.source.telegram_file_id.clone() } else { None };
    let id = record.id.clone();
    let _ = state
        .catalog
        .update_discovered(|data| {
            for d in &mut data.documents {
                if bound.as_deref() == Some(d.file_id.as_str()) {
                    d.bound_resource_id = Some(id.clone());
                } else if d.bound_resource_id.as_deref() == Some(id.as_str()) {
                    d.bound_resource_id = None;
                }
            }
        })
        .await;
}

// ---------------------------------------------------------------- карточки

async fn list(State(state): State<Shared>) -> Response {
    match state.catalog.load_catalog().await {
        Ok(mut c) => {
            c.resources.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
            ok_json(&c.resources.iter().map(AdminView::of).collect::<Vec<_>>())
        }
        Err(e) => internal(e),
    }
}

async fn get_one(State(state): State<Shared>, Path(id): Path<String>) -> Response {
    match state.catalog.find(&id).await {
        Ok(Some(r)) => ok_json(&AdminView::of(&r)),
        Ok(None) => message(StatusCode::NOT_FOUND, "Карточка не найдена."),
        Err(e) => internal(e),
    }
}

async fn create(State(state): State<Shared>, body: Bytes) -> Response {
    let input: AdminResourceInput = match require_body(&body) {
        Ok(i) => i,
        Err(r) => return r,
    };
    let mut record = ResourceRecord { id: new_id(input.slug.as_deref(), &input.title), ..Default::default() };
    if let Some(e) = apply_input(&mut record, &input, &state).await {
        return message(StatusCode::UNPROCESSABLE_ENTITY, e);
    }
    match state.catalog.upsert(record).await {
        Ok(saved) => json_response(StatusCode::CREATED, serde_json::to_value(AdminView::of(&saved)).unwrap_or_default()),
        Err(e) => internal(e),
    }
}

async fn update(State(state): State<Shared>, Path(id): Path<String>, body: Bytes) -> Response {
    let input: AdminResourceInput = match require_body(&body) {
        Ok(i) => i,
        Err(r) => return r,
    };
    let mut record = match state.catalog.find(&id).await {
        Ok(Some(r)) => r,
        Ok(None) => return message(StatusCode::NOT_FOUND, "Карточка не найдена."),
        Err(e) => return internal(e),
    };
    if let Some(e) = apply_input(&mut record, &input, &state).await {
        return message(StatusCode::UNPROCESSABLE_ENTITY, e);
    }
    match state.catalog.upsert(record).await {
        Ok(saved) => ok_json(&AdminView::of(&saved)),
        Err(e) => internal(e),
    }
}

async fn duplicate(State(state): State<Shared>, Path(id): Path<String>) -> Response {
    let source = match state.catalog.find(&id).await {
        Ok(Some(r)) => r,
        Ok(None) => return message(StatusCode::NOT_FOUND, "Карточка не найдена."),
        Err(e) => return internal(e),
    };
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let raw = format!("{}-copy-{suffix}", source.slug);
    // Баннер не копируем: файл привязан к id исходной карточки
    let copy = ResourceRecord {
        id: new_id(None, &source.title),
        slug: slugify(&raw.chars().take(12).collect::<String>()),
        title: format!("{} (копия)", source.title),
        description: source.description.clone(),
        long_description: source.long_description.clone(),
        kind: source.kind.clone(),
        application: source.application.clone(),
        category: source.category.clone(),
        version: source.version.clone(),
        author: source.author.clone(),
        tags: source.tags.clone(),
        supported_versions: source.supported_versions.clone(),
        installation_type: source.installation_type.clone(),
        file_name: source.file_name.clone(),
        file_size: source.file_size,
        checksum: source.checksum.clone(),
        is_free: source.is_free,
        documentation_url: source.documentation_url.clone(),
        links: source.links.clone(),
        note: source.note.clone(),
        status: "draft".into(),
        source: source.source.clone(),
        ..Default::default()
    };
    match state.catalog.upsert(copy).await {
        Ok(saved) => json_response(StatusCode::CREATED, serde_json::to_value(AdminView::of(&saved)).unwrap_or_default()),
        Err(e) => internal(e),
    }
}

async fn delete(State(state): State<Shared>, Path(id): Path<String>) -> Response {
    match state.catalog.delete(&id).await {
        Ok(true) => json_response(StatusCode::OK, json!({ "message": "Карточка удалена." })),
        Ok(false) => message(StatusCode::NOT_FOUND, "Карточка не найдена."),
        Err(e) => internal(e),
    }
}

async fn trash(State(state): State<Shared>) -> Response {
    let items: Vec<_> = state.catalog.list_trash().into_iter().map(|(name, r)| json!({ "name": name, "id": r.id, "title": r.title })).collect();
    ok_json(&items)
}

async fn restore(State(state): State<Shared>, Path(name): Path<String>) -> Response {
    match state.catalog.restore_from_trash(&name).await {
        Ok(Some(r)) => json_response(StatusCode::OK, json!({ "message": "Карточка восстановлена.", "id": r.id })),
        Ok(None) => message(StatusCode::NOT_FOUND, "В корзине такой карточки нет."),
        Err(e) => internal(e),
    }
}

async fn publish(State(state): State<Shared>, Path(id): Path<String>) -> Response {
    let mut record = match state.catalog.find(&id).await {
        Ok(Some(r)) => r,
        Ok(None) => return message(StatusCode::NOT_FOUND, "Карточка не найдена."),
        Err(e) => return internal(e),
    };
    if let Some(e) = try_publish(&mut record, &state).await {
        let code = if e.starts_with("Файл недоступен") { StatusCode::CONFLICT } else { StatusCode::UNPROCESSABLE_ENTITY };
        return message(code, e);
    }
    match state.catalog.upsert(record).await {
        Ok(saved) => ok_json(&AdminView::of(&saved)),
        Err(e) => internal(e),
    }
}

async fn set_status(state: Shared, id: String, status: &str) -> Response {
    let mut record = match state.catalog.find(&id).await {
        Ok(Some(r)) => r,
        Ok(None) => return message(StatusCode::NOT_FOUND, "Карточка не найдена."),
        Err(e) => return internal(e),
    };
    record.status = status.into();
    if status == "draft" {
        record.scheduled_at = None;
    }
    match state.catalog.upsert(record).await {
        Ok(saved) => ok_json(&AdminView::of(&saved)),
        Err(e) => internal(e),
    }
}

async fn unpublish(State(state): State<Shared>, Path(id): Path<String>) -> Response {
    set_status(state, id, "draft").await
}

async fn hide(State(state): State<Shared>, Path(id): Path<String>) -> Response {
    set_status(state, id, "hidden").await
}

async fn get_banner(State(state): State<Shared>, Path(id): Path<String>) -> Response {
    match state.catalog.find(&id).await {
        Ok(Some(r)) if r.banner.is_some() => {
            let b = r.banner.unwrap();
            stream_source(&state, &b, content_type_for_image(b.file_name.as_deref()), None).await
        }
        Ok(_) => status_only(StatusCode::NOT_FOUND),
        Err(e) => internal(e),
    }
}

/// Первый файл формы: имя и содержимое (с ограничением размера).
async fn read_form_file(mut multipart: Multipart, max: u64) -> Result<Option<(String, Vec<u8>)>, Response> {
    while let Ok(Some(field)) = multipart.next_field().await {
        if field.file_name().is_none() {
            continue;
        }
        let name = field.file_name().unwrap_or("").to_string();
        let mut data = Vec::new();
        let mut field = field;
        while let Some(chunk) = field.chunk().await.map_err(|_| status_only(StatusCode::BAD_REQUEST))? {
            data.extend_from_slice(&chunk);
            if data.len() as u64 > max {
                return Err(status_only(StatusCode::PAYLOAD_TOO_LARGE));
            }
        }
        return Ok(Some((name, data)));
    }
    Ok(None)
}

fn base_file_name(name: &str) -> String {
    name.replace('\\', "/").rsplit('/').next().unwrap_or("").to_string()
}

async fn upload_banner(State(state): State<Shared>, Path(id): Path<String>, multipart: Multipart) -> Response {
    let mut record = match state.catalog.find(&id).await {
        Ok(Some(r)) => r,
        Ok(None) => return message(StatusCode::NOT_FOUND, "Карточка не найдена."),
        Err(e) => return internal(e),
    };
    let (name, data) = match read_form_file(multipart, crate::app::BANNER_BYTES + crate::app::MULTIPART_OVERHEAD).await {
        Ok(Some(f)) => f,
        Ok(None) => return status_only(StatusCode::BAD_REQUEST),
        Err(r) => return r,
    };
    if data.is_empty() {
        return message(StatusCode::UNPROCESSABLE_ENTITY, "Пустой файл баннера.");
    }
    if data.len() as u64 > crate::app::BANNER_BYTES {
        return message(StatusCode::UNPROCESSABLE_ENTITY, "Баннер больше 5 МБ — это много для обложки.");
    }
    let ext = name.rsplit_once('.').map(|(_, e)| format!(".{}", e.to_lowercase())).unwrap_or_default();
    if !matches!(ext.as_str(), ".png" | ".jpg" | ".jpeg" | ".webp") {
        return message(StatusCode::UNPROCESSABLE_ENTITY, "Баннер: только png, jpg или webp.");
    }
    // Тот же механизм, что у обложек из поста и созданных автоматически
    if let Err(e) = super::covers::store_banner(&state, &mut record, &base_file_name(&name), &data, false).await {
        return message(StatusCode::UNPROCESSABLE_ENTITY, e);
    }
    match state.catalog.upsert(record).await {
        Ok(saved) => json_response(StatusCode::OK, json!({ "message": "Баннер сохранён.", "banner": AdminView::of(&saved).banner })),
        Err(e) => internal(e),
    }
}

// ---------------------------------------------------------------- Telegram

async fn telegram_status(State(state): State<Shared>) -> Response {
    let c = &state.config;
    let Some(bot) = state.sources.telegram().filter(|_| c.telegram_configured()) else {
        return json_response(
            StatusCode::OK,
            json!({
                "enabled": false,
                "tokenSet": c.telegram_token.is_some(),
                "channelSet": c.telegram_channel.is_some(),
                "message": "Задайте TELEGRAM_BOT_TOKEN и TELEGRAM_CHANNEL_ID, чтобы включить интеграцию."
            }),
        );
    };
    let channel = c.telegram_channel.clone().unwrap_or_default();
    let result = async {
        let me = bot.get_me().await?;
        let chat = bot.get_chat(&channel).await?;
        let member = bot.get_chat_member(&channel, me.id).await?;
        Ok::<_, crate::telegram::bot_api::TelegramError>((me, chat, member))
    }
    .await;
    match result {
        Ok((me, chat, member)) => {
            let admin = member.as_ref().is_some_and(|m| m.is_admin());
            json_response(
                StatusCode::OK,
                json!({
                    "enabled": true,
                    "polling": c.use_polling,
                    "botUsername": me.username,
                    "channelTitle": chat.title,
                    "channelUsername": chat.username,
                    "botIsAdmin": admin,
                    "message": if admin { "Бот на связи и видит посты канала." } else { "Бот не администратор канала — посты не видны. Добавьте его в администраторы." }
                }),
            )
        }
        Err(e) => json_response(StatusCode::OK, json!({ "enabled": false, "message": format!("Telegram недоступен: {}", e.0) })),
    }
}

async fn telegram_documents(State(state): State<Shared>) -> Response {
    match state.catalog.load_discovered().await {
        Ok(mut d) => {
            d.documents.sort_by(|a, b| b.seen_at.cmp(&a.seen_at));
            let items: Vec<_> = d
                .documents
                .iter()
                .map(|d| {
                    json!({
                        "fileId": d.file_id, "fileUniqueId": d.file_unique_id, "fileName": d.file_name, "sizeBytes": d.size_bytes,
                        "messageId": d.message_id, "messageLink": d.message_link, "seenAt": d.seen_at, "boundResourceId": d.bound_resource_id,
                        "withinBotLimit": d.size_bytes <= MAX_BOT_DOWNLOAD_BYTES
                    })
                })
                .collect();
            ok_json(&items)
        }
        Err(e) => internal(e),
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct UrlInput {
    url: Option<String>,
}

/// t.me/<канал>/<id> или t.me/c/<внутренний>/<id>: id сообщения и имя канала.
pub fn parse_telegram_link(url: Option<&str>) -> Option<(i64, Option<String>)> {
    let u = url::Url::parse(url?.trim()).ok()?;
    if !u.host_str()?.to_lowercase().ends_with("t.me") {
        return None;
    }
    let parts: Vec<&str> = u.path().split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() == 3 && parts[0].eq_ignore_ascii_case("c") {
        return parts[2].parse().ok().map(|id| (id, None));
    }
    if parts.len() == 2 {
        return parts[1].parse().ok().map(|id| (id, Some(parts[0].to_string())));
    }
    None
}

async fn check_link(State(state): State<Shared>, body: Bytes) -> Response {
    let input: UrlInput = match require_body(&body) {
        Ok(i) => i,
        Err(r) => return r,
    };
    let Some((message_id, channel)) = parse_telegram_link(input.url.as_deref()) else {
        return message(StatusCode::UNPROCESSABLE_ENTITY, "Ссылка не похожа на пост Telegram. Жду формат https://t.me/<канал>/<id>.");
    };
    let data = match state.catalog.load_discovered().await {
        Ok(d) => d,
        Err(e) => return internal(e),
    };
    let found = data.documents.iter().find(|d| {
        d.message_id == message_id
            && channel.as_ref().is_none_or(|c| d.message_link.as_deref().is_some_and(|l| l.to_lowercase().contains(&format!("/{}/", c.to_lowercase()))))
    });
    match found {
        None => message(
            StatusCode::NOT_FOUND,
            "Бот не видел этот пост. Bot API не умеет читать старые сообщения по ссылке — бот замечает только то, что отправлено в канал, пока он слушает. Перешлите архив в канал ещё раз (или отправьте через загрузку в Admin), и документ появится в списке обнаруженных.",
        ),
        Some(d) => json_response(
            StatusCode::OK,
            json!({ "fileId": d.file_id, "fileName": d.file_name, "sizeBytes": d.size_bytes, "messageId": d.message_id, "messageLink": d.message_link, "withinBotLimit": d.size_bytes <= MAX_BOT_DOWNLOAD_BYTES }),
        ),
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct VerifyInput {
    file_id: Option<String>,
    file_name: Option<String>,
}

async fn verify_file(State(state): State<Shared>, body: Bytes) -> Response {
    let input: VerifyInput = match require_body(&body) {
        Ok(i) => i,
        Err(r) => return r,
    };
    if state.sources.telegram().is_none() {
        return json_response(StatusCode::OK, json!({ "available": false, "message": "Telegram не настроен." }));
    }
    let Some(file_id) = input.file_id.filter(|f| !f.trim().is_empty()) else { return message(StatusCode::UNPROCESSABLE_ENTITY, "Не указан file_id.") };
    let source = FileSourceRef { kind: "telegram".into(), telegram_file_id: Some(file_id), file_name: input.file_name.clone(), ..Default::default() };
    let probe = state.sources.probe(&source).await;
    json_response(
        StatusCode::OK,
        json!({ "available": probe.available, "fileName": probe.file_name.or(input.file_name), "sizeBytes": probe.size_bytes, "message": probe.error }),
    )
}

async fn telegram_upload(State(state): State<Shared>, multipart: Multipart) -> Response {
    let Some(bot) = state.sources.telegram().cloned() else { return message(StatusCode::CONFLICT, "Telegram не настроен на сервере.") };
    let (name, data) = match read_form_file(multipart, crate::app::TELEGRAM_BYTES + crate::app::MULTIPART_OVERHEAD).await {
        Ok(Some(f)) => f,
        Ok(None) => return status_only(StatusCode::BAD_REQUEST),
        Err(r) => return r,
    };
    if data.is_empty() {
        return message(StatusCode::UNPROCESSABLE_ENTITY, "Пустой файл.");
    }
    if data.len() as i64 > MAX_BOT_UPLOAD_BYTES {
        return message(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("Файл {} МБ больше лимита загрузки ботом (50 МБ). Для крупных архивов используйте внешнюю ссылку.", data.len() / 1024 / 1024),
        );
    }
    let file_name = base_file_name(&name);
    let size = data.len() as i64;
    let channel = state.config.telegram_channel.clone().unwrap_or_default();
    let sent = match bot.send_document(&channel, &file_name, data, None).await {
        Ok(m) => m,
        Err(e) => return message(StatusCode::BAD_GATEWAY, format!("Telegram отклонил загрузку: {}", e.0)),
    };
    let Some(doc) = sent.document.clone() else {
        return message(StatusCode::BAD_GATEWAY, "Telegram принял файл, но не вернул документ.");
    };
    // Регистрируем сразу: апдейт своего же сообщения может прийти позже
    let entry = crate::storage::DiscoveredDocument {
        file_id: doc.file_id.clone(),
        file_unique_id: doc.file_unique_id.clone(),
        file_name: doc.file_name.clone().unwrap_or_else(|| file_name.clone()),
        size_bytes: doc.file_size.unwrap_or(size),
        message_id: sent.message_id,
        chat_id: sent.chat.as_ref().map(|c| c.id.to_string()).unwrap_or(channel),
        message_link: sent.chat.as_ref().and_then(|c| c.username.as_ref()).map(|u| format!("https://t.me/{u}/{}", sent.message_id)),
        seen_at: NetDate::now(),
        bound_resource_id: None,
    };
    let _ = state
        .catalog
        .update_discovered(|d| {
            if !d.documents.iter().any(|x| x.file_unique_id == entry.file_unique_id) {
                d.documents.insert(0, entry.clone());
            }
        })
        .await;
    json_response(
        StatusCode::OK,
        json!({
            "fileId": doc.file_id, "fileUniqueId": doc.file_unique_id, "fileName": doc.file_name.unwrap_or(file_name),
            "sizeBytes": doc.file_size.unwrap_or(size), "messageId": sent.message_id,
            "message": "Файл отправлен в канал и добавлен в список обнаруженных."
        }),
    )
}

// ---------------------------------------------------------------- файлы

async fn check_external(State(state): State<Shared>, body: Bytes) -> Response {
    let input: UrlInput = match require_body(&body) {
        Ok(i) => i,
        Err(r) => return r,
    };
    let source = FileSourceRef { kind: "http".into(), external_url: input.url, ..Default::default() };
    let probe = state.sources.probe(&source).await;
    json_response(StatusCode::OK, json!({ "available": probe.available, "fileName": probe.file_name, "sizeBytes": probe.size_bytes, "message": probe.error }))
}

fn invalid_file_name(name: &str) -> bool {
    name.trim().is_empty() || name.chars().any(|c| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '/' | '\\'))
}

/// Загрузка файла в папку сервера потоком с подсчётом SHA-256.
async fn upload_file(State(state): State<Shared>, mut multipart: Multipart) -> Response {
    let mut field = loop {
        match multipart.next_field().await {
            Ok(Some(f)) if f.file_name().is_some() => break f,
            Ok(Some(_)) => continue,
            _ => return status_only(StatusCode::BAD_REQUEST),
        }
    };
    let file_name = base_file_name(field.file_name().unwrap_or(""));
    if invalid_file_name(&file_name) {
        return message(StatusCode::UNPROCESSABLE_ENTITY, "Недопустимое имя файла.");
    }
    let relative = format!("uploads/{}-{file_name}", uuid::Uuid::new_v4().simple());
    let absolute = state.sources.local_files_root().join(relative.replace('/', std::path::MAIN_SEPARATOR_STR));
    if let Some(dir) = absolute.parent() {
        let _ = tokio::fs::create_dir_all(dir).await;
    }
    let mut target = match tokio::fs::OpenOptions::new().write(true).create_new(true).open(&absolute).await {
        Ok(f) => f,
        Err(e) => return internal(e),
    };
    let mut sha = Sha256::new();
    let mut total: u64 = 0;
    loop {
        match field.chunk().await {
            Ok(Some(chunk)) => {
                total += chunk.len() as u64;
                if total > crate::app::FILE_BYTES {
                    drop(target);
                    let _ = tokio::fs::remove_file(&absolute).await;
                    return message(StatusCode::PAYLOAD_TOO_LARGE, "Файл превышает локальный лимит загрузки 100 МБ.");
                }
                sha.update(&chunk);
                if let Err(e) = target.write_all(&chunk).await {
                    return internal(e);
                }
            }
            Ok(None) => break,
            Err(_) => {
                drop(target);
                let _ = tokio::fs::remove_file(&absolute).await;
                return status_only(StatusCode::BAD_REQUEST);
            }
        }
    }
    let _ = target.flush().await;
    if total == 0 {
        drop(target);
        let _ = tokio::fs::remove_file(&absolute).await;
        return message(StatusCode::UNPROCESSABLE_ENTITY, "Пустой файл.");
    }
    json_response(
        StatusCode::OK,
        json!({ "kind": "local", "localPath": relative, "fileName": file_name, "sizeBytes": total, "sha256": hex::encode(sha.finalize()) }),
    )
}

async fn source_hash(State(state): State<Shared>, body: Bytes) -> Response {
    let source: FileSourceRef = match require_body(&body) {
        Ok(i) => i,
        Err(r) => return r,
    };
    if let Some(u) = state.sources.describe_unsupported(&source) {
        return message(StatusCode::CONFLICT, u);
    }
    match state.sources.open(&source).await {
        Err(e) => message(StatusCode::CONFLICT, format!("Не удалось прочитать файл: {e}")),
        Ok(mut opened) => {
            let mut sha = Sha256::new();
            while let Some(chunk) = opened.stream.next().await {
                match chunk {
                    Ok(c) => sha.update(&c),
                    Err(e) => return message(StatusCode::CONFLICT, format!("Не удалось прочитать файл: {e}")),
                }
            }
            json_response(StatusCode::OK, json!({ "sha256": hex::encode(sha.finalize()), "sizeBytes": opened.length.unwrap_or(-1) }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_like_csharp() {
        assert_eq!(slugify("Adobe After Effects 2026"), "adobe-after-effects-2026");
        assert_eq!(slugify("  --Motion_Tools v2.1!!  "), "motion_tools-v2.1");
        assert_eq!(slugify("Скрипт Ф"), "скрипт-ф");
        assert_eq!(slugify("!!!"), "");
        let id = new_id(None, "Adobe After Effects");
        assert!(id.starts_with("adobe-after-effects-") && id.len() == "adobe-after-effects".len() + 9, "{id}");
        assert!(new_id(None, "!!!").starts_with("resource-"));
        assert!(new_id(Some(&"x".repeat(80)), "t").chars().count() <= 48);
    }

    #[test]
    fn telegram_links() {
        assert_eq!(parse_telegram_link(Some("https://t.me/c/123/45")), Some((45, None)));
        assert_eq!(parse_telegram_link(Some("https://t.me/chan/45")), Some((45, Some("chan".into()))));
        assert_eq!(parse_telegram_link(Some("https://example.com/chan/45")), None);
        assert_eq!(parse_telegram_link(Some("garbage")), None);
    }

    #[test]
    fn links_are_validated() {
        let ok = vec![Some(ResourceLink { label: " Сайт ".into(), url: "https://example.com".into() }), None, Some(ResourceLink::default())];
        let r = normalize_links(Some(&ok)).unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].label, "Сайт");
        let bad = vec![Some(ResourceLink { label: "x".into(), url: "http://127.0.0.1/".into() })];
        assert!(normalize_links(Some(&bad)).unwrap_err().contains("Ссылка «x»"));
        let half = vec![Some(ResourceLink { label: "".into(), url: "https://a.b".into() })];
        assert!(normalize_links(Some(&half)).is_err());
        let many: Vec<_> = (0..9).map(|_| Some(ResourceLink::default())).collect();
        assert!(normalize_links(Some(&many)).is_err());
    }
}
