//! Нужная программа для ресурса: плагину After Effects нужен After Effects, и проверять
//! это надо до скачивания, а не после. Один механизм для всех редакторов: описание
//! редактора — строка таблицы `EDITORS` (как его искать и как читать его версии), требование —
//! из полей карточки («Приложение», «Поддерживаемые версии») или версии («Нужная программа»).
//!
//! Где ищется редактор (без обхода дисков):
//! - «Установленные приложения» (64/32-битный реестр, машина и пользователь): название,
//!   версия, папка установки и главный EXE из значка;
//! - App Paths реестра — программа, поставленная в свою папку;
//! - стандартные папки Program Files (обеих разрядностей) и программ пользователя.
//! Главный EXE проверяется на диске; запись без EXE не считается установкой, если папка
//! известна. Результаты реестра кэшируются на 10 секунд (`RealSystem`), перед проверкой
//! установки кэш сбрасывается — только что поставленный редактор виден сразу.

use crate::tf;
use std::path::{Path, PathBuf};

use crate::install::detector::{parse_version, SystemProbe};
use crate::model::{Resource, ResourcePackage, ResourceType};

/// Как найти редактор и как понимать его версии.
#[derive(Debug)]
pub struct EditorSpec {
    /// Значение поля «Приложение» карточки: «After Effects»
    pub name: &'static str,
    /// Полное название: «Adobe After Effects»
    pub title: &'static str,
    /// Начало названия в «Установленных приложениях»
    pub uninstall_prefix: &'static str,
    /// Главный EXE и путь к нему от папки установки
    pub exe: &'static str,
    pub exe_in_root: &'static str,
    /// Папки установки в Program Files: (подпапка, начало имени папки)
    pub folders: &'static [(&'static str, &'static str)],
    /// Год выпуска ↔ старший номер версии (у Adobe «2020» — это 17.x)
    pub years: &'static [(i64, i64)],
}

pub const EDITORS: &[EditorSpec] = &[
    EditorSpec {
        name: "After Effects",
        title: "Adobe After Effects",
        uninstall_prefix: "Adobe After Effects",
        exe: "AfterFX.exe",
        exe_in_root: "Support Files\\AfterFX.exe",
        folders: &[("Adobe", "Adobe After Effects")],
        years: &[(2019, 16), (2020, 17), (2021, 18), (2022, 22), (2023, 23), (2024, 24), (2025, 25), (2026, 26), (2027, 27)],
    },
    EditorSpec {
        name: "Photoshop",
        title: "Adobe Photoshop",
        uninstall_prefix: "Adobe Photoshop",
        exe: "Photoshop.exe",
        exe_in_root: "Photoshop.exe",
        folders: &[("Adobe", "Adobe Photoshop")],
        years: &[(2019, 20), (2020, 21), (2021, 22), (2022, 23), (2023, 24), (2024, 25), (2025, 26), (2026, 27), (2027, 28)],
    },
    EditorSpec {
        name: "Premiere Pro",
        title: "Adobe Premiere Pro",
        uninstall_prefix: "Adobe Premiere Pro",
        exe: "Adobe Premiere Pro.exe",
        exe_in_root: "Adobe Premiere Pro.exe",
        folders: &[("Adobe", "Adobe Premiere Pro")],
        years: &[(2019, 13), (2020, 14), (2021, 15), (2022, 22), (2023, 23), (2024, 24), (2025, 25), (2026, 26), (2027, 27)],
    },
    EditorSpec {
        name: "Illustrator",
        title: "Adobe Illustrator",
        uninstall_prefix: "Adobe Illustrator",
        exe: "Illustrator.exe",
        exe_in_root: "Support Files\\Contents\\Windows\\Illustrator.exe",
        folders: &[("Adobe", "Adobe Illustrator")],
        years: &[(2019, 23), (2020, 24), (2021, 25), (2022, 26), (2023, 27), (2024, 28), (2025, 29), (2026, 30)],
    },
    EditorSpec {
        name: "DaVinci Resolve",
        title: "DaVinci Resolve",
        uninstall_prefix: "DaVinci Resolve",
        exe: "Resolve.exe",
        exe_in_root: "Resolve.exe",
        folders: &[("Blackmagic Design", "DaVinci Resolve")],
        years: &[],
    },
    EditorSpec {
        name: "Blender",
        title: "Blender",
        uninstall_prefix: "Blender",
        exe: "blender.exe",
        exe_in_root: "blender.exe",
        folders: &[("Blender Foundation", "Blender")],
        years: &[],
    },
    EditorSpec {
        name: "Cinema 4D",
        title: "Maxon Cinema 4D",
        uninstall_prefix: "Maxon Cinema 4D",
        exe: "Cinema 4D.exe",
        exe_in_root: "Cinema 4D.exe",
        folders: &[("", "Maxon Cinema 4D"), ("Maxon", "Maxon Cinema 4D")],
        years: &[],
    },
];

