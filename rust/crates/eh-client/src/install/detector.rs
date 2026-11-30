//! Установлена ли программа на самом деле (перенос InstallDetector.cs): главный EXE,
//! запись в «Установленных приложениях» (64/32-битный реестр, машина и пользователь),
//! ключ реестра, минимальная версия. Завершение установщика само ничего не доказывает.

use crate::tf;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::model::InstallDetection;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallState {
    Unknown,
    Installed,
    NotInstalled,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DetectionResult {
    pub state: InstallState,
    pub evidence: Option<String>,
    pub version: Option<String>,
}

impl DetectionResult {
    pub fn of(state: InstallState) -> Self {
        DetectionResult { state, evidence: None, version: None }
    }
}

/// Источники системных данных: настоящие (реестр, диск) или подменённые в тестах.
pub trait SystemProbe: Send + Sync {
    fn uninstall_entries(&self) -> Vec<(String, Option<String>)>;
    fn program_folders(&self) -> Vec<(String, PathBuf)>;
    fn folder_has_exe(&self, path: &Path) -> bool;
    fn registry_exists(&self, key: &str, value: Option<&str>) -> bool;
    fn file_exists(&self, path: &Path) -> bool {
        path.is_file()
    }
    fn file_version(&self, path: &Path) -> Option<String>;
    fn expand(&self, path: &str) -> Vec<PathBuf>;
    /// Установленные версии редактора: (версия, папка установки). app — «After Effects», «Photoshop»…
    fn editor_installs(&self, app: &str) -> Vec<(String, PathBuf)> {
        crate::requirements::find_installs(app, self)
            .into_iter()
            .filter_map(|i| Some((i.label.clone()?, i.root.clone()?)))
            .collect()
    }
    /// «Установленные приложения» с папкой установки и главным EXE (если они указаны).
    fn uninstall_details(&self) -> Vec<crate::platform::registry::UninstallEntry> {
        self.uninstall_entries()
            .into_iter()
            .map(|(name, version)| crate::platform::registry::UninstallEntry { name, version, ..Default::default() })
            .collect()
    }
    /// Полный путь EXE из App Paths реестра.
    fn app_paths(&self, _exe: &str) -> Vec<PathBuf> {
        vec![]
    }
    /// Корни для поиска программ в стандартных папках (Program Files обеих разрядностей…).
    fn program_roots(&self) -> Vec<PathBuf> {
        vec![]
    }
    /// Подпапки (один уровень).
    fn subdirs(&self, dir: &Path) -> Vec<PathBuf> {
        dirs(dir)
    }
}

/// Папки Adobe с установленным редактором: «Adobe After Effects 2024» с Support Files\AfterFX.exe.
pub fn scan_editor_installs(roots: &[PathBuf], app: &str) -> Vec<(String, PathBuf)> {
    let (prefix, exe): (&str, &[&str]) = match app {
        "After Effects" => ("Adobe After Effects ", &["Support Files", "AfterFX.exe"]),
        "Photoshop" => ("Adobe Photoshop ", &["Photoshop.exe"]),
        _ => return vec![],
    };
    let mut out: Vec<(String, PathBuf)> = vec![];
    for root in roots {
        for dir in dirs(&root.join("Adobe")) {
            let name = dir.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let Some(version) = name.strip_prefix(prefix).map(|v| v.trim().to_string()) else { continue };
            let main = exe.iter().fold(dir.clone(), |p, part| p.join(part));
            if main.is_file() && !out.iter().any(|(_, p)| p == &dir) {
                out.push((version, dir));
            }
        }
    }
    out.sort_by_key(|v| std::cmp::Reverse(crate::card_versions::sort_key(&v.0)));
    out
}

/// «Topaz Photo AI 4.0.4» → («Topaz Photo AI», «4.0.4»). Только номер с точками: год
/// («Adobe Photoshop 2024») — часть названия, а не поле версии.
pub fn split_version(name: &str) -> Option<(&str, &str)> {
    let (base, last) = name.trim().rsplit_once(' ')?;
    let last = last.trim_start_matches(['v', 'V']);
    let ok = last.contains('.') && last.split('.').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
    (ok && base.chars().any(|c| c.is_alphabetic())).then(|| (base.trim(), last))
}

/// Та же версия: «4.0.4» и «4.0.4.0» совпадают, «4.0.4» и «4.0.40» — нет.
pub fn same_version(found: Option<&str>, wanted: &str) -> bool {
    let (Some(a), Some(b)) = (parse_version(found), parse_version(Some(wanted))) else { return false };
    (0..4).all(|i| a[i] == b[i] || (a[i] <= 0 && b[i] <= 0))
}

/// Версия как System.Version: цифры и точки в начале, «17» → «17.0».
pub fn parse_version(text: Option<&str>) -> Option<[i64; 4]> {
    let t = text?.trim();
    let digits: String = t.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    let digits = digits.trim_matches('.');
    if digits.is_empty() {
        return None;
    }
    let with = if digits.contains('.') { digits.to_string() } else { format!("{digits}.0") };
    let parts: Vec<&str> = with.split('.').collect();
    if parts.len() > 4 || parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    let mut v = [-1i64; 4];
    for (i, p) in parts.iter().enumerate() {
        v[i] = p.parse::<i32>().ok()? as i64;
    }
    Some(v)
}

pub fn detect(rules: Option<&InstallDetection>, probe: &dyn SystemProbe) -> DetectionResult {
    let Some(rules) = rules.filter(|r| r.has_rules()) else { return DetectionResult::of(InstallState::Unknown) };
    let min = parse_version(rules.min_version.as_deref());
    let max = parse_version(rules.max_version.as_deref());
    let bounded = min.is_some() || max.is_some();
    let enough = |v: Option<&str>| {
        if !bounded {
            return true;
        }
        let Some(x) = parse_version(v) else { return false };
        min.is_none_or(|m| x >= m) && max.is_none_or(|m| x < m)
    };

    // Плагин или скрипт: на месте должны быть все его файлы
    let files: Vec<&str> = rules.files.iter().map(|f| f.trim()).filter(|f| !f.is_empty()).collect();
    if !files.is_empty() {
        let all = files.iter().all(|f| probe.expand(f).iter().any(|p| probe.file_exists(p)));
        if all {
            return DetectionResult { state: InstallState::Installed, evidence: Some(tf!("Файлы на месте: {}", "Files in place: {}", files[0])), version: None };
        }
    }

    if let Some(exe) = rules.exe_path.as_deref().filter(|p| !p.trim().is_empty()) {
        for path in probe.expand(exe) {
            if !probe.file_exists(&path) {
                continue;
            }
            let version = probe.file_version(&path);
            if enough(version.as_deref()) {
                return DetectionResult { state: InstallState::Installed, evidence: Some(path.display().to_string()), version };
            }
        }
    }
    if let Some(name) = rules.uninstall_name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        let lower = name.to_lowercase();
        for (entry, version) in probe.uninstall_entries() {
            let hit = if rules.whole_name { crate::card_versions::contains_whole(&entry, name) } else { entry.to_lowercase().contains(&lower) };
            if hit && enough(version.as_deref()) {
                return DetectionResult {
                    state: InstallState::Installed, evidence: Some(tf!("Установленные приложения: {entry}", "Installed apps: {entry}")), version
                };
            }
        }
        // «Topaz Photo AI 4.0.4»: многие установщики пишут название без версии
        // («Topaz Photo AI»), а версию — отдельным полем (4.0.4). Сверяем по частям.
        if let Some((base, wanted)) = split_version(name) {
            for (entry, version) in probe.uninstall_entries() {
                if crate::card_versions::contains_whole(&entry, base) && same_version(version.as_deref(), wanted) && enough(version.as_deref()) {
                    return DetectionResult {
                        state: InstallState::Installed,
                        evidence: Some(tf!("Установленные приложения: {entry} {}", "Installed apps: {entry} {}", version.clone().unwrap_or_default())),
                        version,
                    };
                }
            }
        }
    }
    // Ключ реестра версию не несёт: при заданных границах версии он один не доказывает установку
    if let Some(key) = rules.registry_key.as_deref().map(str::trim).filter(|k| !k.is_empty()) {
        if !bounded && probe.registry_exists(key, rules.registry_value.as_deref().map(str::trim).filter(|v| !v.is_empty())) {
            return DetectionResult { state: InstallState::Installed, evidence: Some(tf!("Реестр: {key}", "Registry: {key}")), version: None };
        }
    }
    DetectionResult::of(InstallState::NotInstalled)
}

