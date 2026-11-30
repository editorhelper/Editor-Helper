//! Разбор одного ресурса без запуска и без полного скачивания:
//!  1) состав и целостность архивов — по заголовкам (`archive.rs`);
//!  2) установщик: путь внутри архива, сведения EXE (компания, копирайт, подпись) и иконка —
//!     в том числе у несжатого EXE прямо внутри архива;
//!  3) конфигурация установки общим генератором (`install_recipe`);
//!  4) продукт, версия, тип, программа и разработчик — справочник, текст поста, имена файлов.
//!
//! Чего не удалось установить, попадает в `review` — карточка не выдаёт догадку за факт.

use std::sync::{Arc, LazyLock};

use regex::Regex;

use eh_shared::build_info::{self, product_from_title, readable_file_name, title_line};
use eh_shared::install_recipe::{generate, Analysis as Recipe, RecipeInput};
use eh_shared::package_plan::plan;
use eh_shared::pe_meta::InstallerMeta;

use super::archive::{self, EntrySource, Listing, RangeSource};
use super::group::Unit;
use super::model::ArchiveSummary;
use super::profiles::{self, Profile};
use super::remote::{pe_info, Budget, RemoteSource};
use crate::storage::PackageFile;
use crate::telegram::posts::PostStore;

/// Сколько запросов и байтов можно потратить на заголовки одного ресурса.
pub const HEADER_REQUESTS: u32 = 600;
pub const HEADER_BYTES: u64 = 400 * 1024 * 1024;
/// Заметных имён из архива в карточке — не больше.
const MAX_NOTABLE: usize = 300;

pub struct Analysis {
    pub product: Option<String>,
    pub version: Option<String>,
    pub kind: String,
    pub application: String,
    pub application_guessed: bool,
    pub developer: Option<String>,
    pub profile: Option<&'static Profile>,
    pub archive: Option<ArchiveSummary>,
    /// Заметные файлы внутри (для `InstallPackage.inner_files`).
    pub inner: Vec<String>,
    pub installer_meta: Option<InstallerMeta>,
    pub icon: Option<Vec<u8>>,
    pub recipe: Recipe,
    /// Нарушения целостности и опасные признаки.
    pub problems: Vec<String>,
    /// Что проверить владельцу (кроме полей конфигурации).
    pub review: Vec<String>,
    pub missing_parts: bool,
    pub encrypted: bool,
    /// Опасные пути внутри архива: автоматическая установка запрещена.
    pub unsafe_paths: bool,
}

/// Текст поста для описания: без хэштегов, путей установки, «Переслано» и строк про активацию.
pub fn description_lines(text: &str) -> Vec<String> {
    static PATH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(?:установка|install)[^:]*:|[a-z]:\\|%appdata%").unwrap());
    text.lines()
        .map(|l| l.trim().trim_start_matches(['-', '•', '*']).trim())
        .filter(|l| !l.is_empty())
        .filter(|l| !l.split_whitespace().all(|w| w.starts_with('#')))
        .filter(|l| !PATH.is_match(l))
        .filter(|l| !build_info::is_activation_text(l))
        .filter(|l| !matches!(l.to_lowercase().as_str(), "переслано" | "forwarded"))
        .filter(|l| !l.to_lowercase().contains("репак от") && !l.to_lowercase().contains("repack by"))
        .map(|l| l.replace(['\u{200b}', '\u{feff}'], ""))
        .filter(|l| l.chars().filter(|c| c.is_alphabetic()).count() >= 6)
        .collect()
}

/// Тип ресурса по тексту и файлам, если справочник молчит.
fn kind_from(text: &str, files: &[&str], inner: &[&str]) -> Option<&'static str> {
    let l = text.to_lowercase();
    let any = |exts: &[&str]| files.iter().chain(inner.iter()).any(|n| exts.iter().any(|e| n.to_lowercase().ends_with(e)));
    if any(&[".jsx", ".jsxbin"]) || l.contains("скрипт") || l.contains("script") {
        Some("Script")
    } else if any(&[".aex", ".8bf", ".plugin"]) || l.contains("плагин") || l.contains("plugin") {
        Some("Plugin")
    } else if any(&[".zxp"]) || l.contains("расширени") || l.contains("extension") {
        Some("Extension")
    } else if any(&[".ffx"]) || l.contains("пресет") {
        Some("Preset")
    } else {
        None
    }
}

