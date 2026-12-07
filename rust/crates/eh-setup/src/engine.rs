//! Установка (перенос `InstallEngine.cs`).
//!
//! Файлы не копируются прямо в рабочую папку. Payload распаковывается во временную
//! папку и проверяется, затем кладётся в служебную `.eh-staging` рядом (тот же том) и
//! сверяется по SHA-256, и лишь потом одним быстрым шагом заменяет прежние файлы:
//! старые уходят в `.eh-rollback`, новые встают переименованием. Сбой на любом шаге
//! (диск, антивирус, занятый файл) возвращает прежнюю версию из `.eh-rollback`. Если
//! установщик убили посреди замены, журнал `.eh-journal.json` позволяет доделать откат
//! при следующем запуске.
//!
//! Данные пользователя (%LOCALAPPDATA%\EditorHelper) не трогаются. Чужие файлы в папке
//! приложения тоже: удаляются только файлы из манифеста прошлой установки. Права
//! администратора не нужны: по умолчанию — папка пользователя и HKCU.

use eh_shared::lang::t;
use eh_shared::tf;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::manifest::{self, Manifest};
use crate::{embedded, path_safe, payload, requirements, sys};

pub const STAGING_DIR: &str = ".eh-staging";
pub const ROLLBACK_DIR: &str = ".eh-rollback";
pub const JOURNAL_FILE: &str = ".eh-journal.json";
pub const UNINSTALLER_NAME: &str = "EditorHelperSetup.exe";

/// Версия продукта: та же, что у приложения (`crates/eh-app/Cargo.toml`, см. build.rs).
pub const PRODUCT_VERSION: &str = env!("EH_PRODUCT_VERSION");

#[derive(Debug, Clone, Default)]
pub struct InstallOptions {
    pub folder: String,
    pub desktop_shortcut: bool,
    pub start_menu_shortcut: bool,
    /// Реестр «Программ и компонентов» и ярлыки. Тесты и ручные проверки отключают.
    pub register: bool,
}

/// Шаг прогресса: 0–100 по байтам, -1 — этап без процента.
#[derive(Debug, Clone, Default)]
pub struct Progress {
    pub percent: i32,
    pub stage: Option<String>,
    pub file: Option<String>,
}

#[derive(Debug, Clone)]
pub enum PayloadSource {
    /// Вшитый в exe установщика, иначе payload рядом с ним (разработка).
    Auto,
    Directory(PathBuf),
    Archive(PathBuf),
    /// Вшитый в указанный exe (тесты собранного дистрибутива).
    Embedded(PathBuf),
}

#[derive(Debug, Clone)]
pub enum UninstallerSource {
    /// Сам установщик без payload.
    FromInstaller,
    /// Файлы из папки (кроме payload).
    Directory(PathBuf),
    None,
}

pub type Checkpoint = Box<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

pub struct EngineOptions {
    pub payload: PayloadSource,
    pub uninstaller: UninstallerSource,
    pub installer_exe: Option<PathBuf>,
    pub desktop_dir: Option<PathBuf>,
    pub start_menu_dir: Option<PathBuf>,
    pub registry_key: String,
    pub close_running_app: bool,
    pub version: String,
    /// Без этих файлов приложение не запустится: отказ до замены.
    pub required_files: Vec<String>,
    /// Ключевые точки установки. Тесты возвращают отсюда ошибку, чтобы проверить, что
    /// сбой в любой точке оставляет прежнюю версию целой.
    pub checkpoint: Option<Checkpoint>,
}

impl Default for EngineOptions {
    fn default() -> Self {
        EngineOptions {
            payload: PayloadSource::Auto,
            uninstaller: UninstallerSource::FromInstaller,
            installer_exe: None,
            desktop_dir: None,
            start_menu_dir: None,
            registry_key: sys::DEFAULT_REGISTRY_KEY.into(),
            close_running_app: true,
            version: PRODUCT_VERSION.into(),
            required_files: vec!["EditorHelper.exe".into()],
            checkpoint: None,
        }
    }
}

