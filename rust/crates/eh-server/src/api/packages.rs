//! Установка из поста Telegram: проверка ссылки в админке и отдача файлов поста клиенту.
//! Файл идёт из Telegram кусками и сразу уходит клиенту, на диск сервера не ложится.
//! Поддерживается Range: оборванная загрузка многогигабайтного тома докачивается.

use std::collections::HashSet;

use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware;
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{json, Value};

use eh_shared::build_info::BuildKind;
use eh_shared::install_recipe::{generate, InstallMethod, PluginTarget, RecipeInput, TargetKind};
use eh_shared::package_plan::{normalize_relative_path, plan};

use crate::app::{internal, json_response, message, require_body, status_only, Shared};
use crate::storage::repository::ensure_ids;
use crate::storage::{InstallDetection, InstallPackage, PackageFile, ResourceRecord};
use crate::telegram::posts::{PostStore, TelegramPostLink};

#[derive(Deserialize, Default, Clone, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct PackageInput {
    pub id: Option<String>,
    pub version: Option<String>,
    pub post_url: Option<String>,
    pub mode: Option<String>,
    pub installer_path: Option<String>,
    pub detection: Option<InstallDetection>,
    pub refresh: bool,
    /// Новые поля конфигурации. None — не менять (старые формы их не присылают).
    pub method: Option<String>,
    pub portable_exe: Option<String>,
    /// Параметры запуска установщика; пустая строка — убрать.
    pub installer_args: Option<String>,
    pub target: Option<TargetInput>,
    pub build_kind: Option<String>,
    pub build_author: Option<String>,
    /// false — владелец проверил версию, она уходит в публичный каталог.
    pub pending: Option<bool>,
    /// Нужная программа версии: None — не менять, "" — как у карточки, "none" — не нужна.
    pub host: Option<String>,
    /// Перечитать пост и заново определить сборку и способ установки (ручные поля остаются).
    pub reanalyze: bool,
    /// Снять ручную фиксацию с полей: они снова определяются автоматически.
    pub unlock: Option<Vec<String>>,
}

#[derive(Deserialize, Default, Clone, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct TargetInput {
    pub kind: Option<String>,
    pub versions: Option<Vec<String>>,
}

/// Параметры запуска установщика: одна строка до 300 знаков без управляющих символов и
/// символов оболочки. Установщик запускается напрямую (без cmd), но лишнего не пропускаем.
pub fn clean_installer_args(raw: &str) -> Result<Option<String>, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Ok(None);
    }
    if s.chars().count() > 300 {
        return Err("Параметры запуска установщика — не длиннее 300 символов.".into());
    }
    if s.chars().any(|c| c.is_control() || "&|<>^`".contains(c)) {
        return Err("Параметры запуска установщика: одна строка без символов & | < > ^ `.".into());
    }
    Ok(Some(s.to_string()))
}

/// Поля, которые владелец может зафиксировать вручную.
pub const LOCKABLE: [&str; 7] = ["version", "method", "installer", "portableExe", "target", "detection", "build"];

pub fn routes(state: &Shared) -> Router<Shared> {
    let admin = Router::new()
        .route("/admin/api/telegram/resolve-post", post(resolve_post))
        .route_layer(middleware::from_fn_with_state(state.clone(), crate::auth::endpoints::require_owner));
    Router::new()
        .route("/api/v1/resources/{id}/files/{index}", get(serve_primary))
        .route("/api/v1/resources/{id}/packages/{package_id}/files/{index}", get(serve_package))
        .merge(admin)
}

/// Что получилось из поста: файлы и сценарий установки (для админки).
pub fn describe(files: &[PackageFile], mode: Option<&str>, installer_path: Option<&str>) -> Value {
    let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
    let p = plan(&names, mode.unwrap_or("auto"), installer_path);
    let scenario = match p.scenario {
        eh_shared::PackageScenario::Unsupported => "Unsupported",
        eh_shared::PackageScenario::SingleInstaller => "SingleInstaller",
        eh_shared::PackageScenario::SingleArchive => "SingleArchive",
        eh_shared::PackageScenario::MultiVolume => "MultiVolume",
        eh_shared::PackageScenario::IndependentArchives => "IndependentArchives",
    };
    json!({
        "files": files.iter().map(|f| json!({ "name": f.name, "sizeBytes": f.size_bytes })).collect::<Vec<_>>(),
        "scenario": scenario,
        "archives": p.archives.iter().map(|a| json!({
            "baseName": a.base_name, "firstVolume": a.first_volume, "volumes": a.volumes.len(), "isMultiVolume": a.is_multi_volume, "missing": a.missing
        })).collect::<Vec<_>>(),
        "installer": p.installer,
        "ignored": p.ignored,
        "problem": p.problem,
    })
}