/// Слова, по которым запись — не сам редактор: «Adobe After Effects 2024 Plug-ins»,
/// «DaVinci Resolve Panels», «Blender Launcher».
const NOT_EDITOR: &[&str] = &["plug-in", "plugin", "panels", "codec", "launcher", "runtime", "helper", "redistributable", "uninstall", "sdk", "speed editor"];

pub fn editor(name: &str) -> Option<&'static EditorSpec> {
    let n = name.trim();
    EDITORS.iter().find(|e| e.name.eq_ignore_ascii_case(n) || e.title.eq_ignore_ascii_case(n))
}

/// Найденная установка редактора.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EditorInstall {
    /// Как показать версию: «2024», «19.1»
    pub label: Option<String>,
    /// Год выпуска (Adobe, Cinema 4D), если известен
    pub year: Option<i64>,
    /// Номер версии из реестра или EXE
    pub number: Option<[i64; 4]>,
    /// Папка установки (для плагинов — куда копировать)
    pub root: Option<PathBuf>,
    pub exe: Option<PathBuf>,
    /// Откуда известно: реестр, App Paths, папка
    pub source: &'static str,
}

impl EditorInstall {
    pub fn known_version(&self) -> bool {
        self.year.is_some() || self.number.is_some()
    }
}

fn year_of(spec: &EditorSpec, number: Option<[i64; 4]>) -> Option<i64> {
    let major = number?[0];
    if major >= 1990 {
        return Some(major);
    }
    spec.years.iter().find(|(_, m)| *m == major).map(|(y, _)| *y)
}

/// Версия из хвоста названия: «Adobe After Effects 2024» → 2024, «Blender 4.2» → 4.2,
/// «Adobe Photoshop CC 2019» → 2019.
fn tail_version(spec: &EditorSpec, rest: &str) -> (Option<i64>, Option<[i64; 4]>) {
    let token = rest.split_whitespace().find(|t| t.chars().next().is_some_and(|c| c.is_ascii_digit()));
    let Some(t) = token else { return (None, None) };
    let number = parse_version(Some(t));
    match number {
        Some(n) if n[0] >= 1990 && n[0] < 2100 => (Some(n[0]), None),
        Some(n) => (year_of(spec, Some(n)), Some(n)),
        None => (None, None),
    }
}

fn label(year: Option<i64>, number: Option<[i64; 4]>) -> Option<String> {
    if let Some(y) = year {
        return Some(y.to_string());
    }
    let n = number?;
    let parts: Vec<String> = n.iter().take_while(|v| **v >= 0).take(2).map(|v| v.to_string()).collect();
    Some(parts.join("."))
}

fn is_editor_entry(spec: &EditorSpec, name: &str) -> Option<String> {
    let lower = name.to_lowercase();
    let prefix = spec.uninstall_prefix.to_lowercase();
    let rest = lower.strip_prefix(&prefix)?;
    // Целое слово: «Blender» не «Blenderbot»
    if rest.chars().next().is_some_and(|c| c.is_alphanumeric()) {
        return None;
    }
    if NOT_EDITOR.iter().any(|w| rest.contains(w)) {
        return None;
    }
    Some(rest.trim().to_string())
}

