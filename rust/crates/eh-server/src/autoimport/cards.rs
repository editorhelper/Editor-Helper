//! Разобранный ресурс → карточка каталога через тот же механизм, что у ручного импорта.
//!
//!  • файлы уже есть в каталоге (тот же документ Telegram) — ресурс привязывается к своей
//!    версии; версия, заведённая не автоимпортом, не трогается без просьбы владельца;
//!  • те же файлы (имена и размеры), но другой документ — повтор, новой версии нет;
//!  • продукт уже есть — новая версия в его карточке («не проверено»);
//!  • иначе — новый черновик с описанием из справочника или по тексту поста и обложкой.
//!
//! Тексты, созданные автоимпортом, помечены отпечатком: обновляются (например, строка
//! версий), только пока владелец их не правил. Своя обложка владельца не заменяется никогда.
//! Запись атомарная: если карточку изменили, пока шёл разбор, импорт повторится позже.

use std::collections::HashSet;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use eh_shared::build_info::{product_from_title, product_key};
use eh_shared::install_recipe::{detection_title, InstallMethod};

use super::analyze::{description_lines, Analysis};
use super::group::Unit;
use super::profiles::{self, squash};
use crate::api::admin::{new_id, slugify};
use crate::api::packages::{apply_analysis, carry_hashes, lock_legacy, strategy_of};
use crate::app::Shared;
use crate::storage::repository::ensure_ids;
use crate::storage::{InstallPackage, ResourceRecord};
use eh_shared::install_recipe::ReviewItem;

#[derive(Debug, Clone, Default)]
pub struct Applied {
    /// created, updated, unchanged, linked, duplicate.
    pub action: String,
    pub card_id: Option<String>,
    pub card_title: Option<String>,
    pub package_id: Option<String>,
    pub card_created: bool,
    pub duplicate_of: Option<String>,
    pub version: Option<String>,
    pub build: Option<String>,
    pub method: Option<String>,
    pub installer: Option<String>,
    pub detection: Option<String>,
    pub review: Vec<String>,
}

fn short_hash(s: &str) -> String {
    hex::encode(&Sha256::digest(s.trim().as_bytes())[..8])
}

fn auto_of(v: &serde_json::Map<String, Value>) -> Option<&serde_json::Map<String, Value>> {
    v.get("autoimport").and_then(Value::as_object)
}

/// Ключ ресурса, создавшего версию (у версий, заведённых не автоимпортом, его нет).
pub fn package_key(p: &InstallPackage) -> Option<String> {
    auto_of(&p.extra).and_then(|a| a.get("key")).and_then(Value::as_str).map(str::to_string)
}

fn kind_ru(kind: &str) -> &'static str {
    match kind {
        "Plugin" => "Плагин",
        "Script" => "Скрипт",
        "Extension" => "Расширение",
        "Preset" => "Пресет",
        _ => "Программа",
    }
}

/// «Unmult — это плагин, который…» → «плагин, который…».
fn strip_subject<'a>(line: &'a str, product: &str) -> &'a str {
    let l = line.to_lowercase();
    let p = product.to_lowercase();
    for lead in [p.as_str(), p.split_whitespace().next().unwrap_or("")] {
        if lead.is_empty() || !l.starts_with(lead) {
            continue;
        }
        let rest = &line[lead.len()..];
        for sep in [" — это ", " - это ", " – это ", " — ", " - ", " – ", ": "] {
            if let Some(r) = rest.strip_prefix(sep) {
                return r.trim();
            }
        }
    }
    line
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

fn install_line(p: &InstallPackage) -> String {
    match p.method.as_deref().and_then(InstallMethod::parse) {
        Some(InstallMethod::Copy) => match &p.target {
            Some(t) => format!("**Установка:** файлы копируются в папку {}.", t.kind.title()),
            None => "**Установка:** копирование файлов в папку редактора.".into(),
        },
        Some(InstallMethod::Portable) => "**Установка:** без установщика — распаковка в выбранную папку.".into(),
        Some(InstallMethod::Manual) => "**Установка:** вручную — файлы скачиваются, дальше по инструкции.".into(),
        _ => "**Установка:** через установщик программы.".into(),
    }
}