impl EngineOptions {
    /// Переопределения для проверок готового установщика (tools/setup/check.ps1): ключ
    /// реестра — только внутри `Software\EditorHelperTests`, папки ярлыков, payload.
    pub fn with_test_overrides(mut self) -> Self {
        if let Some(key) = test_registry_key() {
            self.registry_key = key;
        }
        if let Some(dir) = env_path("EH_SETUP_DESKTOP_DIR") {
            self.desktop_dir = Some(dir);
        }
        if let Some(dir) = env_path("EH_SETUP_PROGRAMS_DIR") {
            self.start_menu_dir = Some(dir);
        }
        if let Some(p) = env_path("EH_SETUP_PAYLOAD") {
            self.payload = if p.is_dir() { PayloadSource::Directory(p) } else { PayloadSource::Archive(p) };
        }
        self
    }
}

/// Тестовый ключ реестра из `EH_SETUP_REGISTRY_KEY`; настоящий ключ так не подменить.
pub fn test_registry_key() -> Option<String> {
    std::env::var("EH_SETUP_REGISTRY_KEY")
        .ok()
        .filter(|k| k.starts_with(r"Software\EditorHelperTests\") && k.len() > r"Software\EditorHelperTests\".len() && !k.contains(".."))
}

pub fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Установка не удалась; `previous_restored` — прежняя версия возвращена на место.
#[derive(Debug, Clone)]
pub struct InstallError {
    pub message: String,
    pub previous_restored: bool,
}

impl std::fmt::Display for InstallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

fn fail(message: impl Into<String>, restored: bool) -> InstallError {
    InstallError { message: message.into(), previous_restored: restored }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Journal {
    /// backing-up → placing → committed
    #[serde(default)]
    state: String,
    #[serde(default)]
    new: Vec<String>,
    #[serde(default)]
    old: Vec<String>,
}

pub struct Engine {
    o: EngineOptions,
    pub installed_folder: Option<PathBuf>,
    pub required_mb: u64,
    created_shortcuts: Vec<PathBuf>,
}

impl Engine {
    pub fn new(o: EngineOptions) -> Engine {
        Engine { o, installed_folder: None, required_mb: 40, created_shortcuts: vec![] }
    }

    pub fn version(&self) -> &str {
        &self.o.version
    }

    fn checkpoint(&self, name: &str) -> Result<(), String> {
        match &self.o.checkpoint {
            Some(f) => f(name),
            None => Ok(()),
        }
    }

    fn installer_exe(&self) -> Option<PathBuf> {
        self.o.installer_exe.clone().or_else(|| std::env::current_exe().ok())
    }

    pub fn desktop_dir(&self) -> PathBuf {
        self.o.desktop_dir.clone().unwrap_or_else(sys::desktop_dir)
    }

    pub fn start_menu_dir(&self) -> PathBuf {
        self.o.start_menu_dir.clone().unwrap_or_else(sys::programs_dir)
    }

    /// Program Files, если туда можно писать, иначе %LOCALAPPDATA%\Programs.
    pub fn default_install_folder() -> PathBuf {
        let pf = sys::program_files().join(sys::APP_NAME);
        if sys::is_writable(&pf, false) {
            return pf;
        }
        sys::local_app_data().join("Programs").join(sys::APP_NAME)
    }

    /// Существующая установка по записи в реестре.
    pub fn find_existing(&self) -> Option<sys::Registered> {
        sys::find_registered(&self.o.registry_key)
    }

    /// Ярлыки, выбранные при прошлой установке (автообновление их сохраняет).
    pub fn detect_shortcuts(&self) -> (bool, bool) {
        (self.desktop_dir().join("Editor Helper.lnk").exists(), self.start_menu_dir().join("Editor Helper").join("Editor Helper.lnk").exists())
    }

    // ------------------------------------------------------------------ payload

    /// Есть ли что устанавливать: проверяется при запуске, чтобы о битом файле человек
    /// узнал сразу. Ошибка — хвост есть, но файл повреждён.
    pub fn has_payload(&self) -> Result<bool, String> {
        Ok(match &self.o.payload {
            PayloadSource::Directory(d) => d.is_dir(),
            PayloadSource::Archive(a) => a.is_file(),
            PayloadSource::Embedded(exe) => embedded::find(exe).map_err(|e| e.to_string())?.is_some(),
            PayloadSource::Auto => {
                let exe = self.installer_exe();
                exe.as_deref().map(embedded::find).transpose().map_err(|e| e.to_string())?.flatten().is_some() || self.dev_payload().is_some()
            }
        })
    }

    fn dev_payload(&self) -> Option<PayloadSource> {
        let dir = self.installer_exe()?.parent()?.to_path_buf();
        for name in ["payload.ehp", "payload.lzma"] {
            if dir.join(name).is_file() {
                return Some(PayloadSource::Archive(dir.join(name)));
            }
        }
        dir.join("payload").is_dir().then(|| PayloadSource::Directory(dir.join("payload")))
    }

    fn embedded_location(&self) -> Result<Option<embedded::Location>, String> {
        let exe = match &self.o.payload {
            PayloadSource::Embedded(exe) => Some(exe.clone()),
            PayloadSource::Auto => self.installer_exe(),
            _ => None,
        };
        match exe {
            Some(exe) => embedded::find(&exe).map_err(|e| e.to_string()),
            None => Ok(None),
        }
    }

    fn extract_payload(&self, destination: &Path) -> Result<(), String> {
        std::fs::create_dir_all(destination).map_err(|e| e.to_string())?;
        let source = match &self.o.payload {
            PayloadSource::Auto => match self.embedded_location()? {
                Some(_) => PayloadSource::Auto,
                None => self.dev_payload().ok_or_else(embedded::damaged)?,
            },
            other => other.clone(),
        };
        match source {
            PayloadSource::Directory(dir) => copy_dir(&dir, destination).map_err(|e| e.to_string()),
            PayloadSource::Archive(a) => payload::extract_file(&a, destination).map(|_| ()).map_err(|e| e.to_string()),
            PayloadSource::Auto | PayloadSource::Embedded(_) => {
                let loc = self.embedded_location()?.ok_or_else(embedded::damaged)?;
                // Битый файл не должен дойти до замены: сначала контрольная сумма
                embedded::verify_hash(&loc).map_err(|e| e.to_string())?;
                payload::extract(embedded::open(&loc).map_err(|e| e.to_string())?, destination, |_| {}).map(|_| ()).map_err(|e| e.to_string())
            }
        }
    }

    /// Полная проверка вшитого payload без записи на диск (`--self-check` при сборке).
    pub fn verify_embedded(&self) -> Result<Vec<payload::Entry>, String> {
        let loc = self.embedded_location()?.ok_or(t("В установщик не вшит payload.", "The installer has no embedded payload."))?;
        embedded::verify_hash(&loc).map_err(|e| e.to_string())?;
        let entries = payload::list(embedded::open(&loc).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        for required in &self.o.required_files {
            if !entries.iter().any(|e| e.path.eq_ignore_ascii_case(required)) {
                return Err(tf!("В установщике нет {required}: сборка повреждена.", "The installer is missing {required}: the build is damaged."));
            }
        }
        Ok(entries)
    }

    fn validate_payload(&self, folder: &Path) -> Result<(), String> {
        for required in &self.o.required_files {
            if !folder.join(required).is_file() {
                return Err(tf!("В установщике нет {required}: сборка повреждена.", "The installer is missing {required}: the build is damaged."));
            }
        }
        Ok(())
    }

    /// Деинсталлятор едет вместе с приложением и попадает в манифест.
    fn add_uninstaller(&self, payload_folder: &Path) -> Result<(), String> {
        let folder = payload_folder.join("uninstall");
        match &self.o.uninstaller {
            UninstallerSource::None => Ok(()),
            UninstallerSource::Directory(src) => {
                if !src.is_dir() {
                    return Ok(());
                }
                std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
                for entry in std::fs::read_dir(src).map_err(|e| e.to_string())?.flatten() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if entry.path().is_file() && !name.eq_ignore_ascii_case("payload.lzma") && !name.eq_ignore_ascii_case("payload.ehp") {
                        std::fs::copy(entry.path(), folder.join(&name)).map_err(|e| e.to_string())?;
                    }
                }
                Ok(())
            }
            UninstallerSource::FromInstaller => {
                // Однофайловый установщик: деинсталлятор — он же без вшитого payload.
                // Папку, где лежит exe (часто «Загрузки»), не копируем: там чужие файлы
                std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
                let target = folder.join(UNINSTALLER_NAME);
                if let Some(loc) = self.embedded_location()? {
                    return embedded::copy_bare_installer(&loc, &target).map_err(|e| e.to_string());
                }
                match self.installer_exe().filter(|p| p.is_file()) {
                    Some(exe) => std::fs::copy(exe, target).map(|_| ()).map_err(|e| e.to_string()),
                    None => Ok(()),
                }
            }
        }
    }

    // ------------------------------------------------------------------ установка

    /// Полная установка (в фоновом потоке). Ошибка уже после восстановления прежней
    /// версии; её сообщение можно показать человеку.
    pub fn install(&mut self, options: &InstallOptions, progress: &dyn Fn(Progress)) -> Result<(), InstallError> {
        let report = |percent: i32, stage: &str, file: Option<&str>| progress(Progress { percent, stage: Some(stage.into()), file: file.map(String::from) });
        if options.folder.trim().is_empty() {
            return Err(fail(t("Не указана папка установки.", "The installation folder is not specified."), true));
        }
        let target = std::path::absolute(options.folder.trim())
            .map_err(|e| fail(tf!("Путь установки некорректен: {e}", "The installation path is invalid: {e}"), true))?;

        report(-1, t("Проверка системы…", "Checking the system…"), None);
        let mut problems = requirements::os_problems(sys::os_build());
        problems.extend(requirements::folder_problems(&target.to_string_lossy(), self.required_mb * 1024 * 1024, sys::free_space));
        if !problems.is_empty() {
            return Err(fail(problems.join("\n"), true));
        }
        if let Err(e) = std::fs::create_dir_all(&target) {
            return Err(fail(tf!("Не удалось создать папку:\n{}\n\n{e}", "Could not create the folder:\n{}\n\n{e}", target.display()), true));
        }
        if !sys::is_writable(&target, true) {
            return Err(fail(
                tf!(
                    "Нет прав на запись в папку:\n{}\n\nВыберите другую папку или запустите установщик от имени администратора.",
                    "No permission to write to the folder:\n{}\n\nChoose another folder or run the installer as administrator.",
                    target.display()
                ),
                true,
            ));
        }

        // Прошлый запуск мог оборваться посреди замены файлов
        report(-1, t("Проверка прошлой установки…", "Checking the previous installation…"), None);
        recover_incomplete(&target);

        if self.o.close_running_app {
            report(-1, t("Завершение запущенного приложения…", "Closing the running app…"), None);
            if !sys::close_running_app(&target.join("EditorHelper.exe"), 5000) {
                return Err(fail(
                    t(
                        "Editor Helper сейчас запущен и не закрывается. Закройте приложение и повторите установку.",
                        "Editor Helper is running and does not close. Close the app and try the installation again.",
                    ),
                    true,
                ));
            }
        }

        // счётчик: две установки в одном процессе не должны получить одну папку
        static RUNS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let run = RUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let temp = std::env::temp_dir().join(format!("EditorHelper-Setup-{}-{}-{run}", std::process::id(), nanos()));
        let staging = target.join(STAGING_DIR);
        let before = if options.register { self.find_existing() } else { None };
        self.created_shortcuts.clear();
        let mut committing = false;

        let result = self.run(&target, &temp, &staging, options, &mut committing, &report);
        let _ = std::fs::remove_dir_all(&temp);
        match result {
            Ok(()) => Ok(()),
            Err(e) if committing => {
                // Замена началась: старые файлы частично в .eh-rollback — возвращаем
                let restored = try_rollback(&target);
                if options.register {
                    self.undo_registration(before.as_ref());
                }
                Err(fail(describe_failure(&e, restored), restored))
            }
            Err(e) => {
                // До замены рабочая папка не менялась
                let _ = std::fs::remove_dir_all(&staging);
                Err(fail(describe_failure(&e, true), true))
            }
        }
    }

    fn run(
        &mut self,
        target: &Path,
        temp: &Path,
        staging: &Path,
        options: &InstallOptions,
        committing: &mut bool,
        report: &dyn Fn(i32, &str, Option<&str>),
    ) -> Result<(), String> {
        report(-1, t("Распаковка файлов установки…", "Unpacking the installation files…"), None);
        self.extract_payload(temp)?;
        self.validate_payload(temp)?;
        self.checkpoint("extracted")?;

        self.add_uninstaller(temp)?;
        let manifest = Manifest::build(temp, &self.o.version).map_err(|e| e.to_string())?;
        self.required_mb = self.required_mb.max(manifest.files.iter().map(|f| f.size).sum::<u64>() / 1024 / 1024 * 2);

        stage_files(temp, staging, &manifest, report)?;
        self.checkpoint("staged")?;

        let previous = Manifest::load(target);
        *committing = true;
        self.commit(target, staging, &manifest, previous.as_ref(), report)?;
        self.checkpoint("committed")?;
        self.installed_folder = Some(target.to_path_buf());

        if options.register {
            report(-1, t("Регистрация в системе…", "Registering in the system…"), None);
            self.create_shortcuts(target, options);
            sys::register_uninstall(&self.o.registry_key, target, &self.o.version)?;
        }
        self.checkpoint("registered")?;

        manifest.save(target).map_err(|e| e.to_string())?;
        mark_committed(target).map_err(|e| e.to_string())?;
        finish_cleanup(target);
        report(100, t("Готово", "Done"), None);
        Ok(())
    }

    fn commit(
        &self,
        target: &Path,
        staging: &Path,
        manifest: &Manifest,
        previous: Option<&Manifest>,
        report: &dyn Fn(i32, &str, Option<&str>),
    ) -> Result<(), String> {
        let rollback = target.join(ROLLBACK_DIR);
        let _ = std::fs::remove_dir_all(&rollback);
        std::fs::create_dir_all(&rollback).map_err(|e| e.to_string())?;

        let new_files: Vec<String> = manifest.files.iter().map(|f| f.path.clone()).collect();
        let new_set: HashSet<String> = new_files.iter().map(|p| p.to_lowercase()).collect();
        // Файлы прошлой версии, которых нет в новой, уходят: иначе копится мусор
        let stale: Vec<String> =
            previous.map(|p| p.files.iter().map(|f| f.path.clone()).filter(|p| !new_set.contains(&p.to_lowercase())).collect()).unwrap_or_default();

        let mut journal = Journal { state: "backing-up".into(), new: new_files.clone(), old: stale.clone() };
        write_journal(target, &journal).map_err(|e| e.to_string())?;
        report(90, t("Замена файлов…", "Replacing files…"), None);

        // Шаг 1: всё, что лежит на местах новых и устаревших файлов, — в rollback
        for rel in new_files.iter().chain(stale.iter()) {
            let current = path_safe::combine(target, rel)?;
            if !current.is_file() {
                continue;
            }
            let backup = path_safe::combine(&rollback, rel)?;
            std::fs::create_dir_all(backup.parent().unwrap()).map_err(|e| e.to_string())?;
            std::fs::rename(&current, &backup).map_err(|e| format!("{rel}: {e}"))?;
        }
        self.checkpoint("backed-up")?;

        journal.state = "placing".into();
        write_journal(target, &journal).map_err(|e| e.to_string())?;

        // Шаг 2: новые файлы встают на место — переименования в пределах тома
        let count = new_files.len().max(1);
        for (i, rel) in new_files.iter().enumerate() {
            self.checkpoint(&format!("placing:{rel}"))?;
            let from = path_safe::combine(staging, rel)?;
            let to = path_safe::combine(target, rel)?;
            std::fs::create_dir_all(to.parent().unwrap()).map_err(|e| e.to_string())?;
            std::fs::rename(&from, &to).map_err(|e| format!("{rel}: {e}"))?;
            report(90 + ((i + 1) * 9 / count) as i32, t("Замена файлов…", "Replacing files…"), None);
        }
        // Пустые папки от убранных файлов прошлой версии
        for rel in &stale {
            let mut dir = path_safe::combine(target, rel)?.parent().map(Path::to_path_buf);
            while let Some(d) = dir.filter(|d| d.as_path() != target) {
                if std::fs::remove_dir(&d).is_err() {
                    break;
                }
                dir = d.parent().map(Path::to_path_buf);
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------------ ярлыки и реестр

    fn create_shortcuts(&mut self, target: &Path, options: &InstallOptions) {
        let exe = target.join("EditorHelper.exe");
        let uninstaller = target.join("uninstall").join(UNINSTALLER_NAME);
        let mut wanted: Vec<(PathBuf, &Path, &str)> = vec![];
        if options.desktop_shortcut {
            wanted.push((self.desktop_dir().join("Editor Helper.lnk"), &exe, ""));
        }
        if options.start_menu_shortcut {
            let menu = self.start_menu_dir().join("Editor Helper");
            let _ = std::fs::create_dir_all(&menu);
            wanted.push((menu.join("Editor Helper.lnk"), &exe, ""));
            wanted.push((menu.join("Удалить Editor Helper.lnk"), &uninstaller, "--uninstall"));
        }
        // Ярлык не критичен: приложение установлено, запустить его можно из папки
        for (lnk, to, args) in wanted {
            let existed = lnk.exists();
            if let Some(dir) = lnk.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if sys::create_shortcut(&lnk, to, target, args, "Editor Helper — creative workspace").is_ok() && !existed {
                self.created_shortcuts.push(lnk);
            }
        }
    }

    /// После отката запись «Программ и компонентов» снова описывает прежнюю версию.
    fn undo_registration(&mut self, before: Option<&sys::Registered>) {
        match before {
            Some(b) => {
                let _ = sys::register_uninstall(&self.o.registry_key, &b.folder, &b.version);
            }
            None => sys::delete_registration(&self.o.registry_key),
        }
        for lnk in self.created_shortcuts.drain(..) {
            let _ = std::fs::remove_file(lnk);
        }
    }
}

fn describe_failure(e: &str, restored: bool) -> String {
    tf!(
        "Установка не завершена: {e}\n\n{}",
        "The installation was not completed: {e}\n\n{}",
        if restored {
            t(
                "Прежняя версия возвращена на место, приложение продолжит работать как раньше.",
                "The previous version was put back, the app will keep working as before.",
            )
        } else {
            t(
                "Не удалось полностью вернуть прежнюю версию. Запустите установщик ещё раз: он дочистит и восстановит файлы.",
                "The previous version could not be fully restored. Run the installer again: it will clean up and restore the files.",
            )
        }
    )
}

/// Копия во временную папку внутри целевой с проверкой каждого файла по SHA-256.
fn stage_files(source: &Path, staging: &Path, manifest: &Manifest, report: &dyn Fn(i32, &str, Option<&str>)) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(staging);
    std::fs::create_dir_all(staging).map_err(|e| e.to_string())?;
    let total = manifest.files.iter().map(|f| f.size).sum::<u64>().max(1);
    let total_mb = total as f64 / 1024.0 / 1024.0;
    let mut done = 0u64;
    for file in &manifest.files {
        let from = path_safe::combine(source, &file.path)?;
        let to = path_safe::combine(staging, &file.path)?;
        std::fs::create_dir_all(to.parent().unwrap()).map_err(|e| e.to_string())?;
        report(
            (done * 90 / total) as i32,
            &tf!("Копирование файлов… {:.1} из {total_mb:.1} МБ", "Copying files… {:.1} of {total_mb:.1} MB", done as f64 / 1024.0 / 1024.0),
            Some(&file.path),
        );
        copy_with_retry(&from, &to)?;
        // Битая копия (диск, антивирус) не должна заменить рабочие файлы
        let (size, sha) = manifest::hash_file(&to).map_err(|e| e.to_string())?;
        if size != file.size || !sha.eq_ignore_ascii_case(&file.sha256) {
            return Err(tf!("Файл {} скопирован с ошибкой.", "The file {} was copied with an error.", file.path));
        }
        done += file.size;
    }
    Ok(())
}

/// Антивирус или кэш Windows иногда держат файл долю секунды.
fn copy_with_retry(from: &Path, to: &Path) -> Result<(), String> {
    let mut attempt = 1;
    loop {
        match std::fs::copy(from, to) {
            Ok(_) => return Ok(()),
            Err(_) if attempt < 3 => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(400));
            }
            Err(e) => return Err(format!("{}: {e}", from.display())),
        }
    }
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let dest = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &dest)?;
        } else {
            std::fs::copy(entry.path(), dest)?;
        }
    }
    Ok(())
}