/// Все найденные установки редактора, без повторов, от новой к старой.
pub fn find_installs(app: &str, probe: &(impl SystemProbe + ?Sized)) -> Vec<EditorInstall> {
    let Some(spec) = editor(app) else { return vec![] };
    let mut out: Vec<EditorInstall> = vec![];
    let root_of = |exe: &Path| -> Option<PathBuf> {
        let mut root = exe.to_path_buf();
        for _ in spec.exe_in_root.split('\\') {
            root = root.parent()?.to_path_buf();
        }
        Some(root)
    };
    let push = |i: EditorInstall, out: &mut Vec<EditorInstall>| {
        // Та же установка из разных источников: по папке, иначе по версии
        let same = out.iter_mut().find(|o| match (&o.root, &i.root) {
            (Some(a), Some(b)) => a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy()),
            _ => o.label.is_some() && o.label == i.label,
        });
        match same {
            Some(o) => {
                // Дополняем недостающее: папку из App Paths, номер из реестра
                if o.root.is_none() {
                    o.root = i.root.clone();
                    o.exe = i.exe.clone();
                }
                if o.number.is_none() {
                    o.number = i.number;
                }
                if o.year.is_none() {
                    o.year = i.year;
                }
                if o.label.is_none() {
                    o.label = i.label.clone();
                }
            }
            None => out.push(i),
        }
    };

    // 1. «Установленные приложения»
    for e in probe.uninstall_details() {
        let Some(rest) = is_editor_entry(spec, &e.name) else { continue };
        let (mut year, mut number) = tail_version(spec, &rest);
        let reg_number = parse_version(e.version.as_deref());
        if reg_number.is_some() {
            number = reg_number;
            year = year.or_else(|| year_of(spec, reg_number));
        }
        // Папка: из записи, иначе из главного EXE значка
        let exe = e
            .location
            .as_ref()
            .map(|l| l.join(spec.exe_in_root))
            .filter(|p| probe.file_exists(p))
            .or_else(|| e.icon_exe.clone().filter(|p| probe.file_exists(p) && p.file_name().is_some_and(|f| f.to_string_lossy().eq_ignore_ascii_case(spec.exe))));
        let root = exe.as_deref().and_then(root_of);
        // Папка указана, а EXE в ней нет — остаток удалённой программы
        if e.location.is_some() && exe.is_none() && e.icon_exe.is_none() {
            if let Some(l) = &e.location {
                if !probe.file_exists(&l.join(spec.exe_in_root)) && probe.subdirs(l).is_empty() {
                    continue;
                }
            }
        }
        push(EditorInstall { label: label(year, number), year, number, root, exe, source: "реестр" }, &mut out);
    }

    // 2. App Paths: редактор в своей папке
    for exe in probe.app_paths(spec.exe) {
        if !probe.file_exists(&exe) {
            continue;
        }
        let Some(root) = root_of(&exe) else { continue };
        let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let (mut year, mut number) = is_editor_entry(spec, &name).map(|r| tail_version(spec, &r)).unwrap_or((None, None));
        if year.is_none() && number.is_none() {
            number = probe.file_version(&exe).and_then(|v| parse_version(Some(&v)));
            year = year_of(spec, number);
        }
        push(EditorInstall { label: label(year, number), year, number, root: Some(root), exe: Some(exe), source: "App Paths" }, &mut out);
    }

    // 3. Стандартные папки: Program Files\Adobe\Adobe After Effects 2024\Support Files\AfterFX.exe
    for base in probe.program_roots() {
        for (sub, prefix) in spec.folders {
            let parent = if sub.is_empty() { base.clone() } else { base.join(sub) };
            for dir in probe.subdirs(&parent) {
                let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                if !name.to_lowercase().starts_with(&prefix.to_lowercase()) {
                    continue;
                }
                let exe = dir.join(spec.exe_in_root);
                if !probe.file_exists(&exe) {
                    continue;
                }
                let rest = &name[prefix.len()..];
                let (mut year, mut number) = tail_version(spec, rest);
                if year.is_none() && number.is_none() {
                    number = probe.file_version(&exe).and_then(|v| parse_version(Some(&v)));
                    year = year_of(spec, number);
                }
                push(EditorInstall { label: label(year, number), year, number, root: Some(dir), exe: Some(exe), source: "папка" }, &mut out);
            }
        }
    }
    out.sort_by(|a, b| sort_value(b).cmp(&sort_value(a)));
    out
}

fn sort_value(i: &EditorInstall) -> (i64, [i64; 4]) {
    (i.year.unwrap_or(-1), i.number.unwrap_or([-1; 4]))
}

// ------------------------------------------------------------------ версии

/// Допустимые версии: список отрезков (включительно, по точности границы). Пусто — любые.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct VersionRange {
    pub parts: Vec<(Option<Vec<i64>>, Option<Vec<i64>>)>,
}

fn numbers(s: &str) -> Option<Vec<i64>> {
    let t: String = s.trim().chars().skip_while(|c| !c.is_ascii_digit()).take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    let v: Vec<i64> = t.trim_matches('.').split('.').filter_map(|p| p.parse().ok()).collect();
    (!v.is_empty()).then_some(v)
}