async fn resolve_post(State(state): State<Shared>, body: Bytes) -> Response {
    let input: PackageInput = match require_body(&body) {
        Ok(i) => i,
        Err(r) => return r,
    };
    let Some(link) = TelegramPostLink::parse(input.post_url.as_deref()) else {
        return message(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Ссылка не похожа на пост Telegram: жду https://t.me/c/<канал>/<пост> или https://t.me/<имя>/<пост>.",
        );
    };
    match state.posts.read_post(&link).await {
        Ok(files) => json_response(StatusCode::OK, describe(&files, input.mode.as_deref(), input.installer_path.as_deref())),
        Err(e) => message(StatusCode::BAD_GATEWAY, e.0),
    }
}

fn describe_version(version: Option<&str>, number: usize) -> String {
    match version.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => v.to_string(),
        None => format!("№{number}"),
    }
}

fn same_post(a: &str, b: &str) -> bool {
    a.trim().trim_end_matches('/').eq_ignore_ascii_case(b.trim().trim_end_matches('/'))
}

fn trim(s: Option<&str>) -> Option<String> {
    s.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

fn clean_detection(d: Option<&InstallDetection>) -> InstallDetection {
    InstallDetection {
        exe_path: trim(d.and_then(|d| d.exe_path.as_deref())),
        uninstall_name: trim(d.and_then(|d| d.uninstall_name.as_deref())),
        registry_key: trim(d.and_then(|d| d.registry_key.as_deref())),
        registry_value: trim(d.and_then(|d| d.registry_value.as_deref())),
        min_version: trim(d.and_then(|d| d.min_version.as_deref())),
        max_version: trim(d.and_then(|d| d.max_version.as_deref())),
        files: d.map(|d| d.files.iter().filter_map(|f| trim(Some(f))).collect()).unwrap_or_default(),
    }
}

fn has_rules(d: &InstallDetection) -> bool {
    d.exe_path.is_some() || d.uninstall_name.is_some() || d.registry_key.is_some() || !d.files.is_empty()
}

/// Чем подтверждается установка этой версии.
pub fn strategy_of(p: &InstallPackage) -> &'static str {
    match p.method.as_deref() {
        Some("copy") => return "files",
        Some("portable") => return "portable",
        Some("manual") if !has_rules(&p.detection) => return "none",
        _ => {}
    }
    let d = &p.detection;
    if d.exe_path.is_some() {
        "exe"
    } else if !d.files.is_empty() {
        "files"
    } else if d.uninstall_name.is_some() {
        "uninstall"
    } else if d.registry_key.is_some() {
        "registry"
    } else {
        "none"
    }
}

/// Как System.Version.TryParse: 2–4 неотрицательных числа через точку.
fn is_dotnet_version(s: &str) -> bool {
    let parts: Vec<&str> = s.trim().split('.').collect();
    (2..=4).contains(&parts.len()) && parts.iter().all(|p| !p.is_empty() && p.trim().parse::<u32>().is_ok())
}

fn validate_detection(d: &InstallDetection) -> Option<&'static str> {
    if d.exe_path.as_deref().is_some_and(|p| !p.to_lowercase().ends_with(".exe")) {
        return Some("Проверка установки: путь к программе должен вести к .exe.");
    }
    if let Some(key) = &d.registry_key {
        let upper = key.to_uppercase();
        if !["HKLM", "HKCU", "HKEY_LOCAL_MACHINE", "HKEY_CURRENT_USER"].iter().any(|r| upper.starts_with(&format!("{r}\\"))) {
            return Some("Ключ реестра должен начинаться с HKLM\\, HKCU\\, HKEY_LOCAL_MACHINE\\ или HKEY_CURRENT_USER\\.");
        }
    }
    if d.registry_value.is_some() && d.registry_key.is_none() {
        return Some("Значение реестра задаётся вместе с ключом.");
    }
    if d.min_version.as_deref().is_some_and(|v| !is_dotnet_version(v.split('-').next().unwrap_or(""))) {
        return Some("Минимальная версия должна быть вида 1.2 или 1.2.3.");
    }
    if d.max_version.as_deref().is_some_and(|v| !is_dotnet_version(v.split('-').next().unwrap_or(""))) {
        return Some("Верхняя граница версии должна быть вида 25.0.");
    }
    if d.files.len() > 50 {
        return Some("Проверка установки: не больше 50 файлов.");
    }
    if d.files.iter().any(|f| f.contains("..") || !(f.starts_with('%') || f.chars().nth(1) == Some(':'))) {
        return Some("Проверка установки: файлы задаются полным путём (C:\\… или %AppData%\\…), без «..».");
    }
    None
}