/// Тексты карточки: короткое и полное описание, теги.
fn texts(title: &str, a: &Analysis, unit: &Unit, versions: &[String], p: &InstallPackage, kind: &str, application: &str) -> (String, String, Vec<String>) {
    if let Some(profile) = super::curated::find(title) {
        return (profile.short.clone(), profile.description(versions), vec![profile.application.clone(), profile.title.clone(), profile.author.clone()]);
    }
    if let Some(profile) = a.profile {
        return (profile.short.to_string(), profiles::long_description(profile, versions), profile.tags.iter().map(|t| t.to_string()).collect());
    }
    let lines = description_lines(&unit.text);
    let first = lines.first().map(|l| strip_subject(l, title).to_string());
    let short = first
        .as_deref()
        .map(|f| capitalize(f).chars().take(280).collect::<String>())
        .unwrap_or_else(|| format!("{} для {application}: описание не указано в посте — заполните.", kind_ru(kind)));
    let mut long = match &first {
        Some(f) => format!("**{title}** — {f}"),
        None => format!("**{title}** — {} для {application}.", kind_ru(kind).to_lowercase()),
    };
    if lines.len() > 1 {
        long.push_str("\n\n");
        long.push_str(&lines[1..].join(" "));
    }
    long.push_str("\n\n");
    long.push_str(&install_line(p));
    long.push_str("\n\n");
    long.push_str(&profiles::versions_line(title, versions));
    if let Some(d) = &a.developer {
        long.push_str(&format!("\n\n**Разработчик:** {d}"));
    }
    long.push_str("\n\n**Платформа:** Windows");
    let mut tags = vec![application.to_string(), kind_ru(kind).to_string(), title.to_string()];
    tags.dedup();
    (short, long, tags)
}

fn versions_of(record: &ResourceRecord) -> Vec<String> {
    record.all_packages().iter().filter_map(|p| p.version.clone()).collect()
}

/// Совпадает ли карточка с продуктом.
fn same_product(r: &ResourceRecord, key: &str) -> bool {
    if key.is_empty() {
        return false;
    }
    let stored = r.extra.get("productKey").and_then(Value::as_str).map(squash);
    let by_title = product_from_title(&r.title).map(|t| squash(&t));
    let profile_hit = profiles::find(&r.title).is_some_and(|p| p.keys.contains(&key) || squash(p.title) == key);
    let curated_hit = super::curated::find(&r.title).is_some_and(|p| squash(&p.title) == key || p.aliases.iter().any(|a| squash(a) == key));
    stored.as_deref() == Some(key) || by_title.as_deref() == Some(key) || squash(&r.title) == key || profile_hit || curated_hit
}

fn package_view(p: &InstallPackage) -> (Option<String>, Option<String>, Option<String>, Option<String>) {
    (
        p.build.as_ref().map(|b| b.label()),
        p.method.clone(),
        p.installer_path.clone().or_else(|| p.portable_exe.clone()).or_else(|| p.target.as_ref().map(|t| t.kind.title().to_string())),
        Some(detection_title(strategy_of(p)).to_string()),
    )
}