impl VersionRange {
    /// «2022–2025», «2022-2025», «2024, 2025», «2022+», «от 2022», «до 2025», «4.0–4.2».
    pub fn parse(items: &[String]) -> VersionRange {
        let mut parts = vec![];
        for item in items.iter().flat_map(|i| i.split([',', ';'])) {
            let s = item.trim().to_lowercase();
            if s.is_empty() {
                continue;
            }
            let dash = s.find(['–', '—']).map(|i| (i, s[i..].chars().next().unwrap().len_utf8())).or_else(|| {
                // Дефис между числами, а не в «CC-2019»
                s.char_indices().skip(1).find(|(i, c)| *c == '-' && s[..*i].trim_end().ends_with(|ch: char| ch.is_ascii_digit())).map(|(i, _)| (i, 1))
            });
            if let Some((i, w)) = dash {
                parts.push((numbers(&s[..i]), numbers(&s[i + w..])));
            } else if s.ends_with('+') || s.starts_with("от ") || s.starts_with(">=") || s.starts_with("from ") {
                parts.push((numbers(&s), None));
            } else if s.starts_with("до ") || s.starts_with("<=") || s.starts_with("up to ") {
                parts.push((None, numbers(&s)));
            } else if let Some(n) = numbers(&s) {
                parts.push((Some(n.clone()), Some(n)));
            }
        }
        parts.retain(|(a, b)| a.is_some() || b.is_some());
        VersionRange { parts }
    }

    pub fn is_any(&self) -> bool {
        self.parts.is_empty()
    }

    /// Годы (2022) сравниваются с годом установки, номера (4.2) — с её номером.
    pub fn accepts(&self, install: &EditorInstall) -> Option<bool> {
        if self.is_any() {
            return Some(true);
        }
        let mut known = false;
        for (lo, hi) in &self.parts {
            let bound = lo.as_ref().or(hi.as_ref()).unwrap();
            let value: Option<Vec<i64>> = if bound[0] >= 1990 {
                install.year.map(|y| vec![y])
            } else {
                install.number.map(|n| n.iter().map(|v| (*v).max(0)).collect())
            };
            let Some(v) = value else { continue };
            known = true;
            let cmp = |b: &Vec<i64>| {
                let n = b.len().min(v.len());
                v[..n].cmp(&b[..n])
            };
            let ok_lo = lo.as_ref().is_none_or(|b| cmp(b) != std::cmp::Ordering::Less);
            let ok_hi = hi.as_ref().is_none_or(|b| cmp(b) != std::cmp::Ordering::Greater);
            if ok_lo && ok_hi {
                return Some(true);
            }
        }
        known.then_some(false)
    }

