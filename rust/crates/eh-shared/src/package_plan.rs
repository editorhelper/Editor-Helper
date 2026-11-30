//! Разбор файлов поста Telegram. Несколько .rar в посте — не всегда один архив: это
//! может быть многотомный набор (Program.part1.rar … partN.rar или старая схема
//! Program.rar + .r00, .r01…), несколько независимых архивов или их смесь. Части
//! группируются по базовому имени, а пропуски находятся до скачивания. Количество
//! частей не ограничено. Логика повторяет `Shared/PackagePlan.cs`.

use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum PackageScenario {
    /// Нет файлов или ни одного подходящего.
    Unsupported,
    /// Один установщик .exe/.msi: скачать и запустить.
    SingleInstaller,
    /// Один обычный архив .rar/.zip/.7z: распаковать, найти установщик.
    SingleArchive,
    /// Многотомный RAR: распаковка через первый том.
    MultiVolume,
    /// Несколько независимых архивов: каждый в свою папку.
    IndependentArchives,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ArchiveSet {
    pub base_name: String,
    pub volumes: Vec<String>,
    pub first_volume: String,
    pub is_multi_volume: bool,
    pub missing: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PackagePlan {
    pub scenario: PackageScenario,
    pub archives: Vec<ArchiveSet>,
    pub installer: Option<String>,
    pub ignored: Vec<String>,
    pub problem: Option<String>,
}

impl PackagePlan {
    pub fn is_complete(&self) -> bool {
        self.problem.is_none() && self.scenario != PackageScenario::Unsupported
    }
}

// Program.part1.rar, Program.part01.rar, Program.part001.rar
static PART_RAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(?P<base>.+)\.part(?P<n>[0-9]{1,4})\.rar$").unwrap());
// Старая схема: Program.r00, Program.r01 … (первый том — Program.rar)
static OLD_VOLUME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(?P<base>.+)\.r(?P<n>[0-9]{2,3})$").unwrap());
// 7-Zip/ZIP по частям: Program.7z.001, Program.zip.001
static SPLIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(?P<base>.+\.(?:7z|zip))\.(?P<n>[0-9]{3})$").unwrap());

const INSTALLER_EXTENSIONS: [&str; 2] = [".exe", ".msi"];
const ARCHIVE_EXTENSIONS: [&str; 3] = [".rar", ".zip", ".7z"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Part,
    Old,
    Split,
    Plain,
}

struct SetEntry {
    /// Ключ в том написании, в каком встретился впервые (как у Dictionary в C#).
    key: String,
    kind: Kind,
    parts: BTreeMap<u32, String>,
    plain: Option<String>,
}

fn ends_with_ci(name: &str, ext: &str) -> bool {
    name.len() >= ext.len() && name.is_char_boundary(name.len() - ext.len()) && name[name.len() - ext.len()..].eq_ignore_ascii_case(ext)
}

fn has_extension(name: &str, extensions: &[&str]) -> bool {
    extensions.iter().any(|e| ends_with_ci(name, e))
}

/// Имя без последнего расширения, как Path.GetFileNameWithoutExtension.
fn file_stem(name: &str) -> &str {
    let file = name.rsplit(['/', '\\']).next().unwrap_or(name);
    match file.rfind('.') {
        Some(dot) => &file[..dot],
        None => file,
    }
}

fn pad(n: u32, width: usize) -> String {
    format!("{n:0width$}")
}

/// `installer_name` — имя установщика из карточки: в режиме exe выбирает нужный файл,
/// если в посте их несколько.
pub fn plan<S: AsRef<str>>(file_names: &[S], mode: &str, installer_name: Option<&str>) -> PackagePlan {
    let mut names: Vec<String> = Vec::new();
    for n in file_names.iter().map(|n| n.as_ref()) {
        if n.trim().is_empty() || names.iter().any(|x| x.to_lowercase() == n.to_lowercase()) {
            continue;
        }
        names.push(n.to_string());
    }

    let mut sets: HashMap<String, SetEntry> = HashMap::new();
    let mut installers: Vec<String> = Vec::new();
    let mut ignored: Vec<String> = Vec::new();

    fn add(sets: &mut HashMap<String, SetEntry>, base: &str, kind: Kind, number: u32, name: &str) {
        let entry = sets.entry(base.to_uppercase()).or_insert_with(|| SetEntry { key: base.to_string(), kind, parts: BTreeMap::new(), plain: None });
        entry.parts.insert(number, name.to_string());
        entry.kind = kind;
    }

    for name in &names {
        if let Some(m) = PART_RAR.captures(name) {
            add(&mut sets, &m["base"], Kind::Part, m["n"].parse().unwrap_or(0), name);
        } else if let Some(m) = OLD_VOLUME.captures(name) {
            add(&mut sets, &m["base"], Kind::Old, m["n"].parse().unwrap_or(0), name);
        } else if let Some(m) = SPLIT.captures(name) {
            add(&mut sets, &m["base"], Kind::Split, m["n"].parse().unwrap_or(0), name);
        } else if has_extension(name, &ARCHIVE_EXTENSIONS) {
            if ends_with_ci(name, ".rar") {
                // Program.rar может оказаться первым томом старой схемы — решится, когда соберём .r00
                let key = file_stem(name);
                let entry =
                    sets.entry(key.to_uppercase()).or_insert_with(|| SetEntry { key: key.to_string(), kind: Kind::Old, parts: BTreeMap::new(), plain: None });
                entry.plain = Some(name.clone());
            } else {
                let key = format!("plain:{name}");
                sets.insert(key.to_uppercase(), SetEntry { key, kind: Kind::Plain, parts: BTreeMap::new(), plain: Some(name.clone()) });
            }
        } else if has_extension(name, &INSTALLER_EXTENSIONS) {
            installers.push(name.clone());
        } else {
            ignored.push(name.clone());
        }
    }

    let mut ordered: Vec<SetEntry> = sets.into_values().collect();
    ordered.sort_by_key(|a| a.key.to_uppercase());

    let mut archives: Vec<ArchiveSet> = Vec::new();
    for set in ordered {
        let base = if set.key.starts_with("plain:") { file_stem(set.plain.as_deref().unwrap_or("")).to_string() } else { set.key.clone() };
        let single = |file: &str| ArchiveSet {
            base_name: base.clone(),
            volumes: vec![file.to_string()],
            first_volume: file.to_string(),
            is_multi_volume: false,
            missing: vec![],
        };
        match set.kind {
            Kind::Plain => archives.push(single(set.plain.as_deref().unwrap_or(""))),
            Kind::Part => {
                // Нумерация с 1; ширина номера — по имеющимся частям (part1/part01/part001)
                let width = set.parts.values().filter_map(|v| PART_RAR.captures(v).map(|m| m["n"].len())).max().unwrap_or(1);
                let last = *set.parts.keys().max().unwrap_or(&1);
                let missing = (1..=last).filter(|n| !set.parts.contains_key(n)).map(|n| format!("{base}.part{}.rar", pad(n, width))).collect();
                let first = set.parts.get(&1).cloned().unwrap_or_else(|| format!("{base}.part{}.rar", pad(1, width)));
                archives.push(ArchiveSet {
                    base_name: base.clone(),
                    volumes: set.parts.values().cloned().collect(),
                    first_volume: first,
                    is_multi_volume: set.parts.len() > 1 || last > 1,
                    missing,
                });
                // Одноимённый Program.rar рядом с part-томами — отдельный архив, не часть набора
                if let Some(plain) = &set.plain {
                    archives.push(single(plain));
                }
            }
            Kind::Old => {
                if set.parts.is_empty() {
                    // Просто Program.rar без .r00 — обычный архив
                    archives.push(single(set.plain.as_deref().unwrap_or("")));
                    continue;
                }
                let width = set.parts.values().filter_map(|v| OLD_VOLUME.captures(v).map(|m| m["n"].len())).max().unwrap_or(2);
                let last = *set.parts.keys().max().unwrap_or(&0);
                let mut missing: Vec<String> = (0..=last).filter(|n| !set.parts.contains_key(n)).map(|n| format!("{base}.r{}", pad(n, width))).collect();
                let first = set.plain.clone().unwrap_or_else(|| format!("{base}.rar"));
                if set.plain.is_none() {
                    missing.insert(0, first.clone());
                }
                let mut volumes = Vec::new();
                if let Some(plain) = &set.plain {
                    volumes.push(plain.clone());
                }
                volumes.extend(set.parts.values().cloned());
                archives.push(ArchiveSet { base_name: base.clone(), volumes, first_volume: first, is_multi_volume: true, missing });
            }
            Kind::Split => {
                let last = *set.parts.keys().max().unwrap_or(&1);
                let missing = (1..=last).filter(|n| !set.parts.contains_key(n)).map(|n| format!("{base}.{n:03}")).collect();
                let first = set.parts.get(&1).cloned().unwrap_or_else(|| format!("{base}.001"));
                archives.push(ArchiveSet {
                    base_name: base.clone(),
                    volumes: set.parts.values().cloned().collect(),
                    first_volume: first,
                    is_multi_volume: true,
                    missing,
                });
            }
        }
    }

    let missing_all: Vec<&String> = archives.iter().flat_map(|a| a.missing.iter()).collect();
    let mut problem = if missing_all.is_empty() {
        None
    } else {
        let shown: Vec<&str> = missing_all.iter().take(5).map(|s| s.as_str()).collect();
        let rest = if missing_all.len() > 5 { format!(" и ещё {}", missing_all.len() - 5) } else { String::new() };
        Some(format!("Не хватает частей архива: {}{rest}", shown.join(", ")))
    };

    let mode = mode.trim().to_lowercase();
    let mut installer = None;
    let scenario;
    if mode == "exe" {
        // Имя из карточки сравнивается без папок и регистра: «Setup.exe» найдёт «setup.EXE»
        let wanted: Option<Vec<&String>> = installer_name.filter(|n| !n.trim().is_empty()).map(|n| {
            let n = n.replace('\\', "/");
            let last = n.split('/').next_back().unwrap_or("").trim().to_lowercase();
            installers.iter().filter(|i| i.to_lowercase() == last).collect()
        });
        if installers.len() == 1 {
            scenario = PackageScenario::SingleInstaller;
            installer = Some(installers[0].clone());
        } else if let Some(w) = wanted.filter(|w| w.len() == 1) {
            scenario = PackageScenario::SingleInstaller;
            installer = Some(w[0].clone());
        } else {
            scenario = PackageScenario::Unsupported;
            problem.get_or_insert_with(|| {
                if installers.is_empty() {
                    "В посте нет установщика .exe/.msi.".into()
                } else {
                    "В посте несколько установщиков: укажите имя нужного в поле «Имя установщика» или оставьте в посте один.".into()
                }
            });
        }
    } else if archives.is_empty() && installers.len() == 1 && mode != "rar" {
        scenario = PackageScenario::SingleInstaller;
        installer = Some(installers[0].clone());
    } else if archives.len() == 1 {
        scenario = if archives[0].is_multi_volume { PackageScenario::MultiVolume } else { PackageScenario::SingleArchive };
    } else if archives.len() > 1 {
        scenario = PackageScenario::IndependentArchives;
    } else {
        scenario = PackageScenario::Unsupported;
        problem.get_or_insert_with(|| {
            if installers.len() > 1 {
                "В посте несколько установщиков без архива: непонятно, какой запускать.".into()
            } else {
                "В посте нет установщика или архива.".into()
            }
        });
    }

    PackagePlan { scenario, archives, installer, ignored, problem }
}

/// Безопасный относительный путь внутри распакованной папки: без «..», без абсолютных
/// путей и дисков. None — путь недопустим.
pub fn normalize_relative_path(path: Option<&str>) -> Option<String> {
    let path = path?;
    if path.trim().is_empty() {
        return None;
    }
    let normalized = path.trim().replace('\\', "/");
    let parts: Vec<&str> = normalized.split('/').filter(|p| !p.is_empty()).collect();
    let start = path.trim_start();
    if parts.is_empty() || path.contains(':') || start.starts_with('/') || start.starts_with('\\') {
        return None;
    }
    if parts.iter().any(|p| *p == "." || *p == ".." || p.trim().is_empty()) {
        return None;
    }
    Some(parts.join(std::path::MAIN_SEPARATOR_STR))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(names: &[&str]) -> PackagePlan {
        plan(names, "auto", None)
    }

    #[test]
    fn single_installer_and_archive() {
        let x = p(&["Setup.exe"]);
        assert_eq!(x.scenario, PackageScenario::SingleInstaller);
        assert_eq!(x.installer.as_deref(), Some("Setup.exe"));
        assert!(x.is_complete());

        let x = p(&["AE.rar", "readme.txt"]);
        assert_eq!(x.scenario, PackageScenario::SingleArchive);
        assert_eq!(x.archives[0].first_volume, "AE.rar");
        assert_eq!(x.ignored, vec!["readme.txt"]);
        // В режиме rar одиночный exe не считается установщиком
        assert_eq!(plan(&["Setup.exe"], "rar", None).scenario, PackageScenario::Unsupported);
    }

    #[test]
    fn part_volumes_any_count_and_width() {
        let names: Vec<String> = (1..=27).rev().map(|n| format!("Adobe After Effects 2026.part{n:02}.rar")).collect();
        let x = plan(&names, "auto", None);
        assert_eq!(x.scenario, PackageScenario::MultiVolume);
        let a = &x.archives[0];
        assert_eq!(a.base_name, "Adobe After Effects 2026");
        assert_eq!(a.first_volume, "Adobe After Effects 2026.part01.rar");
        assert_eq!(a.volumes.len(), 27);
        assert_eq!(a.volumes[0], "Adobe After Effects 2026.part01.rar");
        assert!(x.is_complete());
    }

    #[test]
    fn missing_parts_are_reported_before_download() {
        let x = p(&["Two.part1.rar", "Two.part3.rar"]);
        assert_eq!(x.problem.as_deref(), Some("Не хватает частей архива: Two.part2.rar"));
        assert!(!x.is_complete());
        let x = p(&["Big.part02.rar"]);
        assert_eq!(x.archives[0].first_volume, "Big.part01.rar");
        assert!(x.archives[0].is_multi_volume);
        let many: Vec<String> = [1, 9].iter().map(|n| format!("M.part{n}.rar")).collect();
        let x = plan(&many, "auto", None);
        assert_eq!(x.problem.as_deref(), Some("Не хватает частей архива: M.part2.rar, M.part3.rar, M.part4.rar, M.part5.rar, M.part6.rar и ещё 2"));
    }

    #[test]
    fn old_scheme_volumes() {
        let x = p(&["Legacy.r01", "Legacy.rar", "Legacy.r00"]);
        assert_eq!(x.scenario, PackageScenario::MultiVolume);
        assert_eq!(x.archives[0].volumes, vec!["Legacy.rar", "Legacy.r00", "Legacy.r01"]);
        assert_eq!(x.archives[0].first_volume, "Legacy.rar");
        let x = p(&["Legacy.r00", "Legacy.r02"]);
        assert_eq!(x.archives[0].missing, vec!["Legacy.rar", "Legacy.r01"]);
    }

    #[test]
    fn split_and_independent_archives() {
        let x = p(&["Pack.7z.002", "Pack.7z.001"]);
        assert_eq!(x.scenario, PackageScenario::MultiVolume);
        assert_eq!(x.archives[0].first_volume, "Pack.7z.001");
        let x = p(&["B.zip", "A.part1.rar", "A.part2.rar", "A.rar"]);
        assert_eq!(x.scenario, PackageScenario::IndependentArchives);
        // A (part) + отдельный A.rar + B.zip; порядок по ключу без регистра
        let firsts: Vec<&str> = x.archives.iter().map(|a| a.first_volume.as_str()).collect();
        assert_eq!(firsts, vec!["A.part1.rar", "A.rar", "B.zip"]);
        assert_eq!(x.archives[2].base_name, "B");
    }

    #[test]
    fn exe_mode_picks_named_installer() {
        let names = ["Setup.exe", "Crack.exe"];
        let x = plan(&names, "exe", Some("folder\\SETUP.exe"));
        assert_eq!(x.installer.as_deref(), Some("Setup.exe"));
        let x = plan(&names, "exe", None);
        assert_eq!(x.scenario, PackageScenario::Unsupported);
        assert!(x.problem.unwrap().contains("несколько установщиков"));
        assert_eq!(plan(&["a.rar"], " EXE ", None).problem.as_deref(), Some("В посте нет установщика .exe/.msi."));
        assert_eq!(p(&["a.exe", "b.msi"]).problem.as_deref(), Some("В посте несколько установщиков без архива: непонятно, какой запускать."));
        assert_eq!(p(&[]).problem.as_deref(), Some("В посте нет установщика или архива."));
    }

    #[test]
    fn duplicates_and_blank_names() {
        let x = p(&["Setup.exe", "setup.EXE", " ", ""]);
        assert_eq!(x.scenario, PackageScenario::SingleInstaller);
    }

    #[test]
    fn relative_path_is_sanitized() {
        let sep = std::path::MAIN_SEPARATOR_STR;
        assert_eq!(normalize_relative_path(Some("Adobe 2020/Set-up.exe")).unwrap(), format!("Adobe 2020{sep}Set-up.exe"));
        assert_eq!(normalize_relative_path(Some("a\\\\b")).unwrap(), format!("a{sep}b"));
        for bad in ["", "  ", "../x.exe", "a/../b", "C:\\x.exe", "/etc/x", "\\x", "a/./b", "a/ /b"] {
            assert!(normalize_relative_path(Some(bad)).is_none(), "{bad:?}");
        }
        assert!(normalize_relative_path(None).is_none());
    }
}