/// Пакет из ресурса: файлы, состав архива, сведения EXE, конфигурация установки.
fn fill_package(p: &mut InstallPackage, unit: &Unit, a: &Analysis, chat: &str, kind: &str, application: &str) {
    let mut files = unit.files.clone();
    carry_hashes(&p.files, &mut files);
    let changed =
        p.files.iter().map(|f| (f.document_id, f.size_bytes)).collect::<Vec<_>>() != files.iter().map(|f| (f.document_id, f.size_bytes)).collect::<Vec<_>>();
    if changed && !p.files.is_empty() {
        p.pending = true;
    }
    p.files = files;
    if p.post_url.trim().is_empty() {
        p.post_url = unit.post_url(chat);
    }
    p.file_filter = if unit.split { unit.files.iter().map(|f| f.document_id).collect() } else { vec![] };
    if a.archive.is_some() || !a.inner.is_empty() {
        p.inner_files = a.inner.clone();
    }
    if let Some(m) = &a.installer_meta {
        p.installer_meta = Some(m.clone());
    }
    p.resolved_at = Some(chrono::Utc::now());
    p.last_error = None;
    apply_analysis(p, &unit.text, kind, application);
    if !p.is_locked("version") {
        if let Some(v) = &a.version {
            p.version = Some(v.clone());
            // Версия взята из подписи части альбома («2», «2025 AE»): вопроса о версии больше нет
            p.review.retain(|r| r.field != "version");
        }
    }
    // Предполагаемое имя в «Установленных приложениях» — от итогового названия продукта, а не
    // от заголовка поста («Red Giant + Universe» → «Red Giant 2026.1.0»)
    if !p.is_locked("detection") {
        if let (Some(old), Some(product), Some(version)) = (p.detection.uninstall_name.clone(), a.product.as_deref(), a.recipe.build.version.as_deref()) {
            let name = format!("{product} {version}");
            if name != old {
                p.detection.uninstall_name = Some(name.clone());
                for r in p.review.iter_mut() {
                    r.reason = r.reason.replace(&old, &name);
                }
            }
        }
    }
    // Нарушения целостности и опасные пути — на проверку; опасные пути запрещают установку
    for pr in a.problems.iter().take(8) {
        if !p.review.iter().any(|r| &r.reason == pr) {
            p.review.push(ReviewItem { field: "files".into(), reason: pr.clone() });
        }
    }
    if a.unsafe_paths || a.encrypted {
        if !p.is_locked("method") {
            p.method = Some("manual".into());
        }
        p.detection_strategy = Some(strategy_of(p).into());
    }
    p.extra.insert("autoimport".into(), json!({ "key": unit.key, "fingerprint": unit.fingerprint() }));
}

/// Обновить тексты карточки, созданные автоимпортом, если владелец их не правил.
fn refresh_auto_texts(r: &mut ResourceRecord, short: &str, long: &str, tags: &[String]) {
    let Some(auto) = r.extra.get("autoimport").and_then(Value::as_object).cloned() else { return };
    let mut auto = auto;
    let same = |auto: &serde_json::Map<String, Value>, field: &str, now: &str| auto.get(field).and_then(Value::as_str) == Some(short_hash(now).as_str());
    if same(&auto, "short", &r.description) && r.description != short {
        r.description = short.to_string();
        auto.insert("short".into(), json!(short_hash(short)));
    }
    let current_long = r.long_description.clone().unwrap_or_default();
    if same(&auto, "long", &current_long) && current_long != long {
        r.long_description = Some(long.to_string());
        auto.insert("long".into(), json!(short_hash(long)));
    }
    let tags_now = r.tags.join(",");
    if same(&auto, "tags", &tags_now) && tags_now != tags.join(",") {
        r.tags = tags.to_vec();
        auto.insert("tags".into(), json!(short_hash(&tags.join(","))));
    }
    r.extra.insert("autoimport".into(), Value::Object(auto));
}

