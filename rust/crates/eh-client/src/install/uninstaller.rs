//! Единое удаление для всех ресурсов. Способ выбирается по тому, что известно о версии,
//! а не по названию программы:
//!
//! 1. **Файлы, поставленные Editor Helper** (плагин, скрипт, расширение, portable): удаляются
//!    ровно файлы из журнала установки (`ledger`), затем — только пустые папки, которые
//!    Editor Helper создал сам. Папка редактора, соседние плагины и данные пользователя не
//!    трогаются. Если писали с правами администратора — удаляет процесс через UAC, который
//!    сам заново проверяет, что каждый путь лежит в разрешённых папках.
//! 2. **Деинсталлятор программы**, записанный ей самой в «Установленных приложениях»
//!    Windows (UninstallString), или Windows Installer (`msiexec /x {код продукта}`).
//!    Команда берётся из реестра Windows, не из каталога и не из Telegram; запускается через
//!    оболочку без командного интерпретатора, права — как попросит сам деинсталлятор (UAC).
//! 3. Иначе — «Автоматическое удаление недоступно»: открыть папку или параметры Windows.
//!
//! Если деинсталлятора нет или он не справился, приложение предлагает ручное удаление
//! (`manual_uninstall`) — только после отдельного предупреждения и перечня пунктов.
//!
//! Программа считается удалённой только после повторной проверки: завершение
//! деинсталлятора само ничего не доказывает.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};

use crate::cancel::CancelFlag;
use crate::card_versions::contains_whole;
use crate::install::detector::{split_version, InstallState};
use crate::install::installer::{InstallContext, InstallStage, InstallStatus, Progress};
use crate::install::ledger::InstalledRecord;
use crate::model::Resource;
use crate::lang::t;
use crate::platform::registry::UninstallEntry;
use crate::tf;

pub const DELETE_FLAG: &str = "--eh-delete-worker";
/// Ответ деинсталлятора, когда пользователь закрыл окно UAC: это его решение, а не сбой,
/// и ручное удаление после него не предлагается.
pub fn uac_cancelled() -> &'static str {
    t("Удаление отменено в окне контроля учётных записей (UAC).", "The removal was cancelled in the User Account Control (UAC) window.")
}

/// Запуск деинсталлятора: EXE, параметры, «уже удалено?», статус, отмена ожидания.
pub type RunUninstaller = Arc<
    dyn Fn(PathBuf, String, Arc<dyn Fn() -> bool + Send + Sync>, Arc<dyn Fn(&str) + Send + Sync>, CancelFlag) -> BoxFuture<'static, Result<Option<i32>, String>>
        + Send
        + Sync,
>;
/// Удаление файлов и пустых папок с правами администратора.
pub type DeleteElevated = Arc<dyn Fn(Vec<PathBuf>, Vec<PathBuf>) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;

/// Внешнее для удаления — подменяется в тестах.
#[derive(Clone)]
pub struct UninstallHooks {
    pub run: RunUninstaller,
    /// Полные пути EXE запущенных процессов
    pub running_images: Arc<dyn Fn() -> Vec<PathBuf> + Send + Sync>,
    pub delete_elevated: DeleteElevated,
    /// Сколько ждать исчезновения записи после закрытия деинсталлятора
    pub settle: Duration,
}

impl Default for UninstallHooks {
    fn default() -> Self {
        UninstallHooks {
            run: Arc::new(|exe, params, removed, status, cancel| {
                Box::pin(async move {
                    let done = move || removed();
                    let st = move |s: &str| status(s);
                    crate::install::runner::run_command(&exe, &params, &done, &st, &cancel).await.map_err(|e| match e {
                        crate::platform::process::LaunchError::UacCancelled => uac_cancelled().to_string(),
                        other if crate::lang::english() => other.to_string().replace("the installer", "the uninstaller"),
                        other => other.to_string().replace("установщик", "деинсталлятор"),
                    })
                })
            }),
            running_images: Arc::new(crate::platform::process::running_images),
            delete_elevated: Arc::new(|files, dirs| Box::pin(delete_elevated(files, dirs))),
            settle: Duration::from_secs(20),
        }
    }
}