/// Программа из карточки стоит, но другой версии: «HandBrake 1.11.2» в карточке,
/// «HandBrake 1.10.2» на компьютере. Возвращает (запись, версия). Только для правил
/// по названию с номером версии — так по названию нельзя спутать разные программы.
pub fn other_version(rules: Option<&InstallDetection>, probe: &dyn SystemProbe) -> Option<(String, String)> {
    let name = rules?.uninstall_name.as_deref()?.trim();
    let (base, wanted) = split_version(name)?;
    probe.uninstall_entries().into_iter().find_map(|(entry, version)| {
        let v = version.filter(|v| parse_version(Some(v)).is_some())?;
        let same_program = crate::card_versions::contains_whole(&entry, base) && entry.trim().len() <= base.len() + 16;
        (same_program && !same_version(Some(&v), wanted)).then_some((entry, v))
    })
}
/// Папка программы с таким названием целиком, в которой есть EXE (до двух уровней).
pub fn find_program_folder(name: &str, probe: &dyn SystemProbe) -> Option<PathBuf> {
    probe.program_folders().into_iter().find(|(n, p)| crate::card_versions::contains_whole(n, name) && probe.folder_has_exe(p)).map(|(_, p)| p)
}

/// Настоящая система: реестр и Program Files, с кэшем на 10 секунд (каталог проверяет все карточки разом).
/// Кэш системного списка на 10 секунд. Истёк — читающий сразу получает прежний список, а
/// свежий читается в отдельном потоке: поток интерфейса не ждёт реестр (18–47 мс) при
/// перерисовке карточек. После `invalidate` (своя установка или удаление) список читается
/// заново сразу — устаревшим он бывает только для изменений, сделанных вне приложения.
pub struct Cached<T> {
    slot: Arc<Mutex<Slot<T>>>,
    ttl: Duration,
}