pub async fn apply(state: &Shared, unit: &Unit, a: &Analysis, chat: &str, reanalyze: bool) -> Result<Applied, String> {
    let catalog = state.catalog.load_catalog().await.map_err(|e| e.to_string())?;
    let docs: HashSet<i64> = unit.files.iter().map(|f| f.document_id).collect();

    // 1. Тот же документ уже в каталоге
    let mut holder: Option<(usize, usize)> = None;
    for (ri, r) in catalog.resources.iter().enumerate() {
        let packages = r.all_packages();
        let hit = packages
            .iter()
            .position(|p| p.files.iter().any(|f| docs.contains(&f.document_id)) && !p.pending)
            .or_else(|| packages.iter().position(|p| p.files.iter().any(|f| docs.contains(&f.document_id))));
        if let Some(pi) = hit {
            // Своя версия ресурса важнее чужой
            let ours = package_key(packages[pi]).as_deref() == Some(unit.key.as_str());
            if holder.is_none() || ours {
                holder = Some((ri, pi));
            }
            if ours {
                break;
            }
        }
    }
    let kind_for = |r: &ResourceRecord| (r.kind.clone(), r.application.clone());

    if let Some((ri, pi)) = holder {
        let record = catalog.resources[ri].clone();
        let packages: Vec<InstallPackage> = record.all_packages().into_iter().cloned().collect();
        let p = &packages[pi];
        let key = package_key(p);
        let (build, method, installer, detection) = package_view(p);
        let base = Applied {
            card_id: Some(record.id.clone()),
            card_title: Some(record.title.clone()),
            package_id: Some(p.id.clone()),
            version: p.version.clone(),
            build,
            method,
            installer,
            detection,
            ..Default::default()
        };
        match key.as_deref() {
            Some(k) if k != unit.key => return Ok(Applied { action: "duplicate".into(), duplicate_of: Some(k.to_string()), ..base }),
            None if !reanalyze => {
                // Сообщения того же альбома (в ручном импорте каждое было отдельной версией)
                let twins = packages.iter().filter(|q| q.files.iter().any(|f| docs.contains(&f.document_id))).count();
                let mut applied = Applied { action: "linked".into(), ..base };
                if twins > 1 {
                    applied.review.push(format!(
                        "Эти файлы есть в {twins} версиях карточки «{}» — это одно сообщение альбома, лишние версии можно удалить.",
                        record.title
                    ));
                }
                return Ok(applied);
            }
            _ => {}
        }
        // Своя версия (или владелец попросил разобрать заново): обновляем неисправленное вручную
        let (kind, app) = kind_for(&record);
        let mut packages = packages;
        let before = serde_json::to_value(&packages[pi]).unwrap_or_default();
        {
            let p = &mut packages[pi];
            lock_legacy(p);
            fill_package(p, unit, a, chat, &kind, &app);
        }
        crate::api::import::mark_duplicate(&mut packages, pi);
        let mut after = serde_json::to_value(&packages[pi]).unwrap_or_default();
        let mut before = before;
        for v in [&mut before, &mut after] {
            if let Some(o) = v.as_object_mut() {
                o.remove("resolvedAt");
            }
        }
        let changed = before != after;
        let mut updated = record.clone();
        let mut iter = packages.into_iter();
        updated.package = iter.next();
        updated.extra_packages = iter.collect();
        ensure_ids(&mut updated);
        let title = updated.title.clone();
        if let Some(p) = updated.all_packages().get(pi).map(|p| (*p).clone()) {
            let (short, long, tags) = texts(&title, a, unit, &versions_of(&updated), &p, &kind, &app);
            refresh_auto_texts(&mut updated, &short, &long, &tags);
        }
        if changed || updated != record {
            save(state, &record, updated.clone()).await?;
        }
        let p = updated.all_packages()[pi].clone();
        let (build, method, installer, detection) = package_view(&p);
        return Ok(Applied {
            action: if changed { "updated".into() } else { "unchanged".into() },
            version: p.version.clone(),
            build,
            method,
            installer,
            detection,
            review: p.review.iter().map(|r| r.reason.clone()).collect(),
            ..base
        });
    }

    // 2. Те же файлы под другим документом — повтор загрузки
    let print: Vec<(String, i64)> = {
        let mut v: Vec<(String, i64)> = unit.files.iter().map(|f| (f.name.to_lowercase(), f.size_bytes)).collect();
        v.sort();
        v
    };
    for r in &catalog.resources {
        for p in r.all_packages() {
            let mut theirs: Vec<(String, i64)> = p.files.iter().map(|f| (f.name.to_lowercase(), f.size_bytes)).collect();
            theirs.sort();
            let hashes = |files: &[crate::storage::PackageFile]| -> Option<Vec<(String, i64)>> {
                let mut out = files.iter().map(|f| f.sha256.as_ref().map(|h| (h.to_lowercase(), f.size_bytes))).collect::<Option<Vec<_>>>()?;
                out.sort();
                Some(out)
            };
            let hash_match = match (hashes(&unit.files), hashes(&p.files)) {
                (Some(a), Some(b)) => Some(!a.is_empty() && a == b),
                _ => None,
            };
            if hash_match.unwrap_or(!print.is_empty() && theirs == print) {
                let evidence = if hash_match == Some(true) { "одинаковый SHA-256" } else { "одинаковые имена и размеры" };
                return Ok(Applied {
                    action: "duplicate".into(),
                    card_id: Some(r.id.clone()),
                    card_title: Some(r.title.clone()),
                    package_id: Some(p.id.clone()),
                    duplicate_of: Some(format!("{} {}", r.title, p.version.clone().unwrap_or_default()).trim().to_string()),
                    version: p.version.clone(),
                    review: vec![format!(
                        "Те же файлы ({evidence}), что у версии {} карточки «{}»: повторная загрузка, новая версия не создана.",
                        p.version.clone().unwrap_or_default(),
                        r.title
                    )],
                    ..Default::default()
                });
            }
        }
    }

    // 3. Карточка продукта или новая
    let title = a.product.clone().ok_or("Не удалось определить продукт: ни текст поста, ни имена файлов его не называют.")?;
    let key = squash(&title);
    let existing = catalog.resources.iter().find(|r| same_product(r, &key)).cloned();
    let card_created = existing.is_none();
    let mut record = match &existing {
        Some(r) => r.clone(),
        None => {
            let mut slug = slugify(&title);
            if catalog.resources.iter().any(|r| r.slug.eq_ignore_ascii_case(&slug)) {
                slug = format!("{slug}-{}", &uuid::Uuid::new_v4().simple().to_string()[..6]);
            }
            ResourceRecord {
                id: new_id(Some(&slug), &title),
                slug,
                title: title.clone(),
                kind: a.kind.clone(),
                application: a.application.clone(),
                author: a.developer.clone(),
                // Неизвестная версия остаётся пустой: «1.0.0» была бы выдумкой
                version: a.version.clone().unwrap_or_default(),
                status: "draft".into(),
                ..Default::default()
            }
        }
    };
    let mut packages: Vec<InstallPackage> = record.all_packages().into_iter().cloned().collect();
    if packages.len() >= 20 {
        return Err(format!("В карточке «{}» уже 20 версий — больше не добавить.", record.title));
    }
    let (kind, app) = kind_for(&record);
    let mut p = InstallPackage { pending: true, ..Default::default() };
    fill_package(&mut p, unit, a, chat, &kind, &app);
    if card_created && a.application_guessed {
        p.review.push(ReviewItem {
            field: "application".into(), reason: format!("Программа карточки по посту не определилась — выбрана «{app}», проверьте.")
        });
    }
    packages.push(p);
    let index = packages.len() - 1;
    crate::api::import::mark_duplicate(&mut packages, index);
    let mut iter = packages.into_iter();
    record.package = iter.next();
    record.extra_packages = iter.collect();
    ensure_ids(&mut record);
    let package = record.all_packages()[index].clone();
    let (short, long, tags) = texts(&record.title.clone(), a, unit, &versions_of(&record), &package, &kind, &app);
    if card_created {
        record.description = short.clone();
        record.long_description = Some(long.clone());
        record.tags = tags.clone();
        if let Some(profile) = super::curated::find(&record.title) {
            profile.annotate(&mut record);
        }
        record.installation_type = match package.method.as_deref() {
            Some("copy") => "CopyToFolder".into(),
            Some("manual") => "Manual".into(),
            _ => "Installer".into(),
        };
        record.extra.insert("productKey".into(), json!(product_key(&title)));
        record.extra.insert(
            "autoimport".into(),
            json!({ "created": true, "short": short_hash(&short), "long": short_hash(&long), "tags": short_hash(&tags.join(",")) }),
        );
    } else {
        refresh_auto_texts(&mut record, &short, &long, &tags);
    }
    // Версия карточки — новейшая, если карточку завёл автоимпорт
    if card_created || record.extra.get("autoimport").is_some() {
        if let Some(latest) = versions_of(&record).into_iter().max_by(|x, y| profiles::version_cmp(x, y)) {
            record.version = latest;
        }
    }
    // Обложка: одна на все версии; своя обложка владельца не заменяется
    if record.banner.is_none() {
        let built_in = eh_cover::spec_for(&crate::api::covers::cover_title(&record)).icon.is_some();
        let result = match (&a.icon, built_in) {
            (Some(icon), false) => crate::api::covers::generate_with_icon(state, &mut record, icon.clone()).await,
            _ => crate::api::covers::generate_for(state, &mut record).await,
        };
        if let Err(e) = result {
            tracing::warn!("Обложка для «{}» не создана: {e}", record.title);
        }
    }
    match &existing {
        Some(old) => save(state, old, record.clone()).await?,
        None => insert(state, record.clone()).await?,
    }
    let (build, method, installer, detection) = package_view(&package);
    let mut review: Vec<String> = package.review.iter().map(|r| r.reason.clone()).collect();
    if a.icon.is_some() && record.extra.contains_key("coverIcon") {
        review.push("Иконка обложки взята из установщика — проверьте, что это значок программы.".into());
    }
    Ok(Applied {
        action: "created".into(),
        card_id: Some(record.id.clone()),
        card_title: Some(record.title.clone()),
        package_id: Some(package.id.clone()),
        card_created,
        version: package.version.clone(),
        build,
        method,
        installer,
        detection,
        review,
        ..Default::default()
    })
}