/// Как удалить версию.
#[derive(Debug, Clone, PartialEq)]
pub enum Method {
    /// Файлы, которые поставил Editor Helper
    Files { files: Vec<PathBuf>, dirs: Vec<PathBuf>, root: Option<PathBuf>, elevated: bool, portable: bool },
    /// Деинсталлятор из «Установленных приложений»
    Windows { entry: String, version: Option<String>, exe: PathBuf, params: String, msi: bool, per_user: bool },
    /// Безопасного способа нет
    Unavailable { reason: String, folder: Option<PathBuf> },
}

#[derive(Debug, Clone, PartialEq)]
pub struct UninstallPlan {
    pub title: String,
    pub method: Method,
}

impl UninstallPlan {
    pub fn available(&self) -> bool {
        !matches!(self.method, Method::Unavailable { .. })
    }

    /// Что будет удалено — для окна подтверждения.
    pub fn describe(&self) -> String {
        match &self.method {
            Method::Files { files, dirs, root, elevated, portable } => {
                let mut s = if *portable {
                    tf!("Будут удалены файлы portable-версии «{}» ({}).", "The files of the portable version “{}” will be removed ({}).", self.title, files.len())
                } else {
                    tf!("Будут удалены файлы «{}», которые поставил Editor Helper ({}).", "The files of “{}” that Editor Helper installed will be removed ({}).", self.title, files.len())
                };
                if let Some(r) = root {
                    s += &tf!("\nПапка: {}", "\nFolder: {}", r.display());
                }
                for f in files.iter().take(4) {
                    s += &format!("\n• {}", f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
                }
                if files.len() > 4 {
                    s += &tf!("\n• и ещё {}", "\n• and {} more", files.len() - 4);
                }
                if !dirs.is_empty() {
                    s += t(
                        "\nПапки, созданные при установке, удалятся, только если в них ничего не осталось.",
                        "\nFolders created during installation are removed only if nothing is left in them.",
                    );
                }
                s += t("\nДругие файлы, проекты и настройки не затрагиваются.", "\nOther files, projects and settings are not affected.");
                if *elevated {
                    s += t("\nПапка защищена: Windows попросит подтвердить права администратора.", "\nThe folder is protected: Windows will ask to confirm administrator rights.");
                }
                s
            }
            Method::Windows { entry, version, exe, msi, .. } => {
                // «AutoFix 1.0» с версией «1.0» — номер уже в названии
                let what = match version {
                    Some(v) if !entry.contains(v.as_str()) => format!("{entry} {v}"),
                    _ => entry.clone(),
                };
                let how = if *msi {
                    t("Удаление выполнит установщик Windows (Windows Installer).", "Windows Installer will perform the removal.").to_string()
                } else {
                    tf!("Будет запущен деинсталлятор программы:\n{}", "The program's uninstaller will be launched:\n{}", exe.display())
                };
                tf!(
                    "Программа «{}» будет удалена её собственным деинсталлятором.\n{}\n\nСледуйте его окну: он может спросить, сохранить ли настройки. Если Windows попросит права администратора — это запрос самого деинсталлятора.",
                    "“{}” will be removed by its own uninstaller.\n{}\n\nFollow its window: it may ask whether to keep settings. If Windows asks for administrator rights, that is the uninstaller's own request.",
                    what,
                    how
                )
            }
            Method::Unavailable { reason, .. } => reason.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct UninstallOutcome {
    pub removed: bool,
    pub message: String,
    /// Деинсталлятор не запустился или закрылся, а программа осталась
    pub fallback: bool,
}

// ------------------------------------------------------------------ план

fn record_for(ctx: &InstallContext, variant: &Resource) -> Option<InstalledRecord> {
    ctx.ledger.get(&variant.id)
}

/// Запись «Установленных приложений» для версии: по запомненному или заданному имени,
/// а для программы с главным EXE — по папке установки.
pub fn find_entry(ctx: &InstallContext, variant: &Resource, several: bool) -> Option<UninstallEntry> {
    let entries = ctx.system.uninstall_details();
    let rules = ctx.detection.rules_for(variant, several);
    let recorded = record_for(ctx, variant).and_then(|r| r.uninstall_name);
    let name = recorded.or_else(|| rules.as_ref().and_then(|r| r.uninstall_name.clone())).map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
    if let Some(name) = name {
        let lower = name.to_lowercase();
        let wanted_version = variant.package.as_ref().and_then(|p| p.version.clone());
        let mut hits: Vec<&UninstallEntry> =
            entries.iter().filter(|e| contains_whole(&e.name, &name) || e.name.to_lowercase() == lower).collect();
        if hits.is_empty() {
            // «Topaz Photo AI 4.0.4»: название без версии, версия — отдельным полем
            if let Some((base, v)) = split_version(&name) {
                hits = entries.iter().filter(|e| contains_whole(&e.name, base) && crate::install::detector::same_version(e.version.as_deref(), v)).collect();
            }
        }
        // Несколько записей — та, что совпадает по версии
        let best = hits
            .iter()
            .find(|e| wanted_version.as_deref().is_some_and(|v| e.version.as_deref() == Some(v) || e.name.contains(v)))
            .or(hits.first())
            .map(|e| (*e).clone());
        if best.is_some() {
            return best;
        }
    }
    // Программа с главным EXE из карточки: запись, чья папка содержит этот EXE
    let exe = rules.and_then(|r| r.exe_path).map(|p| p.trim().to_string()).filter(|p| !p.is_empty())?;
    let paths = ctx.system.expand(&exe);
    entries.into_iter().find(|e| {
        paths.iter().any(|p| {
            e.icon_exe.as_ref().is_some_and(|i| i.to_string_lossy().eq_ignore_ascii_case(&p.to_string_lossy()))
                || e.location.as_ref().is_some_and(|l| !l.as_os_str().is_empty() && p.starts_with(l))
        })
    })
}

fn is_guid(s: &str) -> bool {
    let t = s.trim();
    t.len() == 38
        && t.starts_with('{')
        && t.ends_with('}')
        && t[1..37].chars().enumerate().all(|(i, c)| if [8, 13, 18, 23].contains(&i) { c == '-' } else { c.is_ascii_hexdigit() })
}

fn system32() -> PathBuf {
    PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into())).join("System32")
}

/// Команда удаления из записи Windows: (EXE, параметры, MSI). Только существующий
/// исполняемый файл по полному пути, msiexec с кодом продукта или rundll32 из System32.
pub fn command_for(entry: &UninstallEntry, exists: &dyn Fn(&Path) -> bool) -> Result<(PathBuf, String, bool), String> {
    let raw = entry.uninstall_string.as_deref().map(str::trim).unwrap_or("");
    let lower = raw.to_lowercase();
    // Windows Installer: код продукта — имя ключа или из строки
    let product = if is_guid(&entry.key) {
        Some(entry.key.clone())
    } else {
        raw.find('{').and_then(|i| raw.get(i..i + 38)).filter(|g| is_guid(g)).map(str::to_string)
    };
    if entry.windows_installer || lower.starts_with("msiexec") || lower.contains("\\msiexec.exe") {
        let Some(code) = product else { return Err(t("в записи Windows Installer нет кода продукта", "the Windows Installer entry has no product code").into()) };
        return Ok((system32().join("msiexec.exe"), format!("/x {code}"), true));
    }
    if raw.is_empty() {
        return Err(t("программа не записала команду удаления", "the program did not register an uninstall command").into());
    }
    let (exe, params) = if let Some(rest) = raw.strip_prefix('"') {
        let end = rest.find('"').ok_or(t("команда удаления записана с ошибкой", "the uninstall command is malformed"))?;
        (rest[..end].to_string(), rest[end + 1..].trim().to_string())
    } else if let Some(i) = lower.find(".exe") {
        (raw[..i + 4].to_string(), raw[i + 4..].trim().to_string())
    } else {
        return Err(t("команда удаления не указывает на EXE", "the uninstall command does not point to an EXE").into());
    };
    let exe_path = PathBuf::from(crate::platform::registry::expand_env(exe.trim()));
    // rundll32 без пути — системный
    if exe_path.components().count() == 1 && exe_path.to_string_lossy().eq_ignore_ascii_case("rundll32.exe") {
        return Ok((system32().join("rundll32.exe"), params, false));
    }
    if !exe_path.is_absolute() {
        return Err(tf!("деинсталлятор указан без полного пути: {}", "the uninstaller is given without a full path: {}", exe));
    }
    if !exe_path.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) {
        return Err(t("деинсталлятор — не EXE", "the uninstaller is not an EXE").into());
    }
    if !exists(&exe_path) {
        return Err(tf!("деинсталлятор не найден: {}", "the uninstaller was not found: {}", exe_path.display()));
    }
    Ok((exe_path, params, false))
}

/// Как удалить версию ресурса на этом компьютере.
pub fn plan(ctx: &InstallContext, variant: &Resource, several: bool) -> UninstallPlan {
    let title = variant.title.clone();
    let unavailable = |reason: String, folder: Option<PathBuf>| UninstallPlan { title: title.clone(), method: Method::Unavailable { reason, folder } };
    // 1. Записанное при установке через Editor Helper
    if let Some(rec) = record_for(ctx, variant) {
        if (rec.method == "copy" || rec.method == "portable") && !rec.files.is_empty() {
            return UninstallPlan {
                title,
                method: Method::Files { files: rec.files, dirs: rec.dirs, root: rec.root, elevated: rec.elevated, portable: rec.method == "portable" },
            };
        }
    }
    // 2. Деинсталлятор из «Установленных приложений»
    if let Some(entry) = find_entry(ctx, variant, several) {
        let exists = |p: &Path| ctx.system.file_exists(p);
        return match command_for(&entry, &exists) {
            Ok((exe, params, msi)) => UninstallPlan {
                title,
                method: Method::Windows { entry: entry.name.clone(), version: entry.version.clone(), exe, params, msi, per_user: entry.per_user },
            },
            Err(why) => unavailable(
                tf!(
                    "Автоматическое удаление недоступно: {}. Удалите «{}» в параметрах Windows → «Установленные приложения».",
                    "Automatic removal is not available: {}. Remove “{}” in Windows Settings → “Installed apps”.",
                    why,
                    entry.name
                ),
                entry.location.clone(),
            ),
        };
    }
    // 3. Плагин, поставленный до появления журнала: известны только главные файлы
    if let Some(rules) = ctx.detection.rules_for(variant, several) {
        let files: Vec<PathBuf> = rules.files.iter().flat_map(|f| ctx.system.expand(f)).filter(|p| ctx.system.file_exists(p)).collect();
        if !files.is_empty() && ctx.detection.remembered(&variant.id).is_some_and(|v| v.starts_with("files:")) {
            let elevated = files.iter().any(|f| f.parent().is_some_and(crate::install::copier::needs_elevation));
            return UninstallPlan { title, method: Method::Files { files, dirs: vec![], root: None, elevated, portable: false } };
        }
        if let Some(exe) = rules.exe_path.as_deref().filter(|_| ctx.detection.remembered(&variant.id).is_some_and(|v| v.starts_with("exe:"))) {
            let folder = PathBuf::from(exe).parent().map(Path::to_path_buf);
            return unavailable(
                t(
                    "Автоматическое удаление недоступно: эта portable-версия поставлена прежней версией Editor Helper, и список её файлов неизвестен. Откройте папку и удалите её вручную.",
                    "Automatic removal is not available: this portable version was installed by an earlier version of Editor Helper, and the list of its files is unknown. Open the folder and remove it manually.",
                )
                .into(),
                folder,
            );
        }
    }
    unavailable(
        t(
            "Автоматическое удаление недоступно: стандартный деинсталлятор не найден — программа не записала себя в «Установленные приложения» Windows.",
            "Automatic removal is not available: the standard uninstaller was not found — the program did not register itself in Windows “Installed apps”.",
        )
        .into(),
        None,
    )
}

// ------------------------------------------------------------------ удаление

fn status(progress: &Progress, stage: InstallStage, text: impl Into<String>) {
    progress(InstallStatus::new(stage, text));
}

fn finish(progress: &Progress, removed: bool, message: impl Into<String>) -> UninstallOutcome {
    let m = message.into();
    progress(InstallStatus { stage: if removed { InstallStage::Removed } else { InstallStage::Failed }, text: m.clone(), percent: removed.then_some(100.0), detail: None });
    UninstallOutcome { removed, message: m, fallback: false }
}

/// Неудача деинсталлятора, после которой можно предложить ручное удаление.
fn failed_uninstaller(progress: &Progress, message: impl Into<String>) -> UninstallOutcome {
    UninstallOutcome { fallback: true, ..finish(progress, false, message) }
}

/// Запущенная программа, которая держит удаляемые файлы: EXE лежит в папке, внутри которой
/// эти файлы (portable — сама программа, плагин — редактор, в чьей папке он стоит).
pub fn blocking_process(files: &[PathBuf], images: &[PathBuf]) -> Option<PathBuf> {
    let lower = |p: &Path| p.to_string_lossy().to_lowercase();
    images
        .iter()
        .find(|img| {
            let Some(dir) = img.parent() else { return false };
            // Корень диска или системные папки — не «папка программы»
            if dir.components().count() <= 2 || lower(dir).contains("\\windows\\") {
                return false;
            }
            let d = format!("{}\\", lower(dir).trim_end_matches('\\'));
            files.iter().any(|f| lower(f).starts_with(&d))
        })
        .cloned()
}

fn remove_files(files: &[PathBuf], dirs: &[PathBuf]) -> Result<(), (std::io::ErrorKind, String)> {
    for f in files {
        match std::fs::remove_file(f) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err((e.kind(), format!("«{}»: {e}", f.display()))),
        }
    }
    for d in dirs {
        // Только пустая папка: всё чужое внутри остаётся вместе с ней
        let _ = std::fs::remove_dir(d);
    }
    Ok(())
}

