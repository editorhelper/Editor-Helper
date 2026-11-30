//! Обложки карточек: сохранение (общий механизм для загрузки владельцем, обложки из поста
//! и созданной автоматически) и генерация в едином стиле (`eh-cover`).
//!
//! Созданная автоматически обложка помечена `generated`: её можно перерисовать, а
//! загруженную владельцем — нет (никакой из маршрутов её не заменяет без `force`).

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::middleware;
use axum::response::Response;
use axum::routing::post;
use axum::Router;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::app::{internal, json_response, message, Shared};
use crate::storage::{FileSourceRef, ResourceRecord};

pub fn routes(state: &Shared) -> Router<Shared> {
    Router::new()
        .route("/admin/api/resources/{id}/generate-cover", post(generate_one))
        .route("/admin/api/covers/fill-missing", post(fill_missing))
        .route_layer(middleware::from_fn_with_state(state.clone(), crate::auth::endpoints::require_owner))
}

/// Тип картинки по сигнатуре: обложкой становится только настоящее изображение.
pub fn image_ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(".jpg")
    } else if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        Some(".png")
    } else if bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(".webp")
    } else {
        None
    }
}

pub fn is_generated(banner: Option<&FileSourceRef>) -> bool {
    banner.is_some_and(|b| b.extra.get("generated").and_then(Value::as_bool) == Some(true))
}

/// Кладёт картинку в `banners/<id>.<ext>` и привязывает к карточке. Прежний файл
/// с другим расширением удаляется, чтобы не копились дубликаты.
pub async fn store_banner(state: &Shared, record: &mut ResourceRecord, name: &str, data: &[u8], generated: bool) -> Result<(), String> {
    let ext = image_ext(data).ok_or("Обложка: только png, jpg или webp.")?;
    if data.len() as u64 > crate::app::BANNER_BYTES {
        return Err("Обложка больше 5 МБ.".into());
    }
    let root = state.sources.local_files_root();
    let relative = format!("banners/{}{ext}", record.id);
    let absolute = root.join("banners").join(format!("{}{ext}", record.id));
    if let Some(dir) = absolute.parent() {
        tokio::fs::create_dir_all(dir).await.map_err(|e| e.to_string())?;
    }
    let tmp = absolute.with_extension("tmp");
    tokio::fs::write(&tmp, data).await.map_err(|e| e.to_string())?;
    tokio::fs::rename(&tmp, &absolute).await.map_err(|e| e.to_string())?;
    if let Some(old) = record.banner.as_ref().and_then(|b| b.local_path.clone()).filter(|p| *p != relative && p.starts_with("banners/")) {
        let _ = tokio::fs::remove_file(root.join(old)).await;
    }
    let mut banner = FileSourceRef {
        kind: "local".into(),
        local_path: Some(relative),
        file_name: Some(name.rsplit(['/', '\\']).next().unwrap_or(name).to_string()),
        size_bytes: data.len() as i64,
        ..Default::default()
    };
    if generated {
        banner.extra.insert("generated".into(), json!(true));
    }
    record.banner = Some(banner);
    Ok(())
}

/// Обложка в едином стиле по названию карточки (без версии: она общая для всех версий).
pub async fn generate_for(state: &Shared, record: &mut ResourceRecord) -> Result<(), String> {
    let title = cover_title(record);
    let key = eh_cover::spec_for(&title).icon_key;
    let bytes = tokio::task::spawn_blocking(move || eh_cover::cover_jpeg(&title)).await.map_err(|e| e.to_string())?;
    let name = format!("{}-cover.jpg", record.slug);
    store_banner(state, record, &name, &bytes, true).await?;
    mark_icon(record, key.as_deref());
    Ok(())
}

/// Сведения о знаке на обложке: какой и откуда (официальный или нарисованный для каталога).
/// Без знака обложка помечается — такую карточку не стоит публиковать.
fn mark_icon(record: &mut ResourceRecord, key: Option<&str>) {
    let Some(banner) = record.banner.as_mut() else { return };
    match key.and_then(|k| eh_cover::icon_origin(k).map(|o| (k, o))) {
        Some((k, (origin, source))) => {
            banner.extra.insert("iconKey".into(), json!(k));
            banner.extra.insert("iconOrigin".into(), json!(origin));
            banner.extra.insert("iconSource".into(), json!(source));
        }
        None => {
            banner.extra.remove("iconKey");
            banner.extra.insert("iconOrigin".into(), json!("none"));
            banner.extra.remove("iconSource");
        }
    }
}

