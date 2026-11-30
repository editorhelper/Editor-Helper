//! Автоматический импорт постов канала в карточки. Для каждого поста: текст и файлы →
//! тип сборки и автор → конфигурация установки → карточка продукта (новая или уже
//! существующая) → версия-сборка в ней. Один пост — одна сборка: разные репаки одной
//! версии остаются разными версиями. Повторный импорт того же поста обновляет его
//! версию, не трогая исправленные вручную поля.
//!
//! Ничего не публикуется: новые карточки — черновики, новые версии помечены «не
//! проверено» (pending) и в публичный каталог не попадают, пока владелец их не отметит.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::middleware;
use axum::response::Response;
use axum::routing::post;
use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use eh_shared::build_info::{product_key, title_line};
use eh_shared::install_recipe::{detection_title, generate, RecipeInput, ReviewItem};

use super::admin::{new_id, slugify};
use super::packages::{apply_analysis, describe, lock_legacy, strategy_of};
use crate::app::{json_response, message, require_body, Shared};
use crate::storage::repository::ensure_ids;
use crate::storage::{InstallPackage, ResourceRecord};
use crate::telegram::posts::{PostContent, TelegramPostLink};

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ImportInput {
    pub posts: Vec<String>,
    /// Тип и программа для новых карточек; без них — по анализу (Program / After Effects).
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub application: Option<String>,
    /// Добавить все посты версиями в эту карточку, а не искать по названию продукта.
    pub card_id: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct AnalyzeInput {
    pub post_url: Option<String>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub application: Option<String>,
}

#[derive(Serialize, Debug, Default, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ImportResult {
    pub post_url: String,
    pub ok: bool,
    /// created — новая версия, updated — версия обновлена, unchanged — ничего не изменилось.
    pub action: String,
    pub card_id: Option<String>,
    pub card_title: Option<String>,
    pub card_created: bool,
    pub package_id: Option<String>,
    pub version: Option<String>,
    pub build: Option<String>,
    pub method: Option<String>,
    pub review: Vec<String>,
    pub error: Option<String>,
}

const MAX_POSTS: usize = 50;

pub fn routes(state: &Shared) -> Router<Shared> {
    Router::new()
        .route("/admin/api/telegram/analyze-post", post(analyze_post))
        .route("/admin/api/telegram/import", post(import_posts))
        .route_layer(middleware::from_fn_with_state(state.clone(), crate::auth::endpoints::require_owner))
}

fn default_kind(method: &str, target_app: Option<&str>) -> &'static str {
    match (method, target_app) {
        ("copy", Some("After Effects")) | ("copy", Some("Photoshop")) => "Plugin",
        ("copy", _) => "Extension",
        _ => "Program",
    }
}

/// Разбор поста без сохранения: что определилось и что требует проверки.
async fn analyze_post(State(state): State<Shared>, body: Bytes) -> Response {
    let input: AnalyzeInput = match require_body(&body) {
        Ok(i) => i,
        Err(r) => return r,
    };
    let Some(link) = TelegramPostLink::parse(input.post_url.as_deref()) else {
        return message(StatusCode::UNPROCESSABLE_ENTITY, "Ссылка не похожа на пост Telegram.");
    };
    let content = match state.posts.read_post_content(&link).await {
        Ok(c) => c,
        Err(e) => return message(StatusCode::BAD_GATEWAY, e.0),
    };
    let names: Vec<&str> = content.files.iter().map(|f| f.name.as_str()).collect();
    let a = generate(&RecipeInput {
        post_text: &content.text,
        files: &names,
        inner: &[],
        resource_type: input.kind.as_deref(),
        application: input.application.as_deref(),
    });
    let mut a = a;
    let probe = InstallPackage { files: content.files.clone(), installer_path: a.recipe.installer.clone(), method: Some(a.recipe.method.as_str().into()), ..Default::default() };
    let meta = match super::installer_meta::installer_file(&probe) {
        Some(f) => super::installer_meta::read(&state, &f).await,
        None => None,
    };
    if let Some(m) = &meta {
        a.build.apply_installer(m);
    }
    let mut v = describe(&content.files, Some("auto"), a.recipe.installer.as_deref());
    v["installerMeta"] = serde_json::to_value(&meta).unwrap_or(Value::Null);
    v["postTitle"] = json!(title_line(&content.text));
    v["build"] = serde_json::to_value(&a.build).unwrap_or(Value::Null);
    v["buildLabel"] = json!(a.build.label());
    v["recipe"] = serde_json::to_value(&a.recipe).unwrap_or(Value::Null);
    v["detectionTitle"] = json!(detection_title(&a.recipe.detection_strategy));
    v["productKey"] = json!(a.build.product.as_deref().map(product_key));
    v["hasPhoto"] = json!(content.photo.is_some());
    json_response(StatusCode::OK, v)
}