/// Запись изменённой карточки, если её никто не поменял с момента чтения.
async fn save(state: &Shared, before: &ResourceRecord, after: ResourceRecord) -> Result<(), String> {
    let stamp = before.updated_at;
    let id = before.id.clone();
    let ok = state
        .catalog
        .update_catalog(move |c| {
            let Some(r) = c.resources.iter_mut().find(|r| r.id == id) else { return false };
            if r.updated_at != stamp {
                return false;
            }
            let mut after = after;
            after.updated_at = crate::time::NetDate::now();
            *r = after;
            c.last_updated = crate::time::NetDate::now();
            true
        })
        .await
        .map_err(|e| e.to_string())?;
    if ok {
        Ok(())
    } else {
        Err("Карточку изменили во время разбора — повторю позже.".into())
    }
}

async fn insert(state: &Shared, record: ResourceRecord) -> Result<(), String> {
    let key = squash(&record.title);
    let ok = state
        .catalog
        .update_catalog(move |c| {
            // Параллельно могли завести ту же программу
            if c.resources.iter().any(|r| r.id == record.id || same_product(r, &key)) {
                return false;
            }
            let mut record = record;
            record.updated_at = crate::time::NetDate::now();
            record.published_at = crate::time::NetDate::now();
            c.resources.push(record);
            c.last_updated = crate::time::NetDate::now();
            true
        })
        .await
        .map_err(|e| e.to_string())?;
    if ok {
        Ok(())
    } else {
        Err("Карточку этой программы только что создали — повторю, чтобы добавить версию в неё.".into())
    }
}