    /// Для пользователя: «2022–2025», «2024, 2025», «2022 и новее».
    pub fn text(&self) -> String {
        let n = |v: &Vec<i64>| v.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(".");
        self.parts
            .iter()
            .map(|(lo, hi)| match (lo, hi) {
                (Some(a), Some(b)) if a == b => n(a),
                (Some(a), Some(b)) => format!("{}–{}", n(a), n(b)),
                (Some(a), None) => tf!("{} и новее", "{} and newer", n(a)),
                (None, Some(b)) => tf!("до {}", "up to {}", n(b)),
                (None, None) => String::new(),
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

// ------------------------------------------------------------------ требование и проверка

/// Ресурсу нужна программа.
#[derive(Debug, Clone, PartialEq)]
pub struct Requirement {
    pub app: &'static str,
    pub title: &'static str,
    pub versions: VersionRange,
}

/// Значение «Нужная программа» у версии: не указана — как у карточки, «none» — не нужна.
pub const HOST_NONE: &str = "none";

/// Требование ресурса (версии). Программы (тип Program) самостоятельны — им редактор не нужен.
/// Плагину, скрипту и расширению нужна программа из «Приложения» карточки; у версии своя
/// «Нужная программа» главнее (Sapphire OFX не требует After Effects, Sapphire PS — Photoshop).
pub fn requirement_for(resource: &Resource, package: Option<&ResourcePackage>) -> Option<Requirement> {
    let host = package.and_then(|p| p.host.as_deref()).map(str::trim).filter(|h| !h.is_empty());
    let card_app = resource.application.trim();
    let app = match host {
        Some(h) if h.eq_ignore_ascii_case(HOST_NONE) => return None,
        Some(h) => editor(h)?,
        None => {
            if !matches!(resource.resource_type(), ResourceType::Plugin | ResourceType::Script | ResourceType::Extension) {
                return None;
            }
            editor(card_app)?
        }
    };
    // Версии: из версии ресурса (папка редактора для копирования), иначе из карточки —
    // только если они про ту же программу
    let from_target = package.and_then(|p| p.target.as_ref()).map(|t| t.versions.clone()).filter(|v| !v.is_empty());
    let versions = match from_target {
        Some(v) => VersionRange::parse(&v),
        None if app.name.eq_ignore_ascii_case(card_app) => VersionRange::parse(&resource.supported_versions),
        None => VersionRange::default(),
    };
    Some(Requirement { app: app.name, title: app.title, versions })
}

#[derive(Debug, Clone, PartialEq)]
pub enum Check {
    /// Программа не нужна
    NotRequired,
    /// Подходящая установка найдена
    Ready(EditorInstall),
    /// Программы нет
    Missing,
    /// Есть только версии вне допустимых
    Incompatible(Vec<EditorInstall>),
    /// Программа есть, но её версию определить не удалось, а ограничение версий задано
    Unverified(Vec<EditorInstall>),
}

/// Проверка требования по найденным установкам (чистая функция: тесты без реестра).
pub fn check(requirement: Option<&Requirement>, installs: &[EditorInstall]) -> Check {
    let Some(req) = requirement else { return Check::NotRequired };
    if installs.is_empty() {
        return Check::Missing;
    }
    // Подходящая — самая новая из допустимых
    if let Some(ok) = installs.iter().find(|i| req.versions.accepts(i) == Some(true)) {
        return Check::Ready(ok.clone());
    }
    let unknown: Vec<EditorInstall> = installs.iter().filter(|i| req.versions.accepts(i).is_none()).cloned().collect();
    if !unknown.is_empty() {
        return Check::Unverified(installs.to_vec());
    }
    Check::Incompatible(installs.to_vec())
}

/// Проверка ресурса на этой системе.
pub fn check_resource(resource: &Resource, probe: &(impl SystemProbe + ?Sized)) -> (Option<Requirement>, Check) {
    eh_shared::diagnostics::info("requirements", &format!("Проверка зависимостей: {}", resource.title));
    let req = requirement_for(resource, resource.package.as_ref());
    let installs = req.as_ref().map(|r| find_installs(r.app, probe)).unwrap_or_default();
    let result = check(req.as_ref(), &installs);
    (req, result)
}

/// Подпись версии установки: «After Effects 2020», «Blender 4.2», «After Effects (версия не определена)».
pub fn install_text(app: &str, install: &EditorInstall) -> String {
    match &install.label {
        Some(l) => format!("{app} {l}"),
        None => tf!("{app} (версия не определена)", "{app} (version unknown)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::registry::UninstallEntry;
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// Подменённая система: записи реестра, App Paths, файлы и папки — без настоящих программ.
    #[derive(Default)]
    struct Sys {
        entries: Mutex<Vec<UninstallEntry>>,
        app_paths: Vec<(String, PathBuf)>,
        files: Vec<(PathBuf, Option<String>)>,
        roots: Vec<PathBuf>,
        dirs: HashMap<PathBuf, Vec<PathBuf>>,
    }

    impl SystemProbe for Sys {
        fn uninstall_entries(&self) -> Vec<(String, Option<String>)> {
            self.entries.lock().unwrap().iter().map(|e| (e.name.clone(), e.version.clone())).collect()
        }
        fn uninstall_details(&self) -> Vec<UninstallEntry> {
            self.entries.lock().unwrap().clone()
        }
        fn program_folders(&self) -> Vec<(String, PathBuf)> {
            vec![]
        }
        fn folder_has_exe(&self, _: &Path) -> bool {
            false
        }
        fn registry_exists(&self, _: &str, _: Option<&str>) -> bool {
            false
        }
        fn file_exists(&self, p: &Path) -> bool {
            self.files.iter().any(|(f, _)| f == p)
        }
        fn file_version(&self, p: &Path) -> Option<String> {
            self.files.iter().find(|(f, _)| f == p).and_then(|(_, v)| v.clone())
        }
        fn expand(&self, p: &str) -> Vec<PathBuf> {
            vec![PathBuf::from(p)]
        }
        fn app_paths(&self, exe: &str) -> Vec<PathBuf> {
            self.app_paths.iter().filter(|(e, _)| e.eq_ignore_ascii_case(exe)).map(|(_, p)| p.clone()).collect()
        }
        fn program_roots(&self) -> Vec<PathBuf> {
            self.roots.clone()
        }
        fn subdirs(&self, dir: &Path) -> Vec<PathBuf> {
            self.dirs.get(dir).cloned().unwrap_or_default()
        }
    }

    fn entry(name: &str, version: Option<&str>) -> UninstallEntry {
        UninstallEntry { name: name.into(), version: version.map(Into::into), ..Default::default() }
    }

    fn plugin(app: &str, versions: &[&str]) -> Resource {
        Resource {
            id: "p".into(),
            title: "Deep Glow".into(),
            compat_type: ResourceType::Plugin,
            kind: Some(ResourceType::Plugin),
            application: app.into(),
            supported_versions: versions.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn missing_editor_blocks_plugin() {
        let sys = Sys { entries: Mutex::new(vec![entry("Blender", Some("4.2.0"))]), ..Default::default() };
        let (req, result) = check_resource(&plugin("After Effects", &[]), &sys);
        assert_eq!(req.unwrap().app, "After Effects");
        assert_eq!(result, Check::Missing, "After Effects нет — установка не начинается");
    }

    #[test]
    fn installed_editor_passes_and_year_is_read_from_major_version() {
        let sys = Sys { entries: Mutex::new(vec![entry("Adobe After Effects 2024", Some("24.1.0.78"))]), ..Default::default() };
        match check_resource(&plugin("After Effects", &["2022–2025"]), &sys).1 {
            Check::Ready(i) => assert_eq!((i.year, i.label.as_deref()), (Some(2024), Some("2024"))),
            other => panic!("{other:?}"),
        }
        // Название без года, версия отдельным полем: 17.x — это 2020
        let sys = Sys { entries: Mutex::new(vec![entry("Adobe After Effects", Some("17.7.0"))]), ..Default::default() };
        assert_eq!(find_installs("After Effects", &sys)[0].year, Some(2020));
    }

    #[test]
    fn incompatible_version_is_reported_not_installed() {
        let sys = Sys { entries: Mutex::new(vec![entry("Adobe After Effects 2020", Some("17.0.1"))]), ..Default::default() };
        let r = plugin("After Effects", &["2022-2025"]);
        let req = requirement_for(&r, None).unwrap();
        assert_eq!(req.versions.text(), "2022–2025");
        match check_resource(&r, &sys).1 {
            Check::Incompatible(found) => assert_eq!(install_text("After Effects", &found[0]), "After Effects 2020"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn several_versions_pick_the_newest_suitable() {
        let sys = Sys {
            entries: Mutex::new(vec![
                entry("Adobe After Effects 2020", Some("17.7")),
                entry("Adobe After Effects 2026", Some("26.0")),
                entry("Adobe After Effects 2023", Some("23.6")),
            ]),
            ..Default::default()
        };
        match check_resource(&plugin("After Effects", &["2022–2025"]), &sys).1 {
            Check::Ready(i) => assert_eq!(i.year, Some(2023), "2026 вне списка, 2020 — тоже"),
            other => panic!("{other:?}"),
        }
        assert_eq!(find_installs("After Effects", &sys).iter().map(|i| i.year.unwrap()).collect::<Vec<_>>(), [2026, 2023, 2020]);
    }

    #[test]
    fn custom_folder_is_found_by_registry_location_and_app_paths() {
        // Папка установки из реестра — на диске D:
        let root = PathBuf::from("D:\\Editors\\AE");
        let sys = Sys {
            entries: Mutex::new(vec![UninstallEntry {
                name: "Adobe After Effects 2024".into(),
                version: Some("24.0".into()),
                location: Some(root.clone()),
                ..Default::default()
            }]),
            files: vec![(root.join("Support Files\\AfterFX.exe"), None)],
            ..Default::default()
        };
        let found = find_installs("After Effects", &sys);
        assert_eq!(found[0].root.as_deref(), Some(root.as_path()));
        // Только App Paths: программа в своей папке, версия — из EXE
        let exe = PathBuf::from("E:\\Blender Stuff\\blender.exe");
        let sys = Sys { app_paths: vec![("blender.exe".into(), exe.clone())], files: vec![(exe.clone(), Some("4.2.3.0".into()))], ..Default::default() };
        let found = find_installs("Blender", &sys);
        assert_eq!((found[0].label.as_deref(), found[0].exe.as_deref()), (Some("4.2"), Some(exe.as_path())));
        let r = plugin("Blender", &["4.0–4.2"]);
        assert!(matches!(check_resource(&r, &sys).1, Check::Ready(_)), "4.2.3 входит в 4.0–4.2");
        // Стандартная папка Program Files
        let pf = PathBuf::from("C:\\Program Files");
        let dir = pf.join("Blackmagic Design").join("DaVinci Resolve");
        let sys = Sys {
            roots: vec![pf.clone()],
            dirs: HashMap::from([(pf.join("Blackmagic Design"), vec![dir.clone()])]),
            files: vec![(dir.join("Resolve.exe"), Some("19.1.3.7".into()))],
            ..Default::default()
        };
        assert_eq!(find_installs("DaVinci Resolve", &sys)[0].label.as_deref(), Some("19.1"));
    }

    #[test]
    fn unknown_version_is_unverified_only_when_versions_are_limited() {
        let sys = Sys { entries: Mutex::new(vec![entry("Adobe After Effects", None)]), ..Default::default() };
        assert!(matches!(check_resource(&plugin("After Effects", &[]), &sys).1, Check::Ready(_)), "без ограничений — есть программа, и ладно");
        assert!(matches!(check_resource(&plugin("After Effects", &["2022–2025"]), &sys).1, Check::Unverified(_)), "ограничение есть, версия неизвестна");
    }

    #[test]
    fn recheck_after_installing_editor_sees_it() {
        let sys = Sys::default();
        let r = plugin("Photoshop", &[]);
        assert_eq!(check_resource(&r, &sys).1, Check::Missing);
        sys.entries.lock().unwrap().push(entry("Adobe Photoshop 2025", Some("26.0")));
        assert!(matches!(check_resource(&r, &sys).1, Check::Ready(_)), "повторная проверка видит новый редактор");
    }

    #[test]
    fn programs_need_nothing_and_package_host_overrides_card() {
        let sys = Sys::default();
        let mut program = plugin("After Effects", &[]);
        program.kind = Some(ResourceType::Program);
        assert_eq!(check_resource(&program, &sys).1, Check::NotRequired, "обычная программа ставится как раньше");
        // Sapphire: карточка для After Effects, версия OFX ничего не требует, версия PS — Photoshop
        let card = plugin("After Effects", &["2022–2025"]);
        let ofx = ResourcePackage { host: Some("none".into()), ..Default::default() };
        assert_eq!(requirement_for(&card, Some(&ofx)), None);
        let ps = ResourcePackage { host: Some("Photoshop".into()), ..Default::default() };
        let req = requirement_for(&card, Some(&ps)).unwrap();
        assert_eq!((req.app, req.versions.is_any()), ("Photoshop", true), "версии карточки — про After Effects, не про Photoshop");
        // Неизвестный редактор — без выдуманного требования
        assert_eq!(requirement_for(&plugin("Nuke", &[]), None), None);
    }

    #[test]
    fn not_editor_entries_and_ranges() {
        let sys = Sys {
            entries: Mutex::new(vec![
                entry("Adobe After Effects 2024 Plug-ins", Some("1.0")),
                entry("DaVinci Resolve Panels", Some("2.0")),
                entry("Blenderbot", Some("1.0")),
            ]),
            ..Default::default()
        };
        assert!(find_installs("After Effects", &sys).is_empty());
        assert!(find_installs("DaVinci Resolve", &sys).is_empty());
        assert!(find_installs("Blender", &sys).is_empty());
        let r = VersionRange::parse(&["2022+".into()]);
        let y = |year| EditorInstall { year: Some(year), ..Default::default() };
        assert_eq!((r.accepts(&y(2021)), r.accepts(&y(2026))), (Some(false), Some(true)));
        assert_eq!(VersionRange::parse(&["до 2024".into()]).accepts(&y(2025)), Some(false));
        assert_eq!(VersionRange::parse(&["2024, 2025".into()]).text(), "2024, 2025");
        assert_eq!(VersionRange::parse(&["CC 2019".into()]).accepts(&y(2019)), Some(true));
    }
}