/// Карточка для поста: та, где этот пост уже есть; заданная; того же продукта; иначе None.
fn find_card<'a>(catalog: &'a [ResourceRecord], post_url: &str, card_id: Option<&str>, key: Option<&str>, kind: &str) -> Option<&'a ResourceRecord> {
    let same = |a: &str, b: &str| a.trim().trim_end_matches('/').eq_ignore_ascii_case(b.trim().trim_end_matches('/'));
    if let Some(r) = catalog.iter().find(|r| r.all_packages().iter().any(|p| same(&p.post_url, post_url))) {
        return Some(r);
    }
    if let Some(id) = card_id {
        return catalog.iter().find(|r| r.id.eq_ignore_ascii_case(id));
    }
    let key = key.filter(|k| !k.is_empty())?;
    catalog.iter().find(|r| {
        let stored = r.extra.get("productKey").and_then(|v| v.as_str()).map(str::to_string);
        let by_title = eh_shared::build_info::product_from_title(&r.title).map(|p| product_key(&p));
        r.kind.eq_ignore_ascii_case(kind) && (stored.as_deref() == Some(key) || by_title.as_deref() == Some(key))
    })
}

/// Редактор, названный в тексте: Photoshop, Premiere Pro, After Effects.
fn app_in(text: &str) -> Option<&'static str> {
    let l = text.to_lowercase();
    if l.contains("photoshop") {
        Some("Photoshop")
    } else if l.contains("premiere") {
        Some("Premiere Pro")
    } else if l.contains("after effects") {
        Some("After Effects")
    } else {
        None
    }
}

/// Те же файлы (имена и размеры), что у другой версии карточки, — скорее всего повтор поста.
/// Версии не сливаются: решает владелец.
pub(crate) fn mark_duplicate(packages: &mut [InstallPackage], index: usize) {
    let print = |p: &InstallPackage| p.files.iter().map(|f| (f.name.to_lowercase(), f.size_bytes)).collect::<Vec<_>>();
    let mine = print(&packages[index]);
    if mine.is_empty() {
        return;
    }
    let twin =
        packages.iter().enumerate().find(|(i, p)| *i != index && print(p) == mine).map(|(_, p)| (p.version.clone().unwrap_or_default(), p.post_url.clone()));
    if let Some((version, url)) = twin {
        packages[index]
            .review
            .push(ReviewItem {
                field: "duplicate".into(), reason: format!("Те же файлы, что у версии {version} ({url}): возможно, пост загружен повторно.")
            });
    }
}

/// Описание карточки из поста: первый абзац после заголовка, без ссылок-хвостов.
fn short_description(text: &str) -> String {
    let title = title_line(text).unwrap_or_default();
    let body: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let first = body.iter().find(|l| !l.contains(&title) && l.chars().filter(|c| c.is_alphabetic()).count() >= 12 && !l.starts_with("http"));
    let d: String = first.map(|l| l.to_string()).unwrap_or_default().chars().take(280).collect();
    if d.is_empty() {
        "Импортировано из Telegram — проверьте описание.".into()
    } else {
        d
    }
}