/// Конфигурация из анализа поста ложится в пакет. Поля, исправленные вручную, остаются
/// как есть; сведения о безопасности (опасные файлы) обновляются всегда.
pub fn apply_analysis(p: &mut InstallPackage, post_text: &str, kind: &str, application: &str) {
    let names: Vec<&str> = p.files.iter().map(|f| f.name.as_str()).collect();
    let inner: Vec<&str> = p.inner_files.iter().map(String::as_str).collect();
    let a = generate(&RecipeInput { post_text, files: &names, inner: &inner, resource_type: Some(kind), application: Some(application) });
    if let Some(title) = eh_shared::build_info::title_line(post_text) {
        p.post_title = Some(title.chars().take(200).collect());
    }
    if !p.is_locked("version") {
        if let Some(v) = &a.build.version {
            p.version = Some(v.clone());
        }
    }
    if !p.is_locked("method") {
        p.method = Some(a.recipe.method.as_str().into());
    }
    if !p.is_locked("installer") {
        p.installer_path = a.recipe.installer.as_deref().and_then(|i| normalize_relative_path(Some(i)));
    }
    if !p.is_locked("portableExe") {
        p.portable_exe = a.recipe.portable_exe.clone();
    }
    if !p.is_locked("target") {
        p.target = a.recipe.target.clone();
    }
    if !p.is_locked("detection") {
        p.detection = InstallDetection {
            uninstall_name: a.recipe.detection.uninstall_name.clone(),
            min_version: a.recipe.detection.min_version.clone(),
            max_version: a.recipe.detection.max_version.clone(),
            ..Default::default()
        };
    }
    let mut build = a.build.clone();
    // Метаданные того же файла установщика — дополнительное доказательство типа и автора
    // (или установщика внутри архива — тогда в сведениях путь внутри архива)
    let inner_installer = |m: &eh_shared::pe_meta::InstallerMeta| p.inner_files.contains(&m.file);
    if let Some(meta) = p.installer_meta.as_ref().filter(|m| p.files.iter().any(|f| f.name == m.file && f.size_bytes == m.size_bytes) || inner_installer(m)) {
        build.apply_installer(meta);
    }
    if p.is_locked("build") {
        if let Some(old) = &p.build {
            build.kind = old.kind;
            build.author = old.author.clone();
        }
    }
    let build_kind = build.kind;
    p.build = Some(build);
    // Подтверждённое владельцем на проверку не возвращается
    p.review = a.recipe.review.into_iter().filter(|r| !p.is_locked(lock_of(&r.field))).collect();
    p.notes = a.recipe.notes;
    if build_kind != eh_shared::build_info::BuildKind::Unknown {
        p.notes.retain(|n| !n.starts_with(eh_shared::build_info::BuildKind::Unknown.title()));
    }
    p.detection_strategy = Some(strategy_of(p).into());
}

/// Старый пакет (заведён до автоопределения): всё, что владелец когда-то заполнил сам,
/// считается ручным и автоматикой не перезаписывается.
pub fn lock_legacy(p: &mut InstallPackage) {
    if p.build.is_some() || p.method.is_some() {
        return;
    }
    if p.version.as_deref().is_some_and(|v| !v.trim().is_empty()) {
        lock(p, "version");
    }
    if p.installer_path.is_some() {
        lock(p, "installer");
    }
    if has_rules(&p.detection) {
        lock(p, "detection");
    }
}

/// Поле проверки → поле, фиксация которого снимает вопрос.
fn lock_of(field: &str) -> &str {
    match field {
        "author" | "kind" => "build",
        "files" => "",
        other => other,
    }
}