/// Удалить версию по плану. Подтверждение пользователя — до вызова (окно приложения).
pub async fn uninstall(ctx: &InstallContext, variant: &Resource, several: bool, plan: &UninstallPlan, progress: Progress, cancel: CancelFlag) -> UninstallOutcome {
    let check = {
        let (det, sys, inv, res) = (ctx.detection.clone(), ctx.system.clone(), ctx.invalidate.clone(), variant.clone());
        move || {
            inv();
            det.detect(&res, several, sys.as_ref()).state
        }
    };
    match &plan.method {
        Method::Unavailable { reason, .. } => finish(&progress, false, reason.clone()),
        Method::Files { files, dirs, elevated, .. } => {
            status(&progress, InstallStage::Uninstalling, t("Проверка, не запущена ли программа", "Checking whether the program is running"));
            let images = (ctx.uninstall.running_images)();
            if let Some(p) = blocking_process(files, &images) {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                return finish(&progress, false, tf!("Файлы заняты: работает «{}». Закройте программу и повторите удаление.", "The files are in use: “{}” is running. Close the program and try again.", name));
            }
            status(&progress, InstallStage::Uninstalling, t("Удаление файлов", "Removing files"));
            let (f, d) = (files.clone(), dirs.clone());
            let attempt = tokio::task::spawn_blocking(move || remove_files(&f, &d)).await.unwrap_or(Err((std::io::ErrorKind::Other, t("удаление прервано", "the removal was interrupted").into())));
            let result = match attempt {
                Ok(()) => Ok(()),
                Err((std::io::ErrorKind::PermissionDenied, _)) if *elevated || files.iter().any(|f| f.parent().is_some_and(crate::install::copier::needs_elevation)) => {
                    status(&progress, InstallStage::Uninstalling, t("Удаление файлов с правами администратора", "Removing files with administrator rights"));
                    (ctx.uninstall.delete_elevated)(files.clone(), dirs.clone()).await
                }
                Err((std::io::ErrorKind::PermissionDenied, m)) => Err(tf!("нет доступа к файлу {}. Возможно, его держит запущенная программа", "no access to the file {}. A running program may be holding it", m)),
                Err((_, m)) => Err(m),
            };
            if let Err(m) = result {
                return finish(&progress, false, tf!("Не удалось удалить: {}", "Could not remove: {}", m));
            }
            status(&progress, InstallStage::Checking, t("Проверка удаления", "Verifying removal"));
            let left: Vec<&PathBuf> = files.iter().filter(|f| f.exists()).collect();
            if !left.is_empty() {
                return finish(&progress, false, tf!("Удалены не все файлы: осталось {} (например, {}).", "Not all files were removed: {} left (for example, {}).", left.len(), left[0].display()));
            }
            let state = check();
            if state == InstallState::Installed {
                return finish(&progress, false, t("Файлы удалены, но программа по-прежнему обнаруживается. Проверьте её вручную.", "The files were removed, but the program is still detected. Check it manually."));
            }
            ctx.ledger.remove(&variant.id);
            ctx.detection.forget(&variant.id);
            finish(&progress, true, t("Удалено", "Removed"))
        }
        Method::Windows { exe, params, .. } => {
            status(&progress, InstallStage::Uninstalling, t("Запуск деинсталлятора", "Starting the uninstaller"));
            let removed_probe: Arc<dyn Fn() -> bool + Send + Sync> = {
                let c = check.clone();
                Arc::new(move || c() != InstallState::Installed)
            };
            let pr = progress.clone();
            let st: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(move |t: &str| pr(InstallStatus::new(InstallStage::Uninstalling, t)));
            let code = match (ctx.uninstall.run)(exe.clone(), params.clone(), removed_probe, st, cancel.clone()).await {
                Ok(c) => c,
                Err(m) if m == uac_cancelled() => return finish(&progress, false, m),
                Err(m) => return failed_uninstaller(&progress, m),
            };
            if cancel.is_cancelled() {
                progress(InstallStatus::new(
                    InstallStage::Cancelled,
                    t("Ожидание деинсталлятора прекращено. Если он ещё работает, дождитесь его окна.", "Stopped waiting for the uninstaller. If it is still running, wait for its window."),
                ));
                return UninstallOutcome { removed: false, message: t("Ожидание прекращено.", "Stopped waiting.").into(), fallback: false };
            }
            // Запись исчезает не мгновенно: немного подождать и проверить снова
            status(&progress, InstallStage::Checking, t("Проверка удаления", "Verifying removal"));
            let deadline = Instant::now() + ctx.uninstall.settle;
            let mut state = check();
            while state == InstallState::Installed && Instant::now() < deadline && !cancel.is_cancelled() {
                tokio::time::sleep(Duration::from_millis(500).min(ctx.uninstall.settle)).await;
                state = check();
            }
            if state == InstallState::Installed {
                let why = match code {
                    Some(c) if c != 0 => tf!(" (код выхода {})", " (exit code {})", c),
                    _ => String::new(),
                };
                return failed_uninstaller(
                    &progress,
                    tf!("Деинсталлятор закрылся{}, но программа всё ещё установлена: удаление отменено или не удалось.", "The uninstaller closed{}, but the program is still installed: the removal was cancelled or failed.", why),
                );
            }
            ctx.ledger.remove(&variant.id);
            ctx.detection.forget(&variant.id);
            finish(&progress, true, t("Удалено", "Removed"))
        }
    }
}

