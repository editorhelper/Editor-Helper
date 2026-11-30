//! Метаданные EXE-установщика из поста: заголовок, раздел ресурсов и блок подписи
//! читаются частями прямо из Telegram. Файл целиком не скачивается и ничего не запускается.
//! Сведения ложатся в пакет (`installerMeta`) и служат доказательством типа сборки и автора.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::middleware;
use axum::response::Response;
use axum::routing::post;
use axum::Router;
use futures_util::StreamExt;
use serde_json::json;

use eh_shared::pe_meta::{self, InstallerMeta};

use super::packages::apply_analysis;
use crate::app::{internal, json_response, message, Shared};
use crate::storage::{InstallPackage, PackageFile};

/// Раздел ресурсов больше этого не читаем: у SFX и обычных установщиков он намного меньше.
const MAX_RESOURCES: u64 = 16 * 1024 * 1024;
const MAX_CERTIFICATE: u64 = 256 * 1024;

pub fn routes(state: &Shared) -> Router<Shared> {
    Router::new()
        .route("/admin/api/resources/{id}/installer-meta", post(probe_card))
        .route_layer(middleware::from_fn_with_state(state.clone(), crate::auth::endpoints::require_owner))
}

async fn read_range(state: &Shared, file: &PackageFile, offset: u64, count: u64) -> Option<Vec<u8>> {
    let mut stream = state.posts.open(file, offset as i64, count as i64).await.ok()?;
    let mut out = Vec::with_capacity(count as usize);
    while let Some(chunk) = stream.next().await {
        out.extend_from_slice(&chunk.ok()?);
        if out.len() as u64 >= count {
            break;
        }
    }
    out.truncate(count as usize);
    (out.len() as u64 == count).then_some(out)
}

/// Сведения об установщике или None, если это не EXE или прочитать не удалось.
pub async fn read(state: &Shared, file: &PackageFile) -> Option<InstallerMeta> {
    let size = file.size_bytes.max(0) as u64;
    if !file.name.to_lowercase().ends_with(".exe") || size < 1024 {
        return None;
    }
    let head = read_range(state, file, 0, size.min(64 * 1024)).await?;
    let layout = pe_meta::layout(&head)?;
    let strings = match layout.resources {
        Some((off, len)) if len <= MAX_RESOURCES && off + len <= size => read_range(state, file, off, len).await.map(|r| pe_meta::version_strings(&r)).unwrap_or_default(),
        _ => Default::default(),
    };
    let names = match layout.certificate {
        Some((off, len)) if len <= MAX_CERTIFICATE && off + len <= size => read_range(state, file, off, len).await.map(|c| pe_meta::certificate_names(&c)).unwrap_or_default(),
        _ => vec![],
    };
    Some(InstallerMeta::new(&file.name, file.size_bytes, &strings, &names))
}

/// Файл поста, который запускается как установщик: путь установщика совпадает с файлом
/// поста (EXE лежит в посте, а не внутри архива).
pub fn installer_file(p: &InstallPackage) -> Option<PackageFile> {
    if p.method.as_deref().is_some_and(|m| m != "installer") {
        return None;
    }
    match p.installer_path.as_deref() {
        Some(path) if path.contains(['/', '\\']) => None,
        Some(path) => p.files.iter().find(|f| f.name.eq_ignore_ascii_case(path)).cloned(),
        // Старая версия без пути установщика: единственный EXE поста без архивов
        None => {
            let lower = |f: &PackageFile| f.name.to_lowercase();
            let exes: Vec<&PackageFile> = p.files.iter().filter(|f| lower(f).ends_with(".exe")).collect();
            let archives = p.files.iter().any(|f| [".rar", ".zip", ".7z"].iter().any(|e| lower(f).contains(e)));
            (exes.len() == 1 && !archives).then(|| exes[0].clone())
        }
    }
}

fn is_current(p: &InstallPackage, file: &PackageFile) -> bool {
    p.installer_meta.as_ref().is_some_and(|m| m.file == file.name && m.size_bytes == file.size_bytes)
}

/// После анализа поста: если установщик — EXE в посте и его сведений ещё нет, снимаем их
/// и повторяем анализ уже с ними.
pub async fn refresh(state: &Shared, p: &mut InstallPackage, post_text: &str, kind: &str, application: &str) {
    let Some(file) = installer_file(p) else { return };
    if is_current(p, &file) {
        return;
    }
    if let Some(meta) = read(state, &file).await {
        p.installer_meta = Some(meta);
        apply_analysis(p, post_text, kind, application);
    }
}

/// Для уже заведённых версий (полный текст поста не хранится): сведения добавляются
/// к сохранённому определению сборки. Исправленное владельцем не трогается.
#[derive(serde::Deserialize, Default)]
#[serde(default)]
pub struct ProbeQuery {
    /// Прочитать заново и применить снова, даже если сведения уже есть.
    pub force: bool,
}

async fn probe_card(State(state): State<Shared>, Path(id): Path<String>, axum::extract::Query(q): axum::extract::Query<ProbeQuery>) -> Response {
    let mut record = match state.catalog.find(&id).await {
        Ok(Some(r)) => r,
        Ok(None) => return message(StatusCode::NOT_FOUND, "Карточка не найдена."),
        Err(e) => return internal(e),
    };
    let mut report = vec![];
    let mut changed = false;
    let mut packages: Vec<InstallPackage> = record.all_packages().into_iter().cloned().collect();
    for p in packages.iter_mut() {
        let Some(file) = installer_file(p) else {
            report.push(json!({ "package": p.id, "version": p.version, "result": "нет EXE-установщика в посте" }));
            continue;
        };
        if is_current(p, &file) && !q.force {
            report.push(json!({ "package": p.id, "version": p.version, "result": "сведения уже есть", "build": p.build.as_ref().map(|b| b.label()) }));
            continue;
        }
        let Some(meta) = read(&state, &file).await else {
            report.push(json!({ "package": p.id, "version": p.version, "result": "не удалось прочитать заголовок файла" }));
            continue;
        };
        if !p.is_locked("build") {
            let build = p.build.get_or_insert_with(Default::default);
            build.apply_installer(&meta);
            // Сборка определилась — заметка «неизвестного происхождения» больше не верна
            if build.kind != eh_shared::build_info::BuildKind::Unknown {
                p.notes.retain(|n| !n.starts_with(eh_shared::build_info::BuildKind::Unknown.title()));
            }
        }
        report.push(json!({ "package": p.id, "version": p.version, "result": "прочитано", "meta": meta, "build": p.build.as_ref().map(|b| b.label()) }));
        p.installer_meta = Some(meta);
        changed = true;
    }
    if changed {
        let mut iter = packages.into_iter();
        record.package = iter.next();
        record.extra_packages = iter.collect();
        if let Err(e) = state.catalog.upsert(record).await {
            return internal(e);
        }
    }
    json_response(StatusCode::OK, json!({ "packages": report }))
}