fn lock(p: &mut InstallPackage, field: &str) {
    if !p.is_locked(field) {
        p.locked.push(field.into());
    }
}

/// Поля формы, отличающиеся от сохранённых, фиксируются как ручные. Для нового пакета
/// ручным считается всё, что владелец заполнил.
fn apply_manual(p: &mut InstallPackage, previous: Option<&InstallPackage>, input: &PackageInput) -> Result<(), String> {
    if let Some(list) = &input.unlock {
        p.locked.retain(|f| !list.iter().any(|u| u.eq_ignore_ascii_case(f)));
    }
    fn version(x: &InstallPackage) -> String {
        x.version.clone().unwrap_or_default()
    }
    fn installer(x: &InstallPackage) -> String {
        x.installer_path.clone().unwrap_or_default()
    }
    fn detection(x: &InstallPackage) -> String {
        if has_rules(&x.detection) {
            serde_json::to_string(&x.detection).unwrap_or_default()
        } else {
            String::new()
        }
    }
    let getters: [(&str, fn(&InstallPackage) -> String); 3] = [("version", version), ("installer", installer), ("detection", detection)];
    for (field, get) in getters {
        let now = get(p);
        if !now.is_empty() && previous.is_none_or(|old| get(old) != now) {
            lock(p, field);
        }
    }
    if let Some(m) = input.method.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
        let method = InstallMethod::parse(m).ok_or("Способ установки: installer, portable, copy или manual.")?;
        if previous.and_then(|o| o.method.as_deref()) != Some(method.as_str()) {
            p.method = Some(method.as_str().into());
            lock(p, "method");
        }
    }
    if let Some(exe) = input.portable_exe.as_deref() {
        let value = if exe.trim().is_empty() {
            None
        } else {
            let n = normalize_relative_path(Some(exe)).ok_or("Главный EXE portable-версии — относительный путь внутри папки, без «..».")?;
            if !n.to_lowercase().ends_with(".exe") {
                return Err("Главный файл portable-версии должен быть .exe.".into());
            }
            Some(n)
        };
        if value != p.portable_exe {
            p.portable_exe = value;
            lock(p, "portableExe");
        }
    }
    if let Some(args) = input.installer_args.as_deref() {
        let value = clean_installer_args(args)?;
        if value != p.installer_args {
            p.installer_args = value;
        }
    }
    if let Some(t) = &input.target {
        let value = match t.kind.as_deref().map(str::trim).filter(|k| !k.is_empty()) {
            None => None,
            Some(k) => Some(PluginTarget {
                kind: TargetKind::parse(k).ok_or("Неизвестная папка редактора для плагина.")?,
                versions: t.versions.iter().flatten().filter_map(|v| trim(Some(v))).take(20).collect(),
            }),
        };
        if value != p.target {
            p.target = value;
            lock(p, "target");
        }
    }
    if input.build_kind.is_some() || input.build_author.is_some() {
        let mut build = p.build.clone().unwrap_or_default();
        let before = (build.kind, build.author.clone());
        if let Some(k) = input.build_kind.as_deref() {
            build.kind = BuildKind::parse(k).ok_or("Тип сборки: official, repack, portable, modified или unknown.")?;
        }
        if let Some(a) = input.build_author.as_deref() {
            let a = a.trim();
            if a.chars().count() > 40 {
                return Err("Имя автора сборки слишком длинное (до 40 символов).".into());
            }
            build.author = (!a.is_empty()).then(|| a.to_string());
        }
        if (build.kind, build.author.clone()) != before {
            build.uncertain.retain(|u| u != "author" && u != "kind");
            p.build = Some(build);
            lock(p, "build");
            p.review.retain(|r| r.field != "author" && r.field != "kind");
        }
    }
    // Исправленное вручную снимается с проверки
    let locked = p.locked.clone();
    p.review.retain(|r| !locked.iter().any(|l| l.eq_ignore_ascii_case(&r.field)));
    if let Some(pending) = input.pending {
        p.pending = pending;
    }
    if let Some(h) = input.host.as_deref() {
        let h = h.trim();
        p.host = if h.is_empty() {
            None
        } else if h.eq_ignore_ascii_case("none") {
            Some("none".into())
        } else {
            let app = super::admin::application_name(h).ok_or_else(|| format!("Неизвестная программа «{h}» для версии."))?;
            Some(app.to_string())
        };
    }
    p.detection_strategy = Some(strategy_of(p).into());
    Ok(())
}