struct Slot<T> {
    items: Option<Arc<Vec<T>>>,
    at: Option<Instant>,
    refreshing: bool,
    generation: u64,
}

impl<T: Clone + Send + Sync + 'static> Cached<T> {
    pub fn new(ttl: Duration) -> Self {
        Cached { slot: Arc::new(Mutex::new(Slot { items: None, at: None, refreshing: false, generation: 0 })), ttl }
    }

    pub fn get(&self, load: fn() -> Vec<T>) -> Vec<T> {
        let mut s = self.slot.lock().unwrap();
        if let (Some(items), Some(at)) = (s.items.clone(), s.at) {
            if at.elapsed() >= self.ttl && !s.refreshing {
                s.refreshing = true;
                let (slot, generation) = (self.slot.clone(), s.generation);
                std::thread::spawn(move || {
                    let fresh = Arc::new(load());
                    let mut s = slot.lock().unwrap();
                    if s.generation == generation {
                        s.items = Some(fresh);
                        s.at = Some(Instant::now());
                    }
                    s.refreshing = false;
                });
            }
            return (*items).clone();
        }
        let fresh = load();
        s.items = Some(Arc::new(fresh.clone()));
        s.at = Some(Instant::now());
        fresh
    }

    pub fn invalidate(&self) {
        let mut s = self.slot.lock().unwrap();
        s.items = None;
        s.at = None;
        s.generation += 1;
    }
}

pub struct RealSystem {
    uninstall: Cached<(String, Option<String>)>,
    details: Cached<crate::platform::registry::UninstallEntry>,
    folders: Cached<(String, PathBuf)>,
}