// ------------------------------------------------------------------ удаление с правами администратора

#[derive(Debug, Serialize, Deserialize)]
pub struct DeleteJob {
    pub files: Vec<PathBuf>,
    pub dirs: Vec<PathBuf>,
    /// Язык сообщений: процесс с правами администратора не знает настроек приложения
    #[serde(default)]
    pub english: bool,
}

/// Задание для процесса с правами администратора: только файлы (не папки целиком) внутри
/// разрешённых папок редакторов; папки — только пустые и тоже внутри них.
pub fn validate_delete_job(job: &DeleteJob, roots: &[PathBuf]) -> Result<(), String> {
    if job.files.is_empty() || job.files.len() > 5000 {
        return Err(t("Пустое или слишком большое задание.", "The job is empty or too large.").into());
    }
    let under = |p: &Path| {
        let s = p.to_string_lossy().to_lowercase().replace('/', "\\");
        !s.contains("\\..\\") && !s.ends_with("\\..") && roots.iter().any(|r| s.starts_with(&format!("{}\\", r.to_string_lossy().to_lowercase().trim_end_matches('\\'))))
    };
    for p in job.files.iter().chain(job.dirs.iter()) {
        if !p.is_absolute() || !under(p) {
            return Err(tf!("Путь вне разрешённых папок: {}", "Path outside the allowed folders: {}", p.display()));
        }
    }
    if job.files.iter().any(|f| f.is_dir()) {
        return Err(t("В задании папка вместо файла.", "The job contains a folder instead of a file.").into());
    }
    Ok(())
}