/// Пакет из формы: проверка полей, затем копия прежнего пакета с новыми настройками.
async fn build(
    previous: Option<&InstallPackage>,
    input: &PackageInput,
    posts: &dyn PostStore,
    kind: &str,
    application: &str,
) -> Result<InstallPackage, String> {
    let link = TelegramPostLink::parse(input.post_url.as_deref())
        .ok_or("Ссылка на пост Telegram не распознана: жду https://t.me/c/<канал>/<пост> или https://t.me/<имя>/<пост>.")?;
    let mode = input.mode.as_deref().unwrap_or("auto").trim().to_lowercase();
    if !matches!(mode.as_str(), "auto" | "exe" | "rar") {
        return Err("Тип установки: auto, exe или rar.".into());
    }
    let mut installer_path = None;
    if input.installer_path.as_deref().is_some_and(|p| !p.trim().is_empty()) {
        let p = normalize_relative_path(input.installer_path.as_deref())
            .ok_or("Путь установщика должен быть относительным путём внутри архива, без «..» и диска (например Setup/setup.exe).")?;
        let lower = p.to_lowercase();
        if !lower.ends_with(".exe") && !lower.ends_with(".msi") {
            return Err("Установщик должен быть файлом .exe или .msi.".into());
        }
        installer_path = Some(p);
    }
    let version = trim(input.version.as_deref());
    if version.as_ref().is_some_and(|v| v.chars().count() > 40) {
        return Err("Версия слишком длинная (до 40 символов).".into());
    }
    let detection = clean_detection(input.detection.as_ref());
    if let Some(e) = validate_detection(&detection) {
        return Err(e.into());
    }
    let post_url = input.post_url.as_deref().unwrap_or("").trim().to_string();
    let url_changed = previous.is_none_or(|p| p.post_url != post_url);
    // Новые поля переносятся из прежней версии пакета: старые формы их не знают
    let mut package = match previous {
        Some(old) if !url_changed => old.clone(),
        Some(old) => InstallPackage {
            id: old.id.clone(),
            locked: old.locked.clone(),
            pending: old.pending,
            host: old.host.clone(),
            extra: old.extra.clone(),
            ..Default::default()
        },
        None => InstallPackage::default(),
    };
    if previous.is_some() && !url_changed {
        lock_legacy(&mut package);
    }
    package.version = version;
    package.post_url = post_url;
    package.mode = mode;
    package.installer_path = installer_path;
    package.detection = detection;
    if url_changed {
        package.files = vec![];
        package.last_error = None;
    }
    // Версии, добавленные владельцем вручную, сразу проверены; импорт ставит pending сам
    if previous.is_none() {
        package.pending = false;
    }
    apply_manual(&mut package, previous.filter(|_| !url_changed), input)?;
    if url_changed || package.files.is_empty() || input.refresh || input.reanalyze {
        match posts.read_post_content(&link).await {
            Ok(mut content) => {
                // Версия из разделённого альбома: только её документы
                if !package.file_filter.is_empty() {
                    content.files.retain(|f| package.file_filter.contains(&f.document_id));
                }
                carry_hashes(&package.files, &mut content.files);
                let fingerprint = |files: &[PackageFile]| files.iter().map(|f| format!("{}:{}", f.name, f.size_bytes)).collect::<Vec<_>>();
                let files_changed = fingerprint(&package.files) != fingerprint(&content.files);
                if files_changed {
                    package.inner_files.clear();
                }
                package.files = content.files;
                package.resolved_at = Some(chrono::Utc::now());
                package.last_error = None;
                // Конфигурацию определяем для нового поста, по запросу и когда сменились файлы
                if url_changed || input.reanalyze || files_changed || package.build.is_none() {
                    apply_analysis(&mut package, &content.text, kind, application);
                }
            }
            // Ошибка чтения поста не мешает сохранить черновик, но публикация без файлов невозможна
            Err(e) => {
                if url_changed {
                    package.files = vec![];
                }
                package.last_error = Some(e.0);
            }
        }
    }
    Ok(package)
}

/// SHA-256, проверенный раньше, переносится на тот же документ того же размера.
pub fn carry_hashes(old: &[PackageFile], new: &mut [PackageFile]) {
    for f in new.iter_mut() {
        if f.sha256.is_none() {
            f.sha256 = old.iter().find(|o| o.document_id == f.document_id && o.size_bytes == f.size_bytes && o.name == f.name).and_then(|o| o.sha256.clone());
        }
    }
}