fn nanos() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
}

// ------------------------------------------------------------------ журнал и откат

fn write_journal(target: &Path, journal: &Journal) -> std::io::Result<()> {
    let path = target.join(JOURNAL_FILE);
    let tmp = target.join(format!("{JOURNAL_FILE}.tmp"));
    std::fs::write(&tmp, serde_json::to_string(journal).map_err(std::io::Error::other)?)?;
    std::fs::rename(&tmp, &path)
}

fn read_journal(target: &Path) -> Option<Journal> {
    let text = std::fs::read_to_string(target.join(JOURNAL_FILE)).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

fn mark_committed(target: &Path) -> std::io::Result<()> {
    let mut j = read_journal(target).unwrap_or_default();
    j.state = "committed".into();
    write_journal(target, &j)
}

/// Удаление папки с повторами: только что записанные файлы Windows (антивирус, индексатор)
/// может держать долю секунды — с первой попытки папка иногда оставалась.
fn remove_dir_retry(dir: &Path) {
    for attempt in 0..20 {
        match std::fs::remove_dir_all(dir) {
            Ok(()) => return,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) if attempt < 19 => std::thread::sleep(std::time::Duration::from_millis(100)),
            Err(_) => return,
        }
    }
}

pub fn finish_cleanup(target: &Path) {
    remove_dir_retry(&target.join(STAGING_DIR));
    remove_dir_retry(&target.join(ROLLBACK_DIR));
    let _ = std::fs::remove_file(target.join(JOURNAL_FILE));
    let _ = std::fs::remove_file(target.join(format!("{JOURNAL_FILE}.tmp")));
}

