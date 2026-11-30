//! Установлена ли версия программы из карточки (перенос ProgramDetection.cs). Признаки
//! из админки главнее всего. Без них программа ищется в «Установленных приложениях»:
//! сначала по записи, запомненной после установки через Editor Helper
//! (`installed-programs.json`), затем по названию с версией целиком, затем по папке
//! в Program Files с тем же названием.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::Mutex;

use eh_shared::install_recipe::InstallMethod;

use crate::card_versions::{base_title, version_token};
use crate::install::detector::{detect, find_program_folder, other_version, DetectionResult, InstallState, SystemProbe};
use crate::model::{InstallDetection, Resource};

const FILES_PREFIX: &str = "files:";
const EXE_PREFIX: &str = "exe:";

pub struct ProgramDetection {
    store_file: PathBuf,
    remembered: Mutex<Option<BTreeMap<String, String>>>,
}

impl ProgramDetection {
    pub fn new(store_file: PathBuf) -> ProgramDetection {
        ProgramDetection { store_file, remembered: Mutex::new(None) }
    }

    fn load(&self) -> BTreeMap<String, String> {
        let mut slot = self.remembered.lock().unwrap();
        if let Some(m) = slot.as_ref() {
            return m.clone();
        }
        // Ключи — id версий: без приведения регистра имён
        let map: BTreeMap<String, String> = std::fs::read_to_string(&self.store_file)
            .ok()
            .and_then(|t| serde_json::from_str::<BTreeMap<String, String>>(t.trim_start_matches('\u{feff}')).ok())
            .map(|m| m.into_iter().filter(|(_, v)| !v.trim().is_empty()).collect())
            .unwrap_or_default();
        *slot = Some(map.clone());
        map
    }

    pub fn remembered(&self, variant_id: &str) -> Option<String> {
        self.load().into_iter().find(|(k, _)| k.eq_ignore_ascii_case(variant_id)).map(|(_, v)| v)
    }

    pub fn remember(&self, variant_id: &str, uninstall_name: &str) {
        let mut map = self.load();
        map.insert(variant_id.to_string(), uninstall_name.to_string());
        if let Ok(text) = serde_json::to_string(&map) {
            let _ = crate::safe_file::write_atomic(&self.store_file, &text);
        }
        *self.remembered.lock().unwrap() = Some(map);
    }

    /// Версия удалена: запомненное больше не относится к этому компьютеру.
    pub fn forget(&self, variant_id: &str) {
        let mut map = self.load();
        let before = map.len();
        map.retain(|k, _| !k.eq_ignore_ascii_case(variant_id));
        if map.len() != before {
            if let Ok(text) = serde_json::to_string(&map) {
                let _ = crate::safe_file::write_atomic(&self.store_file, &text);
            }
            *self.remembered.lock().unwrap() = Some(map);
        }
    }

    /// Файл, рядом с которым хранятся остальные сведения об установленном.
    pub fn store_file(&self) -> &std::path::Path {
        &self.store_file
    }

    /// Plugin/script: какие файлы скопированы в папку редактора.
    pub fn remember_files(&self, variant_id: &str, files: &[PathBuf]) {
        let list: Vec<String> = files.iter().map(|f| f.display().to_string()).collect();
        self.remember(variant_id, &format!("{FILES_PREFIX}{}", serde_json::to_string(&list).unwrap_or_default()));
    }

    /// Portable: где лежит главный EXE.
    pub fn remember_exe(&self, variant_id: &str, exe: &std::path::Path) {
        self.remember(variant_id, &format!("{EXE_PREFIX}{}", exe.display()));
    }

    /// Запомненное после установки: файлы, EXE или запись «Установленных приложений».
    fn remembered_rules(&self, variant_id: &str) -> Option<InstallDetection> {
        let value = self.remembered(variant_id)?;
        if let Some(json) = value.strip_prefix(FILES_PREFIX) {
            let files: Vec<String> = serde_json::from_str(json).ok()?;
            return (!files.is_empty()).then(|| InstallDetection { files, ..Default::default() });
        }
        if let Some(exe) = value.strip_prefix(EXE_PREFIX) {
            return Some(InstallDetection { exe_path: Some(exe.to_string()), ..Default::default() });
        }
        Some(InstallDetection { uninstall_name: Some(value), whole_name: true, ..Default::default() })
    }

    /// Признаки для версии: из карточки, запомненные или по названию. None — проверить нечем.
    pub fn rules_for(&self, variant: &Resource, several_packages: bool) -> Option<InstallDetection> {
        let package = variant.package.as_ref()?;
        if package.detection.has_rules() {
            return Some(package.detection.clone());
        }
        if let Some(rules) = self.remembered_rules(&variant.id) {
            return Some(rules);
        }
        // Portable-программа и плагин в «Установленных приложениях» не появляются: по названию не ищем
        if matches!(package.install_method(), InstallMethod::Portable | InstallMethod::Copy | InstallMethod::Manual) {
            return None;
        }
        auto_name(variant, several_packages).map(|n| InstallDetection { uninstall_name: Some(n), whole_name: true, ..Default::default() })
    }