fn update_file_summary(record: &mut ResourceRecord) {
    let Some(primary) = record.package.as_ref().filter(|p| !p.files.is_empty()) else { return };
    if primary.files.len() == 1 {
        record.file_name = Some(primary.files[0].name.clone());
    }
    record.file_size = primary.files.iter().map(|f| f.size_bytes).sum();
}

/// Старая форма: один пакет. Пустая ссылка убирает основной пакет (его место занимает следующий).
pub async fn apply(record: &mut ResourceRecord, input: &PackageInput, posts: &dyn PostStore) -> Option<String> {
    if input.post_url.as_deref().is_none_or(|u| u.trim().is_empty()) {
        record.package = if record.extra_packages.is_empty() { None } else { Some(record.extra_packages.remove(0)) };
        return None;
    }
    let (kind, app) = (record.kind.clone(), record.application.clone());
    let mut package = match build(record.package.as_ref(), input, posts, &kind, &app).await {
        Ok(p) => p,
        Err(e) => return Some(e),
    };
    // Старая админка не знает о версиях: прежняя версия не стирается
    if input.version.is_none() {
        package.version = record.package.as_ref().and_then(|p| p.version.clone());
    }
    record.package = Some(package);
    ensure_ids(record);
    update_file_summary(record);
    None
}

/// Новая форма: все версии списком, первая — основная. Пакет узнаётся по Id.
pub async fn apply_all(record: &mut ResourceRecord, inputs: &[PackageInput], posts: &dyn PostStore) -> Option<String> {
    let existing: Vec<InstallPackage> = record.all_packages().into_iter().cloned().collect();
    let filled: Vec<&PackageInput> = inputs.iter().filter(|i| i.post_url.as_deref().is_some_and(|u| !u.trim().is_empty())).collect();
    if filled.len() > 20 {
        return Some("Не больше 20 версий в одной карточке.".into());
    }
    let (kind, app) = (record.kind.clone(), record.application.clone());
    let mut built: Vec<InstallPackage> = vec![];
    for input in &filled {
        let matched = input.id.as_deref().filter(|i| !i.trim().is_empty()).and_then(|id| existing.iter().find(|p| p.id == id));
        let package = match build(matched, input, posts, &kind, &app).await {
            Ok(p) => p,
            Err(e) => {
                return Some(if filled.len() > 1 { format!("Версия {}: {e}", describe_version(input.version.as_deref(), built.len() + 1)) } else { e });
            }
        };
        // Одна сборка — один пост. Разные сборки одной версии (два репака 2024) — разные версии
        if built.iter().any(|p| same_post(&p.post_url, &package.post_url)) {
            return Some(format!(
                "Версия {} указана дважды: у двух версий одна и та же ссылка на пост.",
                describe_version(package.version.as_deref(), built.len() + 1)
            ));
        }
        built.push(package);
    }
    let mut iter = built.into_iter();
    record.package = iter.next();
    record.extra_packages = iter.collect();
    ensure_ids(record);
    update_file_summary(record);
    None
}

/// Готовы ли к публикации проверенные версии карточки. None — готовы. Непроверенные
/// (импортированные) версии в публикацию не идут и её не блокируют, но хотя бы одна
/// проверенная нужна.
pub fn publish_problem(record: &ResourceRecord) -> Option<String> {
    let packages = record.all_packages();
    if !packages.is_empty() && packages.iter().all(|p| p.pending) {
        return Some("ни одна версия ещё не проверена: отметьте проверенные версии в карточке.".into());
    }
    for (i, p) in packages.iter().enumerate().filter(|(_, p)| !p.pending) {
        if let Some(problem) = package_problem(p) {
            return Some(if packages.len() > 1 { format!("версия {}: {problem}", describe_version(p.version.as_deref(), i + 1)) } else { problem });
        }
    }
    None
}