fn application_from(text: &str) -> Option<&'static str> {
    let l = text.to_lowercase();
    if l.contains("photoshop") {
        Some("Photoshop")
    } else if l.contains("premiere") {
        Some("Premiere Pro")
    } else if l.contains("after effects") || l.contains("afrer effects") || Regex::new(r"\(AE\)|\bAE\b").map(|r| r.is_match(text)).unwrap_or(false) {
        Some("After Effects")
    } else {
        None
    }
}

/// «Fast Layers by Payynuz.jsx»: автор скрипта или плагина из имени файла (не репака).
fn developer_from_file(name: &str) -> Option<String> {
    static BY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:^|\s)by\s+([\p{L}\p{N}][\p{L}\p{N}_.\-]{1,30})\s*$").unwrap());
    let readable = readable_file_name(name);
    let lower = readable.to_lowercase();
    if lower.contains("repack") || lower.contains("репак") || lower.contains("portable") {
        return None;
    }
    BY.captures(&readable).map(|c| c[1].to_string())
}

fn is_notable(name: &str) -> bool {
    let l = name.to_lowercase();
    [".exe", ".msi", ".aex", ".8bf", ".jsx", ".jsxbin", ".zxp", ".ffx", ".plugin", ".nfo", ".txt", ".url", ".pdf"].iter().any(|e| l.ends_with(e))
        || l.ends_with("csxs/manifest.xml")
}

fn unsafe_path(name: &str) -> bool {
    let n = name.replace('\\', "/");
    n.starts_with('/') || n.chars().nth(1) == Some(':') || n.split('/').any(|p| p == "..")
}

/// Чтение заголовков архивов ресурса в фоновом потоке.
pub(crate) fn list_sets(posts: Arc<dyn PostStore>, files: Vec<PackageFile>, rt: tokio::runtime::Handle) -> (Vec<(String, usize, Result<Listing, String>)>, (u32, u64)) {
    let budget = Budget::new(HEADER_REQUESTS, HEADER_BYTES);
    let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
    let p = plan(&names, "auto", None);
    let mut out = vec![];
    for set in p.archives.iter().take(4) {
        // Читаем подряд от первого тома до первого пропуска
        let mut vols: Vec<PackageFile> = vec![];
        if set.missing.iter().any(|m| m.eq_ignore_ascii_case(&set.first_volume)) {
            out.push((set.base_name.clone(), p.archives.len(), Err(format!("Нет первого тома «{}» — состав архива не прочитать.", set.first_volume))));
            continue;
        }
        for v in &set.volumes {
            if let Some(f) = files.iter().find(|f| f.name.eq_ignore_ascii_case(v)) {
                vols.push(f.clone());
            }
        }
        let mut sources: Vec<RemoteSource> = vols.iter().map(|f| RemoteSource::new(posts.clone(), f.clone(), rt.clone(), budget.clone())).collect();
        let mut refs: Vec<&mut dyn RangeSource> = sources.iter_mut().map(|s| s as &mut dyn RangeSource).collect();
        out.push((set.base_name.clone(), p.archives.len(), archive::list(&mut refs)));
    }
    (out, budget.used())
}

/// Сведения EXE: у EXE в посте — по самому файлу, у несжатого EXE в архиве — по его данным.
fn read_pe(posts: Arc<dyn PostStore>, files: Vec<PackageFile>, rt: tokio::runtime::Handle, target: PeTarget) -> Option<(InstallerMeta, Option<Vec<u8>>)> {
    let budget = Budget::new(80, 40 * 1024 * 1024);
    match target {
        PeTarget::Post(file) => {
            let mut src = RemoteSource::new(posts, file.clone(), rt, budget);
            pe_info(&mut src, &file.name)
        }
        PeTarget::Inner { volumes, entry_name, segments, size } => {
            let vols: Vec<PackageFile> = volumes.iter().filter_map(|v| files.iter().find(|f| f.name.eq_ignore_ascii_case(v)).cloned()).collect();
            let mut sources: Vec<RemoteSource> = vols.into_iter().map(|f| RemoteSource::new(posts.clone(), f, rt.clone(), budget.clone())).collect();
            let mut refs: Vec<&mut dyn RangeSource> = sources.iter_mut().map(|s| s as &mut dyn RangeSource).collect();
            let mut es = EntrySource { volumes: &mut refs, segments };
            if es.size() != size {
                return None;
            }
            pe_info(&mut es, &entry_name)
        }
    }
}