/// Точка входа процесса `--eh-delete-worker <job.json>`: код выхода 0 — удалено.
pub fn run_delete_worker(job_path: &Path) -> i32 {
    let result_path = job_path.with_extension("result");
    let outcome = (|| -> Result<(), String> {
        let text = std::fs::read_to_string(job_path).map_err(|e| e.to_string())?;
        let job: DeleteJob = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        crate::lang::set_english(job.english);
        validate_delete_job(&job, &crate::install::copier::allowed_roots())?;
        remove_files(&job.files, &job.dirs).map_err(|(_, m)| m)
    })();
    let _ = std::fs::write(&result_path, outcome.as_ref().err().cloned().unwrap_or_else(|| "ok".into()));
    if outcome.is_ok() {
        0
    } else {
        1
    }
}

/// Удаление через процесс приложения с правами администратора (окно UAC).
pub async fn delete_elevated(files: Vec<PathBuf>, dirs: Vec<PathBuf>) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = crate::paths::installs_root().join(".jobs");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let job = dir.join(format!("delete-{}.json", std::process::id()));
    std::fs::write(&job, serde_json::to_string(&DeleteJob { files, dirs, english: crate::lang::english() }).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let result = job.with_extension("result");
    let _ = std::fs::remove_file(&result);
    let launched = crate::platform::process::start_elevated(&exe, &[DELETE_FLAG, &job.display().to_string()]).map_err(|e| match e {
        crate::platform::process::LaunchError::UacCancelled => t("права администратора не получены (окно UAC закрыто)", "administrator rights were not granted (the UAC window was closed)").to_string(),
        other => other.to_string(),
    })?;
    let deadline = Instant::now() + Duration::from_secs(600);
    while launched.exit_code().is_none() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let answer = std::fs::read_to_string(&result).unwrap_or_else(|_| t("удаление не завершилось", "the removal did not finish").into());
    let _ = std::fs::remove_file(&job);
    let _ = std::fs::remove_file(&result);
    if answer.trim() == "ok" {
        Ok(())
    } else {
        Err(answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(key: &str, cmd: &str, msi: bool) -> UninstallEntry {
        UninstallEntry { name: "App".into(), key: key.into(), uninstall_string: Some(cmd.into()), windows_installer: msi, ..Default::default() }
    }

    #[test]
    fn commands_come_only_from_real_executables() {
        let exists = |p: &Path| p.to_string_lossy().contains("App");
        let (exe, params, msi) = command_for(&entry("App", r#""C:\Program Files\App\unins000.exe" /SILENTLESS"#, false), &exists).unwrap();
        assert_eq!((exe, params.as_str(), msi), (PathBuf::from(r"C:\Program Files\App\unins000.exe"), "/SILENTLESS", false));
        let (exe, params, _) = command_for(&entry("App", r"C:\Program Files\App\uninstall.exe /S", false), &exists).unwrap();
        assert_eq!((exe, params.as_str()), (PathBuf::from(r"C:\Program Files\App\uninstall.exe"), "/S"));
        let guid = "{12345678-ABCD-1234-ABCD-1234567890AB}";
        let (exe, params, msi) = command_for(&entry(guid, &format!("MsiExec.exe /I{guid}"), true), &exists).unwrap();
        assert!(exe.ends_with("msiexec.exe") && msi);
        assert_eq!(params, format!("/x {guid}"), "MSI удаляется /x, а не /i из записи");
        assert!(command_for(&entry("App", r"C:\Gone\uninstall.exe", false), &exists).unwrap_err().contains("не найден"));
        assert!(command_for(&entry("App", "uninstall.exe /S", false), &exists).is_err(), "без полного пути — нет");
        assert!(command_for(&entry("App", r"cmd /c del C:\*", false), &exists).is_err(), "не EXE с путём — нет");
        assert!(command_for(&entry("App", "", false), &exists).is_err());
        assert!(command_for(&entry("NotGuid", "MsiExec.exe /X", true), &exists).is_err(), "MSI без кода продукта");
    }

    #[test]
    fn running_program_blocks_its_files() {
        let files = vec![PathBuf::from(r"C:\Program Files\Adobe\Adobe After Effects 2024\Support Files\Plug-ins\Glow\Glow.aex")];
        let ae = PathBuf::from(r"C:\Program Files\Adobe\Adobe After Effects 2024\Support Files\AfterFX.exe");
        assert_eq!(blocking_process(&files, &[PathBuf::from(r"C:\Windows\explorer.exe"), ae.clone()]), Some(ae));
        let other = PathBuf::from(r"C:\Program Files\Adobe\Adobe Photoshop 2024\Photoshop.exe");
        assert_eq!(blocking_process(&files, &[other]), None, "другой редактор не мешает");
        let portable = vec![PathBuf::from(r"C:\Users\u\AppData\Local\Programs\Tool\tool.exe")];
        assert!(blocking_process(&portable, &[PathBuf::from(r"C:\Users\u\AppData\Local\Programs\Tool\tool.exe")]).is_some());
    }

    #[test]
    fn elevated_delete_only_inside_allowed_roots() {
        let roots = vec![PathBuf::from(r"C:\Program Files\Adobe")];
        let ok = DeleteJob { files: vec![PathBuf::from(r"C:\Program Files\Adobe\AE\Support Files\Plug-ins\Glow\Glow.aex")], dirs: vec![], english: false };
        assert!(validate_delete_job(&ok, &roots).is_ok());
        let out = DeleteJob { files: vec![PathBuf::from(r"C:\Windows\System32\kernel32.dll")], dirs: vec![], english: false };
        assert!(validate_delete_job(&out, &roots).is_err());
        let dots = DeleteJob { files: vec![PathBuf::from(r"C:\Program Files\Adobe\..\Common\x.dll")], dirs: vec![], english: false };
        assert!(validate_delete_job(&dots, &roots).is_err());
        let rel = DeleteJob { files: vec![PathBuf::from(r"Adobe\x.aex")], dirs: vec![], english: false };
        assert!(validate_delete_job(&rel, &roots).is_err());
    }
}