pub fn package_problem(p: &InstallPackage) -> Option<String> {
    if p.files.is_empty() {
        return Some(format!("Файлы поста не получены{}", p.last_error.as_ref().map(|e| format!(": {e}")).unwrap_or_else(|| ".".into())));
    }
    if let Some(block) = p.build.as_ref().and_then(|b| b.blocked()) {
        return Some(format!("установка заблокирована — «{}»: {}", block.file, block.reason));
    }
    let names: Vec<&str> = p.files.iter().map(|f| f.name.as_str()).collect();
    let plan = plan(&names, &p.mode, p.installer_path.as_deref());
    match p.method.as_deref() {
        // Копирование и ручная установка обходятся без установщика, но не без всех томов
        Some("manual") | Some("copy") => plan.problem.filter(|_| plan.archives.iter().any(|a| !a.missing.is_empty())),
        _ => plan.problem,
    }
}

async fn serve_primary(State(state): State<Shared>, Path((id, index)): Path<(String, String)>, headers: HeaderMap) -> Response {
    serve(state, id, None, index, headers).await
}

async fn serve_package(State(state): State<Shared>, Path((id, package_id, index)): Path<(String, String, String)>, headers: HeaderMap) -> Response {
    serve(state, id, Some(package_id), index, headers).await
}

/// Разбор Range: одиночный диапазон в байтах. None — заголовка нет или он не разбирается.
fn parse_range(value: Option<&str>, total: i64) -> Option<Result<(i64, i64), ()>> {
    let v = value?.trim();
    let spec = v.strip_prefix("bytes=").or_else(|| v.strip_prefix("Bytes="))?;
    if spec.contains(',') {
        return None;
    }
    let (from, to) = spec.split_once('-')?;
    let (from, to) = (from.trim(), to.trim());
    let (start, end) = if !from.is_empty() {
        let start: i64 = from.parse().ok()?;
        let end = if to.is_empty() { total - 1 } else { to.parse::<i64>().ok()?.min(total - 1) };
        (start, end)
    } else {
        let suffix: i64 = to.parse().ok()?;
        ((total - suffix).max(0), total - 1)
    };
    if start >= total || start > end {
        return Some(Err(()));
    }
    Some(Ok((start, end)))
}

async fn serve(state: Shared, id: String, package_id: Option<String>, index: String, headers: HeaderMap) -> Response {
    // {index:int}: не число — маршрут не совпал
    let Ok(index) = index.parse::<i64>() else { return status_only(StatusCode::NOT_FOUND) };
    let session = match state.current_session(&headers).await {
        Ok(Some(s)) => s,
        Ok(None) => return message(StatusCode::UNAUTHORIZED, "Войдите в аккаунт, чтобы скачивать программы."),
        Err(r) => return r,
    };
    let record = match state.catalog.find(&id).await {
        Ok(Some(r)) if r.status == "published" && r.package.is_some() => r,
        Ok(_) => return message(StatusCode::NOT_FOUND, "Ресурс не найден."),
        Err(e) => return internal(e),
    };
    // Непроверенные (импортированные) версии наружу не отдаются
    let package = match &package_id {
        None => record.all_packages().into_iter().find(|p| !p.pending).cloned(),
        Some(pid) => record.all_packages().into_iter().find(|p| p.id.eq_ignore_ascii_case(pid) && !p.pending).cloned(),
    };
    let Some(package) = package else { return message(StatusCode::NOT_FOUND, "Версия не найдена.") };
    if index < 0 || index as usize >= package.files.len() {
        return message(StatusCode::NOT_FOUND, "Файл не найден.");
    }
    let file = package.files[index as usize].clone();
    let total = file.size_bytes;
    let (mut start, mut end) = (0, total - 1);
    let mut ranged = false;
    match parse_range(headers.get(header::RANGE).and_then(|v| v.to_str().ok()), total) {
        Some(Err(())) => {
            let mut r = status_only(StatusCode::RANGE_NOT_SATISFIABLE);
            r.headers_mut().insert(header::CONTENT_RANGE, HeaderValue::from_str(&format!("bytes */{total}")).unwrap());
            return r;
        }
        Some(Ok((s, e))) => {
            start = s;
            end = e;
            ranged = true;
        }
        None => {}
    }
    if start == 0 {
        let uid = session.user.id;
        let target = format!("{}:{}", record.id, file.name);
        let _ = state.identity.run(move |s| s.add_audit(Some(uid), "package.download", Some(&target), None)).await;
    }
    let count = end - start + 1;
    let mut stream = match state.posts.open(&file, start, count).await {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("Файл поста не отдан: {}", e.0);
            return message(StatusCode::BAD_GATEWAY, format!("Не удалось получить файл из Telegram: {}", e.0));
        }
    };
    // Первый кусок берём до отправки заголовков: ошибку можно честно вернуть кодом 502
    let first = match stream.next().await {
        Some(Ok(b)) => Some(b),
        Some(Err(e)) => {
            tracing::warn!("Файл поста не отдан: {}", e.0);
            return message(StatusCode::BAD_GATEWAY, format!("Не удалось получить файл из Telegram: {}", e.0));
        }
        None => None,
    };
    let body_stream = futures_util::stream::iter(first.map(Ok)).chain(stream.map(|r| {
        r.map_err(|e| {
            // Оборванный посреди поток рвёт соединение: клиент докачает с места обрыва
            tracing::warn!("Файл поста не отдан: {}", e.0);
            std::io::Error::other(e.0)
        })
    }));
    let mut response = Response::new(Body::from_stream(body_stream));
    *response.status_mut() = if ranged { StatusCode::PARTIAL_CONTENT } else { StatusCode::OK };
    let h = response.headers_mut();
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    // nginx по умолчанию копит ответ во временном файле: для гигабайтных файлов это забивает диск VPS
    h.insert("x-accel-buffering", HeaderValue::from_static("no"));
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(count));
    h.insert(header::CONTENT_DISPOSITION, crate::api::public::attachment(&file.name));
    if ranged {
        h.insert(header::CONTENT_RANGE, HeaderValue::from_str(&format!("bytes {start}-{end}/{total}")).unwrap());
    }
    response
}