enum PeTarget {
    Post(PackageFile),
    Inner { volumes: Vec<String>, entry_name: String, segments: Vec<archive::Segment>, size: u64 },
}

pub async fn analyze(posts: Arc<dyn PostStore>, unit: &Unit) -> Analysis {
    let names: Vec<String> = unit.files.iter().map(|f| f.name.clone()).collect();
    let name_refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let p = plan(&name_refs, "auto", None);
    let mut problems: Vec<String> = vec![];
    let mut review: Vec<String> = vec![];
    let mut missing_parts = p.archives.iter().any(|a| !a.missing.is_empty());
    for a in &p.archives {
        if !a.missing.is_empty() {
            problems.push(format!("Не хватает частей архива «{}»: {}.", a.base_name, a.missing.join(", ")));
        }
    }

    // ---------- архивы
    let rt = tokio::runtime::Handle::current();
    let (sets, used) = if p.archives.is_empty() {
        (vec![], (0, 0))
    } else {
        let (posts2, files2, rt2) = (posts.clone(), unit.files.clone(), rt.clone());
        tokio::task::spawn_blocking(move || list_sets(posts2, files2, rt2)).await.unwrap_or_else(|_| (vec![], (0, 0)))
    };
    let mut summary: Option<ArchiveSummary> = None;
    let mut inner: Vec<String> = vec![];
    let mut encrypted = false;
    let mut unsafe_paths = false;
    let mut entries_for_pe: Vec<(Vec<String>, archive::Entry)> = vec![];
    for (base, count, result) in &sets {
        let prefix = if *count > 1 { format!("{}/", base) } else { String::new() };
        match result {
            Err(e) => problems.push(format!("Архив «{base}»: {e}")),
            Ok(l) => {
                let s = summary.get_or_insert_with(|| ArchiveSummary { format: l.format.clone(), complete: true, ..Default::default() });
                s.volumes += l.volumes;
                s.entries += l.entries.len();
                s.files += l.files().count();
                s.unpacked_bytes += l.total_size();
                s.complete &= l.complete;
                s.encrypted |= l.encrypted_headers || l.files().any(|e| e.encrypted);
                s.solid |= l.solid;
                for pr in &l.problems {
                    s.problems.push(format!("«{base}»: {pr}"));
                    problems.push(format!("Архив «{base}»: {pr}"));
                }
                if l.needs_next_volume {
                    missing_parts = true;
                }
                if l.encrypted_headers {
                    encrypted = true;
                    review.push(format!("Архив «{base}» защищён паролем: состав не прочитан, автоматическая установка невозможна без пароля."));
                } else if l.files().any(|e| e.encrypted) {
                    encrypted = true;
                    review.push(format!("Файлы в архиве «{base}» зашифрованы паролем: распаковать без пароля нельзя."));
                }
                let bad: Vec<&str> = l.entries.iter().filter(|e| unsafe_path(&e.name)).map(|e| e.name.as_str()).take(5).collect();
                if !bad.is_empty() {
                    unsafe_paths = true;
                    problems.push(format!("В архиве «{base}» опасные пути (выход за папку распаковки): {}.", bad.join(", ")));
                }
                let links: Vec<&str> = l.entries.iter().filter(|e| e.link).map(|e| e.name.as_str()).take(5).collect();
                if !links.is_empty() {
                    problems.push(format!("В архиве «{base}» есть ссылки — при распаковке они пропускаются: {}.", links.join(", ")));
                }
                let packed: u64 = l.files().map(|e| e.packed).sum();
                let unpacked = l.total_size();
                if unpacked > 200 * 1024 * 1024 * 1024 || (unpacked > 20 * 1024 * 1024 * 1024 && packed > 0 && unpacked / packed.max(1) > 100) {
                    problems.push(format!("Архив «{base}» распаковывается в подозрительно большой объём: {} ГБ.", unpacked / 1024 / 1024 / 1024));
                }
                let vols: Vec<String> = p.archives.iter().find(|a| &a.base_name == base).map(|a| a.volumes.clone()).unwrap_or_default();
                for e in l.files() {
                    let name = format!("{prefix}{}", e.name);
                    if is_notable(&e.name) && inner.len() < MAX_NOTABLE {
                        inner.push(name.clone());
                    }
                    if e.name.to_lowercase().ends_with(".exe") && e.stored && !e.encrypted {
                        let mut entry = e.clone();
                        entry.name = name;
                        entries_for_pe.push((vols.clone(), entry));
                    }
                }
                if s.notable.len() < 60 {
                    for n in l.files().filter(|e| is_notable(&e.name)).map(|e| format!("{prefix}{}", e.name)).take(60 - s.notable.len()) {
                        s.notable.push(n);
                    }
                }
            }
        }
    }
    if let Some(s) = summary.as_mut() {
        (s.requests, s.read_bytes) = used;
    }

    // ---------- тип и программа: справочник по продукту, затем текст и файлы
    let text = unit.text.as_str();
    let probe = build_info::analyze(text, &name_refs, &inner.iter().map(String::as_str).collect::<Vec<_>>());
    let raw_product = unit.product_hint.clone().or_else(|| probe.product.clone()).or_else(|| title_line(text).and_then(|t| product_from_title(&t)));
    // Текст поста — не всегда заголовок («в redgiant-2026.3.0-win.exe хранятся…»): если
    // справочник знает продукт только по имени файла, верим имени файла
    let file_product = unit.files.first().map(|f| readable_file_name(&f.name)).and_then(|r| product_from_title(&r));
    let raw_product = match (raw_product, file_product) {
        (Some(t), Some(f)) if unit.product_hint.is_none() && profiles::find(&t).is_none() && profiles::find(&f).is_some() => Some(f),
        (t, f) => t.or(f),
    };
    let profile = raw_product.as_deref().and_then(profiles::find);
    let inner_refs: Vec<&str> = inner.iter().map(String::as_str).collect();
    let kind_hint = profile.map(|p| p.kind).or_else(|| kind_from(text, &name_refs, &inner_refs));
    let app_hint = profile.map(|p| p.application).or_else(|| application_from(text));

    let recipe = generate(&RecipeInput { post_text: text, files: &name_refs, inner: &inner_refs, resource_type: kind_hint, application: app_hint });
    let method = recipe.recipe.method.as_str();
    let target_kind = recipe.recipe.target.as_ref().map(|t| t.kind);
    let kind = kind_hint
        .map(str::to_string)
        .or_else(|| {
            target_kind.map(|t| match t {
                eh_shared::install_recipe::TargetKind::AeScripts | eh_shared::install_recipe::TargetKind::AeScriptUiPanels | eh_shared::install_recipe::TargetKind::PsScripts => {
                    "Script".to_string()
                }
                eh_shared::install_recipe::TargetKind::CepExtension => "Extension".into(),
                eh_shared::install_recipe::TargetKind::AePresets => "Preset".into(),
                _ => "Plugin".into(),
            })
        })
        .unwrap_or_else(|| if method == "copy" { "Plugin".into() } else { "Program".into() });
    let target_app = target_kind.map(|t| t.app()).filter(|a| *a != "Adobe CEP");
    let application_named = app_hint.or(target_app);
    let application_guessed = application_named.is_none();
    let application = application_named.unwrap_or("After Effects").to_string();
    if application_guessed {
        review.push("Программа-редактор по посту не определилась — выбрана «After Effects», проверьте.".into());
    }

    // Копирование переносит только файлы своего типа: остальное в архиве — повод проверить
    if let (eh_shared::install_recipe::InstallMethod::Copy, Some(t)) = (recipe.recipe.method, recipe.recipe.target.as_ref()) {
        let ours = t.kind.payload_extensions();
        let code = [".aex", ".8bf", ".jsx", ".jsxbin", ".ffx", ".exe", ".msi", ".zxp"];
        let other: Vec<&String> = inner
            .iter()
            .filter(|n| {
                let l = n.to_lowercase();
                code.iter().any(|e| l.ends_with(e)) && !ours.iter().any(|e| l.ends_with(e)) && !build_info::is_forbidden_executable(n)
            })
            .collect();
        if !other.is_empty() && t.kind != eh_shared::install_recipe::TargetKind::CepExtension {
            let sample: Vec<&str> = other.iter().take(3).map(|s| s.rsplit('/').next().unwrap_or(s)).collect();
            review.push(format!(
                "При копировании в {} переносятся только файлы {}; в архиве есть и другие ({}{}) — проверьте способ установки.",
                t.kind.title(),
                ours.join(", "),
                sample.join(", "),
                if other.len() > 3 { format!(" и ещё {}", other.len() - 3) } else { String::new() }
            ));
        }
    }
    let product = profile.map(|p| p.title.to_string()).or(raw_product);
    if product.is_none() {
        review.push("Название продукта не найдено ни в тексте поста, ни в именах файлов.".into());
    }
    let version = unit.variant.clone().or_else(|| recipe.build.version.clone());
    let developer = match profile.map(|p| p.developer).filter(|d| !d.is_empty()) {
        Some(d) => Some(d.to_string()),
        None => {
            let by = unit.files.iter().find_map(|f| developer_from_file(&f.name));
            if let Some(d) = &by {
                review.push(format!("Разработчик «{d}» взят из имени файла — проверьте."));
            } else {
                review.push("Разработчик не указан в посте — заполните, если известен.".into());
            }
            by
        }
    };
    if profile.is_none() {
        review.push("Продукта нет в справочнике: описание составлено по тексту поста — проверьте и дополните.".into());
    }
    // Многотомный набор, в котором часть томов ещё не видна
    if missing_parts {
        review.push("Архив неполный: не все тома загружены в канал.".into());
    }
    if !p.archives.is_empty() && summary.is_none() && !missing_parts {
        review.push("Состав архива прочитать не удалось: путь к установщику определится при установке.".into());
    }

    // ---------- сведения EXE и иконка
    let pe_target = match recipe.recipe.installer.as_deref() {
        Some(path) if !path.contains('/') && unit.files.iter().any(|f| f.name.eq_ignore_ascii_case(path)) => {
            unit.files.iter().find(|f| f.name.eq_ignore_ascii_case(path)).cloned().map(PeTarget::Post)
        }
        Some(path) => entries_for_pe
            .iter()
            .find(|(_, e)| e.name.eq_ignore_ascii_case(path))
            .map(|(vols, e)| PeTarget::Inner { volumes: vols.clone(), entry_name: e.name.clone(), segments: e.segments.clone(), size: e.size }),
        None => recipe.recipe.portable_exe.as_deref().and_then(|exe| unit.files.iter().find(|f| f.name.eq_ignore_ascii_case(exe)).cloned().map(PeTarget::Post)),
    };
    let mut installer_meta = None;
    let mut icon = None;
    if let Some(target) = pe_target {
        let (posts2, files2, rt2) = (posts.clone(), unit.files.clone(), rt.clone());
        if let Ok(Some((meta, ico))) = tokio::task::spawn_blocking(move || read_pe(posts2, files2, rt2, target)).await {
            installer_meta = Some(meta);
            icon = ico;
        }
    } else if recipe.recipe.installer.as_deref().is_some_and(|i| i.contains('/')) {
        review.push("Установщик внутри архива сжат: сведения о нём (автор сборки, подпись) прочитаются только после распаковки на ПК.".into());
    }

    Analysis {
        product,
        version,
        kind,
        application,
        application_guessed,
        developer,
        profile,
        archive: summary,
        inner,
        installer_meta,
        icon,
        recipe,
        problems,
        review,
        missing_parts,
        encrypted,
        unsafe_paths,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn description_lines_drop_service_text() {
        let text = "Unmult — это плагин, который удаляет чёрный фон с видео или картинки.\n\nУстановка (AE): C:\\Program Files\\Adobe\\Adobe After Effects <версия>\\Support Files\\Plug-ins\\\n\n#unmult\n- применяем activation service unlocker от team v.r.\nВ открывшемся окне укажите данный файл в качестве лицензии\nрепак от team v.r.\nПереслано";
        let lines = description_lines(text);
        assert_eq!(lines, vec!["Unmult — это плагин, который удаляет чёрный фон с видео или картинки.".to_string()]);
    }

    #[test]
    fn helpers() {
        assert_eq!(developer_from_file("Fast Layers by Payynuz.jsx").as_deref(), Some("Payynuz"));
        assert_eq!(developer_from_file("Photoshop RePack by m0nkrus.exe"), None, "автор репака — не разработчик");
        assert_eq!(kind_from("uwu2x — это скрипт", &["uwu2x.rar"], &[]), Some("Script"));
        assert_eq!(kind_from("", &["RSMB.rar"], &["RSMB/RSMB.aex"]), Some("Plugin"));
        assert_eq!(application_from("кодек для (Afrer Effects)"), Some("After Effects"));
        assert!(unsafe_path("../evil.exe") && unsafe_path("C:/x") && unsafe_path("/etc/x") && !unsafe_path("App/setup.exe"));
    }
}