    pub fn detect(&self, variant: &Resource, several_packages: bool, probe: &dyn SystemProbe) -> DetectionResult {
        let Some(rules) = self.rules_for(variant, several_packages) else { return DetectionResult::of(InstallState::Unknown) };
        let result = detect(Some(&rules), probe);
        // Часть сборок не пишет себя в «Установленные приложения», зато ставится в папку с тем же названием
        if result.state != InstallState::Installed && rules.whole_name && self.remembered(&variant.id).is_none() {
            if let Some(folder) = rules.uninstall_name.as_deref().and_then(|n| find_program_folder(n, probe)) {
                return DetectionResult { state: InstallState::Installed, evidence: Some(folder.display().to_string()), version: None };
            }
        }
        result
    }

    /// Стоит та же программа другой версии: (запись, версия).
    pub fn other_version(&self, variant: &Resource, several_packages: bool, probe: &dyn SystemProbe) -> Option<(String, String)> {
        other_version(self.rules_for(variant, several_packages).as_ref(), probe)
    }
}

/// Название для поиска: в карточке с несколькими версиями название без версии не годится.
pub fn auto_name(variant: &Resource, several_packages: bool) -> Option<String> {
    let title = variant.title.trim();
    if title.chars().filter(|c| c.is_alphabetic()).count() < 3 {
        return None;
    }
    if several_packages && version_token(title, variant.package.as_ref().and_then(|p| p.version.as_deref())).is_none() {
        return None;
    }
    Some(title.to_string())
}

fn words(text: &str) -> HashSet<String> {
    text.split([' ', '-', '_', '.', '(', ')', ',', ':'])
        .filter(|w| w.chars().count() >= 3 && !w.chars().all(|c| c.is_ascii_digit()))
        .map(|w| w.to_lowercase())
        .collect()
}

/// Что добавилось в «Установленные приложения» за время работы установщика: запись,
/// больше похожая на название; если ни одна не похожа — только единственная новая.
pub fn pick_new_entry(variant: &Resource, before: &HashSet<String>, after: &[String]) -> Option<String> {
    let before_lower: HashSet<String> = before.iter().map(|b| b.to_lowercase()).collect();
    let mut added: Vec<String> = vec![];
    for a in after {
        if !before_lower.contains(&a.to_lowercase()) && !added.iter().any(|x| x.eq_ignore_ascii_case(a)) {
            added.push(a.clone());
        }
    }
    if added.is_empty() {
        return None;
    }
    let keys = words(&base_title(&variant.title));
    let (best, score) =
        added.iter().map(|n| (n.clone(), keys.iter().filter(|w| n.to_lowercase().contains(w.as_str())).count())).max_by_key(|(_, s)| *s).unwrap();
    if score > 0 {
        Some(best)
    } else if added.len() == 1 {
        Some(added[0].clone())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::detector::tests::FakeSystem;
    use crate::model::ResourcePackage;

    fn variant(title: &str, version: Option<&str>) -> Resource {
        Resource {
            id: "ae@b".into(),
            title: title.into(),
            package: Some(ResourcePackage { version: version.map(str::to_string), ..Default::default() }),
            ..Default::default()
        }
    }

    #[test]
    fn auto_detection_by_title_and_folder() {
        let dir = tempfile::tempdir().unwrap();
        let pd = ProgramDetection::new(dir.path().join("installed-programs.json"));
        let sys = FakeSystem {
            entries: std::sync::Mutex::new(vec![("Adobe After Effects 2020".into(), None)]),
            folders: vec![
                ("Adobe After Effects 2021".into(), PathBuf::from("C:\\PF\\Adobe\\Adobe After Effects 2021"), true),
                ("Adobe After Effects 2022".into(), PathBuf::from("C:\\PF\\Adobe\\Adobe After Effects 2022"), false),
            ],
            ..Default::default()
        };
        assert_eq!(pd.detect(&variant("Adobe After Effects 2020", Some("2020")), true, &sys).state, InstallState::Installed);
        let by_folder = pd.detect(&variant("Adobe After Effects 2021", Some("2021")), true, &sys);
        assert_eq!(by_folder.state, InstallState::Installed, "папка с EXE");
        assert_eq!(pd.detect(&variant("Adobe After Effects 2022", Some("2022")), true, &sys).state, InstallState::NotInstalled, "остатки без EXE");
        assert_eq!(pd.detect(&variant("Adobe After Effects", None), true, &sys).state, InstallState::Unknown, "без версии в названии не угадываем");
        pd.remember("ae@b", "Something Else 9");
        assert_eq!(ProgramDetection::new(dir.path().join("installed-programs.json")).remembered("AE@B").as_deref(), Some("Something Else 9"));
    }

    #[test]
    fn new_entry_is_picked_by_words() {
        let v = variant("Super Editor 5", None);
        let before: HashSet<String> = ["Old".to_string()].into();
        let after = vec!["Old".to_string(), "Microsoft Visual C++ 2015".to_string(), "SuperEditor Studio 5".to_string()];
        // «Super» ищется внутри имени записи: «SuperEditor» узнаётся
        assert_eq!(pick_new_entry(&v, &before, &after).as_deref(), Some("SuperEditor Studio 5"));
        let unrelated = vec!["Old".to_string(), "Runtime X".to_string(), "Runtime Y".to_string()];
        assert_eq!(pick_new_entry(&v, &before, &unrelated), None);
        let single = vec!["Old".to_string(), "Runtime X".to_string()];
        assert_eq!(pick_new_entry(&v, &before, &single).as_deref(), Some("Runtime X"));
    }
}