/// Набор Id пакетов без учёта регистра (для проверок в тестах и админке).
pub fn package_ids(record: &ResourceRecord) -> HashSet<String> {
    record.all_packages().iter().map(|p| p.id.to_lowercase()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(parse_range(Some("bytes=0-"), 100), Some(Ok((0, 99))));
        assert_eq!(parse_range(Some("bytes=10-19"), 100), Some(Ok((10, 19))));
        assert_eq!(parse_range(Some("bytes=90-500"), 100), Some(Ok((90, 99))));
        assert_eq!(parse_range(Some("bytes=-10"), 100), Some(Ok((90, 99))));
        assert_eq!(parse_range(Some("bytes=100-"), 100), Some(Err(())));
        assert_eq!(parse_range(Some("bytes=5-1"), 100), Some(Err(())));
        assert_eq!(parse_range(Some("bytes=0-1,5-6"), 100), None);
        assert_eq!(parse_range(Some("items=0-1"), 100), None);
        assert_eq!(parse_range(None, 100), None);
    }

    #[test]
    fn detection_rules() {
        let ok = InstallDetection { exe_path: Some(r"%ProgramFiles%\Adobe\AfterFX.exe".into()), min_version: Some("17.0".into()), ..Default::default() };
        assert!(validate_detection(&ok).is_none());
        assert!(validate_detection(&InstallDetection { exe_path: Some("a.dll".into()), ..Default::default() }).is_some());
        assert!(validate_detection(&InstallDetection { registry_key: Some(r"HKCR\x".into()), ..Default::default() }).is_some());
        assert!(validate_detection(&InstallDetection { registry_value: Some("v".into()), ..Default::default() }).is_some());
        assert!(validate_detection(&InstallDetection { min_version: Some("17".into()), ..Default::default() }).is_some());
        assert!(validate_detection(&InstallDetection { min_version: Some("1.2.3-beta".into()), ..Default::default() }).is_none());
    }

    #[test]
    fn publish_problems() {
        let mut r =
            ResourceRecord { package: Some(InstallPackage { last_error: Some("нет доступа".into()), ..Default::default() }), ..Default::default() };
        assert_eq!(publish_problem(&r).as_deref(), Some("Файлы поста не получены: нет доступа"));
        r.package = Some(InstallPackage {
            files: vec![PackageFile { name: "A.part1.rar".into(), ..Default::default() }, PackageFile { name: "A.part3.rar".into(), ..Default::default() }],
            ..Default::default()
        });
        r.extra_packages = vec![InstallPackage {
            version: Some("2022".into()),
            files: vec![PackageFile { name: "x.exe".into(), ..Default::default() }],
            ..Default::default()
        }];
        assert_eq!(publish_problem(&r).as_deref(), Some("версия №1: Не хватает частей архива: A.part2.rar"));
    }
}