impl Default for RealSystem {
    fn default() -> Self {
        let ttl = Duration::from_secs(10);
        RealSystem { uninstall: Cached::new(ttl), details: Cached::new(ttl), folders: Cached::new(ttl) }
    }
}

impl RealSystem {
    /// Сбросить кэш: после установки или удаления программы состояние читается заново.
    pub fn invalidate(&self) {
        self.uninstall.invalidate();
        self.details.invalidate();
        self.folders.invalidate();
    }
}

fn program_folders_now() -> Vec<(String, PathBuf)> {
    let mut items = vec![];
    let mut roots: Vec<PathBuf> = ["ProgramFiles", "ProgramFiles(x86)"].iter().filter_map(|v| std::env::var(v).ok()).map(PathBuf::from).collect();
    roots.dedup_by(|a, b| a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy()));
    for root in roots {
        for dir in dirs(&root) {
            items.push((dir.file_name().unwrap_or_default().to_string_lossy().into_owned(), dir.clone()));
            for sub in dirs(&dir) {
                items.push((sub.file_name().unwrap_or_default().to_string_lossy().into_owned(), sub));
            }
        }
    }
    items
}

fn dirs(path: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(path).map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect()).unwrap_or_default()
}

fn has_exe(dir: &Path) -> bool {
    std::fs::read_dir(dir).map(|rd| rd.flatten().any(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("exe")))).unwrap_or(false)
}

impl SystemProbe for RealSystem {
    fn uninstall_entries(&self) -> Vec<(String, Option<String>)> {
        self.uninstall.get(crate::platform::registry::uninstall_entries)
    }

    fn program_folders(&self) -> Vec<(String, PathBuf)> {
        self.folders.get(program_folders_now)
    }

    fn folder_has_exe(&self, path: &Path) -> bool {
        if has_exe(path) {
            return true;
        }
        dirs(path).iter().any(|sub| has_exe(sub) || dirs(sub).iter().any(|d| has_exe(d)))
    }

    fn registry_exists(&self, key: &str, value: Option<&str>) -> bool {
        crate::platform::registry::key_exists(key, value)
    }

    fn file_version(&self, path: &Path) -> Option<String> {
        crate::platform::registry::file_version(path)
    }

    fn uninstall_details(&self) -> Vec<crate::platform::registry::UninstallEntry> {
        self.details.get(crate::platform::registry::uninstall_details)
    }

    fn app_paths(&self, exe: &str) -> Vec<PathBuf> {
        crate::platform::registry::app_paths(exe)
    }

    /// Program Files обеих разрядностей и папка программ пользователя
    fn program_roots(&self) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> = vec![];
        for v in ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"] {
            if let Ok(p) = std::env::var(v) {
                let p = PathBuf::from(p);
                if !roots.iter().any(|r| r.to_string_lossy().eq_ignore_ascii_case(&p.to_string_lossy())) {
                    roots.push(p);
                }
            }
        }
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            roots.push(PathBuf::from(local).join("Programs"));
        }
        roots
    }

    /// %ProgramFiles% проверяется и в 64-, и в 32-битной папке.
    fn expand(&self, path: &str) -> Vec<PathBuf> {
        let expanded = crate::platform::registry::expand_env(path.trim().trim_matches('"'));
        let mut out = vec![PathBuf::from(&expanded)];
        let pf = std::env::var("ProgramFiles").unwrap_or_default();
        let pf86 = std::env::var("ProgramFiles(x86)").unwrap_or_default();
        if !pf86.is_empty() && !pf.eq_ignore_ascii_case(&pf86) {
            let lower = expanded.to_lowercase();
            if lower.starts_with(&format!("{}\\", pf.to_lowercase())) {
                out.push(PathBuf::from(format!("{pf86}{}", &expanded[pf.len()..])));
            } else if lower.starts_with(&format!("{}\\", pf86.to_lowercase())) {
                out.push(PathBuf::from(format!("{pf}{}", &expanded[pf86.len()..])));
            }
        }
        out
    }
}