/// Один пост в каталог. Ошибка поста не мешает остальным.
async fn import_one(state: &Shared, url: &str, input: &ImportInput, content: PostContent) -> Result<ImportResult, String> {
    let names: Vec<&str> = content.files.iter().map(|f| f.name.as_str()).collect();
    let probe = generate(&RecipeInput {
        post_text: &content.text,
        files: &names,
        inner: &[],
        resource_type: input.kind.as_deref(),
        application: input.application.as_deref(),
    });
    let method = probe.recipe.method.as_str();
    let target_app = probe.recipe.target.as_ref().map(|t| t.kind.app());
    let kind = input.kind.clone().unwrap_or_else(|| default_kind(method, target_app).into());
    let product = probe.build.product.clone().or_else(|| title_line(&content.text));
    // Программа карточки: задана, по папке плагина, по названию продукта; иначе — на проверку
    let guessed = [product.as_deref().unwrap_or(""), content.text.as_str()].iter().find_map(|s| app_in(s));
    let named = input.application.clone().or(target_app.filter(|a| *a != "Adobe CEP").map(str::to_string)).or(guessed.map(str::to_string));
    let application_unknown = named.is_none();
    let application = named.unwrap_or_else(|| "After Effects".into());
    let key = product.as_deref().map(product_key);

    let catalog = state.catalog.load_catalog().await.map_err(|e| e.to_string())?;
    let existing = find_card(&catalog.resources, url, input.card_id.as_deref(), key.as_deref(), &kind).cloned();
    if input.card_id.is_some() && existing.is_none() {
        return Err("Карточка для импорта не найдена.".into());
    }
    let card_created = existing.is_none();
    let mut record = match existing {
        Some(r) => r,
        None => {
            let Some(title) = product.clone() else {
                return Err("Не удалось определить продукт по посту — укажите карточку для импорта.".into());
            };
            let mut slug = slugify(&title);
            if catalog.resources.iter().any(|r| r.slug.eq_ignore_ascii_case(&slug)) {
                slug = format!("{slug}-{}", &uuid::Uuid::new_v4().simple().to_string()[..6]);
            }
            let mut r = ResourceRecord {
                id: new_id(Some(&slug), &title),
                slug,
                title: title.clone(),
                description: short_description(&content.text),
                long_description: Some(content.text.trim().to_string()).filter(|t| !t.is_empty()),
                kind: kind.clone(),
                application: application.clone(),
                version: probe.build.version.clone().unwrap_or_default(),
                installation_type: if method == "copy" { "CopyToFolder".into() } else { "Installer".into() },
                status: "draft".into(),
                ..Default::default()
            };
            if let Some(k) = &key {
                r.extra.insert("productKey".into(), json!(k));
            }
            r
        }
    };
    drop(catalog);
    // Обложка: картинка из поста, иначе — созданная в едином стиле каталога.
    // Своя обложка карточки (загруженная владельцем) не заменяется никогда.
    let had_banner = record.banner.is_some();
    if record.banner.is_none() {
        let from_post = match &content.photo {
            Some((name, data)) => super::covers::store_banner(state, &mut record, name, data, false).await.is_ok(),
            None => false,
        };
        if !from_post {
            if let Err(e) = super::covers::generate_for(state, &mut record).await {
                tracing::warn!("Обложка для «{}» не создана: {e}", record.title);
            }
        }
    }

    let same = |p: &InstallPackage| p.post_url.trim().trim_end_matches('/').eq_ignore_ascii_case(url.trim().trim_end_matches('/'));
    let rec_kind = record.kind.clone();
    let rec_app = record.application.clone();
    let mut packages: Vec<InstallPackage> = record.all_packages().into_iter().cloned().collect();
    let (index, action) = match packages.iter().position(same) {
        Some(i) => {
            let before = serde_json::to_value(&packages[i]).unwrap_or_default();
            let p = &mut packages[i];
            let old_files: Vec<(String, i64)> = p.files.iter().map(|f| (f.name.clone(), f.size_bytes)).collect();
            let mut files = content.files.clone();
            if !p.file_filter.is_empty() {
                files.retain(|f| p.file_filter.contains(&f.document_id));
            }
            super::packages::carry_hashes(&p.files, &mut files);
            p.files = files;
            p.resolved_at = Some(chrono::Utc::now());
            p.last_error = None;
            // Версия, заведённая вручную до автоопределения: заполненное владельцем не трогаем
            lock_legacy(p);
            apply_analysis(p, &content.text, &rec_kind, &rec_app);
            super::installer_meta::refresh(state, p, &content.text, &rec_kind, &rec_app).await;
            // Сменились файлы — проверенная раньше версия снова требует проверки
            let new_files: Vec<(String, i64)> = p.files.iter().map(|f| (f.name.clone(), f.size_bytes)).collect();
            if new_files != old_files {
                p.pending = true;
            }
            mark_duplicate(&mut packages, i);
            let mut after = serde_json::to_value(&packages[i]).unwrap_or_default();
            let mut before = before;
            for v in [&mut before, &mut after] {
                if let Some(o) = v.as_object_mut() {
                    o.remove("resolvedAt");
                }
            }
            (i, if before == after { "unchanged" } else { "updated" })
        }
        None => {
            if packages.len() >= 20 {
                return Err("В карточке уже 20 версий — больше не добавить.".into());
            }
            let mut p = InstallPackage {
                post_url: url.trim().to_string(),
                files: content.files.clone(),
                resolved_at: Some(chrono::Utc::now()),
                pending: true,
                ..Default::default()
            };
            apply_analysis(&mut p, &content.text, &rec_kind, &rec_app);
            super::installer_meta::refresh(state, &mut p, &content.text, &rec_kind, &rec_app).await;
            if card_created && application_unknown {
                p.review.push(ReviewItem {
                    field: "application".into(),
                    reason: format!("Программа карточки по посту не определилась — выбрана «{rec_app}», проверьте."),
                });
            }
            packages.push(p);
            let last = packages.len() - 1;
            mark_duplicate(&mut packages, last);
            (last, "created")
        }
    };
    let mut iter = packages.into_iter();
    record.package = iter.next();
    record.extra_packages = iter.collect();
    ensure_ids(&mut record);
    let package = record.all_packages()[index].clone();
    if action != "unchanged" || card_created || (!had_banner && record.banner.is_some()) {
        state.catalog.upsert(record.clone()).await.map_err(|e| e.to_string())?;
    }
    Ok(ImportResult {
        post_url: url.to_string(),
        ok: true,
        action: action.into(),
        card_id: Some(record.id.clone()),
        card_title: Some(record.title.clone()),
        card_created,
        package_id: Some(package.id.clone()),
        version: package.version.clone(),
        build: package.build.as_ref().map(|b| b.label()),
        method: package.method.clone(),
        review: package
            .review
            .iter()
            .map(|r| r.reason.clone())
            .chain(std::iter::once(format!("Проверка установки: {}", detection_title(strategy_of(&package)))))
            .collect(),
        error: None,
    })
}

