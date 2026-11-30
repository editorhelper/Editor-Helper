//! Поиск установщика в распакованных файлах (перенос InstallerLocator.cs). Путь из
//! карточки главнее всего; без него ищутся setup/install-файлы. Если равноценных
//! кандидатов несколько, установщик не угадывается: выбирает пользователь.

use crate::lang::t;
use crate::tf;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub struct InstallerSearch {
    pub installer: Option<PathBuf>,
    pub candidates: Vec<PathBuf>,
    pub problem: Option<String>,
    pub needs_choice: bool,
}

impl InstallerSearch {
    fn found(path: PathBuf, candidates: Vec<PathBuf>) -> Self {
        InstallerSearch { installer: Some(path), candidates, problem: None, needs_choice: false }
    }
    fn problem(candidates: Vec<PathBuf>, problem: impl Into<String>, choice: bool) -> Self {
        InstallerSearch { installer: None, candidates, problem: Some(problem.into()), needs_choice: choice }
    }
}

/// Имя без расширения и разделителей: «Set-up.exe» и «SETUP.exe» — это «setup».
pub fn normalize(path: &Path) -> String {
    path.file_stem().map(|s| s.to_string_lossy().chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase()).unwrap_or_default()
}

/// 0 — явный установщик, 1 — setup/install в имени, 2 — меню автозапуска, 3 — прочее.
fn rank(path: &Path) -> u8 {
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("msi")) {
        return 0;
    }
    let name = normalize(path);
    if ["setup", "install", "installer"].contains(&name.as_str()) {
        return 0;
    }
    if name.contains("setup") || name.contains("install") {
        return 1;
    }
    if ["autorun", "autoplay"].contains(&name.as_str()) {
        2
    } else {
        3
    }
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, out);
        } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe") || x.eq_ignore_ascii_case("msi")) {
            out.push(p);
        }
    }
}

pub fn find(root: &Path, configured: Option<&str>) -> InstallerSearch {
    if !root.is_dir() {
        return InstallerSearch::problem(vec![], t("Распакованные файлы не найдены.", "No extracted files were found."), false);
    }
    let mut all = vec![];
    walk(root, &mut all);
    // Активаторы, кряки, скрипты и файлы с двойным расширением не запускаются никогда
    all.retain(|p| !eh_shared::build_info::is_forbidden_executable(&p.strip_prefix(root).unwrap_or(p).to_string_lossy()));
    all.sort_by_key(|p| p.to_string_lossy().to_lowercase());

    if let Some(conf) = configured.filter(|c| !c.trim().is_empty()) {
        let Some(relative) = eh_shared::package_plan::normalize_relative_path(Some(conf)) else {
            return InstallerSearch::problem(vec![], tf!("Путь установщика «{conf}» недопустим.", "The installer path “{conf}” is not allowed."), false);
        };
        let exact = root.join(&relative);
        if exact.is_file() {
            return InstallerSearch::found(exact.clone(), vec![exact]);
        }
        // Архив мог положить всё в папку верхнего уровня: Program\Setup\setup.exe
        let suffix = format!("{}{}", std::path::MAIN_SEPARATOR, relative).to_lowercase();
        let matches: Vec<PathBuf> = all.iter().filter(|f| f.to_string_lossy().to_lowercase().ends_with(&suffix)).cloned().collect();
        return match matches.len() {
            1 => InstallerSearch::found(matches[0].clone(), matches),
            0 => InstallerSearch::problem(
                all,
                tf!(
                    "В архиве нет установщика «{relative}». Проверьте путь в настройках карточки.",
                    "The archive has no installer “{relative}”. Check the path in the card settings."
                ),
                false,
            ),
            _ => InstallerSearch::problem(
                matches,
                tf!(
                    "Путь «{relative}» встречается в архиве несколько раз: выберите нужный установщик.",
                    "The path “{relative}” occurs in the archive several times: choose the right installer."
                ),
                true,
            ),
        };
    }
    if all.is_empty() {
        return InstallerSearch::problem(all, t("В архиве нет установщика (.exe или .msi).", "The archive has no installer (.exe or .msi)."), false);
    }
    if all.len() == 1 {
        return InstallerSearch::found(all[0].clone(), all);
    }
    let depth = |p: &Path| p.strip_prefix(root).map(|r| r.components().count().saturating_sub(1)).unwrap_or(0);
    let mut ranked = all.clone();
    ranked
        .sort_by(|a, b| rank(a).cmp(&rank(b)).then(depth(a).cmp(&depth(b))).then(a.to_string_lossy().to_lowercase().cmp(&b.to_string_lossy().to_lowercase())));
    let strong: Vec<&PathBuf> = ranked.iter().filter(|f| rank(f) == 0).collect();
    if !strong.is_empty() {
        let min = strong.iter().map(|f| depth(f)).min().unwrap_or(0);
        let top: Vec<PathBuf> = strong.iter().filter(|f| depth(f) == min).map(|f| (*f).clone()).collect();
        if top.len() == 1 {
            return InstallerSearch::found(top[0].clone(), ranked);
        }
        return InstallerSearch::problem(
            top,
            t("В архиве несколько установщиков: выберите, какой запустить.", "The archive has several installers: choose which one to run."),
            true,
        );
    }
    let loose: Vec<PathBuf> = ranked.iter().filter(|f| rank(f) == 1).cloned().collect();
    if loose.len() == 1 {
        return InstallerSearch::found(loose[0].clone(), ranked);
    }
    let menus: Vec<PathBuf> = ranked.iter().filter(|f| rank(f) == 2).cloned().collect();
    if loose.is_empty() && menus.len() == 1 {
        return InstallerSearch::found(menus[0].clone(), ranked);
    }
    InstallerSearch::problem(
        if loose.len() > 1 { loose } else { ranked },
        t(
            "Не удалось однозначно определить установщик: выберите, какой запустить.",
            "Could not determine the installer unambiguously: choose which one to run.",
        ),
        true,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(root: &Path, rel: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"MZ").unwrap();
    }

    #[test]
    fn picks_like_csharp() {
        let d = tempfile::tempdir().unwrap();
        touch(d.path(), "Adobe 2020/Set-up.exe");
        touch(d.path(), "Adobe 2020/autoplay.exe");
        touch(d.path(), "Adobe 2020/packages/helper.exe");
        let r = find(d.path(), None);
        assert!(r.installer.unwrap().ends_with("Set-up.exe"));
        let r = find(d.path(), Some("Set-up.exe"));
        assert!(r.installer.unwrap().ends_with("Set-up.exe"), "путь внутри папки верхнего уровня");
        let r = find(d.path(), Some("../x.exe"));
        assert!(r.problem.unwrap().contains("недопустим"));
        touch(d.path(), "Other/setup.exe");
        let r = find(d.path(), None);
        assert!(r.needs_choice && r.candidates.len() == 2, "{r:?}");
        let cracked = tempfile::tempdir().unwrap();
        touch(cracked.path(), "AE/Set-up.exe");
        touch(cracked.path(), "AE/Crack/setup.exe");
        touch(cracked.path(), "AE/Keygen.exe");
        let r = find(cracked.path(), None);
        assert!(r.installer.unwrap().ends_with(Path::new("AE").join("Set-up.exe")), "setup в папке Crack и кейген не кандидаты");
        let only_menu = tempfile::tempdir().unwrap();
        touch(only_menu.path(), "autoplay.exe");
        touch(only_menu.path(), "readme.exe");
        assert!(find(only_menu.path(), None).installer.unwrap().ends_with("autoplay.exe"));
    }
}