/// Обложка в едином стиле с иконкой, найденной в установщике программы (если для неё нет
/// встроенной). Иконка сохраняется рядом (`banners/<id>-icon.png`), чтобы клиент собрал
/// живую обложку с тем же значком.
pub async fn generate_with_icon(state: &Shared, record: &mut ResourceRecord, icon_png: Vec<u8>) -> Result<(), String> {
    let title = cover_title(record);
    let png = icon_png.clone();
    let known = eh_cover::spec_for(&title).icon_key;
    let bytes = tokio::task::spawn_blocking(move || {
        let mut spec = eh_cover::spec_for(&title);
        if spec.icon.is_none() && eh_cover::prepare_icon(&png, 256).is_some() {
            spec.icon = Some(std::borrow::Cow::Owned(png));
        }
        eh_cover::encode_jpeg(&eh_cover::render(&spec), 90)
    })
    .await
    .map_err(|e| e.to_string())?;
    let name = format!("{}-cover.jpg", record.slug);
    store_banner(state, record, &name, &bytes, true).await?;
    if known.is_some() {
        mark_icon(record, known.as_deref());
    } else if let Some(banner) = record.banner.as_mut() {
        banner.extra.insert("iconOrigin".into(), json!("official"));
        banner.extra.insert("iconSource".into(), json!("ресурсы установщика из поста (без запуска)"));
    }
    let relative = format!("banners/{}-icon.png", record.id);
    let absolute = state.sources.local_files_root().join(&relative);
    tokio::fs::write(&absolute, &icon_png).await.map_err(|e| e.to_string())?;
    record.extra.insert("coverIcon".into(), json!(relative));
    Ok(())
}

/// Название для обложки: заголовок карточки без номера версии и года.
pub fn cover_title(record: &ResourceRecord) -> String {
    eh_shared::build_info::product_from_title(&record.title).unwrap_or_else(|| record.title.trim().to_string())
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct CoverQuery {
    /// Заменить и загруженную владельцем обложку.
    pub force: bool,
}

async fn generate_one(State(state): State<Shared>, Path(id): Path<String>, Query(q): Query<CoverQuery>) -> Response {
    let mut record = match state.catalog.find(&id).await {
        Ok(Some(r)) => r,
        Ok(None) => return message(StatusCode::NOT_FOUND, "Карточка не найдена."),
        Err(e) => return internal(e),
    };
    if record.banner.is_some() && !is_generated(record.banner.as_ref()) && !q.force {
        return message(StatusCode::CONFLICT, "У карточки уже есть своя обложка. Чтобы заменить её, передайте force=true.");
    }
    if let Err(e) = generate_for(&state, &mut record).await {
        return message(StatusCode::UNPROCESSABLE_ENTITY, e);
    }
    match state.catalog.upsert(record).await {
        Ok(saved) => json_response(StatusCode::OK, json!({ "message": "Обложка создана.", "banner": saved.banner })),
        Err(e) => internal(e),
    }
}

/// Обложки всем карточкам без своей картинки. Созданные раньше автоматически
/// перерисовываются (тот же файл), загруженные владельцем — никогда.
async fn fill_missing(State(state): State<Shared>, _body: Bytes) -> Response {
    let catalog = match state.catalog.load_catalog().await {
        Ok(c) => c,
        Err(e) => return internal(e),
    };
    let mut created = vec![];
    let mut kept = vec![];
    for mut record in catalog.resources {
        if record.banner.is_some() && !is_generated(record.banner.as_ref()) {
            kept.push(record.title.clone());
            continue;
        }
        if let Err(e) = generate_for(&state, &mut record).await {
            return message(StatusCode::UNPROCESSABLE_ENTITY, format!("{}: {e}", record.title));
        }
        // Только обложка: статус, версии и установщики не меняются
        let banner = record.banner.clone();
        let id = record.id.clone();
        let saved = state
            .catalog
            .update_catalog(move |c| {
                if let Some(r) = c.resources.iter_mut().find(|r| r.id == id) {
                    r.banner = banner;
                    true
                } else {
                    false
                }
            })
            .await;
        match saved {
            Ok(true) => created.push(record.title.clone()),
            Ok(false) => {}
            Err(e) => return internal(e),
        }
    }
    json_response(StatusCode::OK, json!({ "created": created, "kept": kept }))
}