async fn import_posts(State(state): State<Shared>, body: Bytes) -> Response {
    let input: ImportInput = match require_body(&body) {
        Ok(i) => i,
        Err(r) => return r,
    };
    let mut urls: Vec<String> = vec![];
    for u in input.posts.iter().map(|u| u.trim()).filter(|u| !u.is_empty()) {
        if !urls.iter().any(|x| x.eq_ignore_ascii_case(u)) {
            urls.push(u.to_string());
        }
    }
    if urls.is_empty() {
        return message(StatusCode::UNPROCESSABLE_ENTITY, "Укажите ссылки на посты.");
    }
    if urls.len() > MAX_POSTS {
        return message(StatusCode::UNPROCESSABLE_ENTITY, format!("За раз — не больше {MAX_POSTS} постов."));
    }
    if let Some(k) = &input.kind {
        if !["Plugin", "Script", "Program", "Preset", "Extension", "Other"].iter().any(|t| t.eq_ignore_ascii_case(k)) {
            return message(StatusCode::UNPROCESSABLE_ENTITY, "Неизвестный тип карточки.");
        }
    }
    let mut results = vec![];
    // По очереди: посты одного продукта должны попасть в одну карточку
    for url in urls {
        let fail = |e: String| ImportResult { post_url: url.clone(), ok: false, action: "failed".into(), error: Some(e), ..Default::default() };
        let Some(link) = TelegramPostLink::parse(Some(&url)) else {
            results.push(fail("Ссылка не похожа на пост Telegram.".into()));
            continue;
        };
        let content = match state.posts.read_post_content(&link).await {
            Ok(c) => c,
            Err(e) => {
                results.push(fail(e.0));
                continue;
            }
        };
        match import_one(&state, &url, &input, content).await {
            Ok(r) => results.push(r),
            Err(e) => results.push(fail(e)),
        }
    }
    let created = results.iter().filter(|r| r.action == "created").count();
    let updated = results.iter().filter(|r| r.action == "updated").count();
    let failed = results.iter().filter(|r| !r.ok).count();
    json_response(StatusCode::OK, json!({ "results": results, "created": created, "updated": updated, "failed": failed }))
}