/// Прошлый установщик оборвался (питание, убитый процесс): завершённую установку
/// чистим, незавершённую откатываем к прежней версии.
pub fn recover_incomplete(target: &Path) {
    let journal = read_journal(target);
    let leftovers = target.join(ROLLBACK_DIR).exists() || target.join(STAGING_DIR).exists();
    match journal {
        None => {
            // Журнала нет, а rollback есть: оборвались сразу после его создания
            if leftovers {
                let _ = restore_from_rollback(target, None);
            }
        }
        Some(j) if j.state != "committed" => {
            let _ = restore_from_rollback(target, Some(&j));
        }
        Some(_) => {}
    }
    finish_cleanup(target);
}

fn try_rollback(target: &Path) -> bool {
    match restore_from_rollback(target, read_journal(target).as_ref()) {
        Ok(()) => {
            finish_cleanup(target);
            true
        }
        Err(_) => false,
    }
}

/// Прежние файлы — из rollback на места. При «placing» ещё убираются уже положенные
/// новые файлы, у которых прежней версии не было.
fn restore_from_rollback(target: &Path, journal: Option<&Journal>) -> Result<(), String> {
    let rollback = target.join(ROLLBACK_DIR);
    let mut restored = HashSet::new();
    if rollback.is_dir() {
        let mut files = vec![];
        list_files(&rollback, &rollback, &mut files).map_err(|e| e.to_string())?;
        for rel in files {
            let from = path_safe::combine(&rollback, &rel)?;
            let to = path_safe::combine(target, &rel)?;
            std::fs::create_dir_all(to.parent().unwrap()).map_err(|e| e.to_string())?;
            std::fs::rename(&from, &to).map_err(|e| format!("{rel}: {e}"))?;
            restored.insert(rel.to_lowercase());
        }
    }
    if let Some(j) = journal.filter(|j| j.state == "placing") {
        for rel in &j.new {
            if restored.contains(&rel.to_lowercase()) {
                continue;
            }
            if let Ok(placed) = path_safe::combine(target, rel) {
                if placed.is_file() {
                    std::fs::remove_file(&placed).map_err(|e| format!("{rel}: {e}"))?;
                }
            }
        }
    }
    Ok(())
}

fn list_files(root: &Path, dir: &Path, out: &mut Vec<String>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            list_files(root, &entry.path(), out)?;
        } else {
            out.push(path_safe::normalize(&entry.path().strip_prefix(root).map_err(std::io::Error::other)?.to_string_lossy()));
        }
    }
    Ok(())
}
