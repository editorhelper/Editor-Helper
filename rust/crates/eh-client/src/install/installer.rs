//! Единый движок установки для всех ресурсов (перенос PackageInstaller.cs и его
//! расширение). Последовательность одна для всех программ, плагинов и скриптов:
//!
//! получение файлов → проверка → распаковка (если нужна) → подготовка → подтверждение →
//! установка → проверка результата → очистка.
//!
//! Различия между ресурсами — только в данных версии (`ResourcePackage`: способ
//! установки, путь к установщику, главный EXE, папка редактора, признаки установки).
//! Шаг «установка» выбирается по способу: запуск установщика, распаковка portable-версии
//! в папку пользователя, копирование плагина/скрипта в папку редактора или ручная
//! установка с инструкцией. Скачивание, распаковка, ошибки и прогресс — общие.
//!
//! Всё лежит в `installs\<id>` (раскладка C#-клиента): при ошибке или отмене повторный
//! запуск продолжит с того же места, после успешной установки папка удаляется.

use crate::lang::t;
use crate::tf;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;

use eh_shared::build_info::{is_forbidden_executable, Severity};
use eh_shared::install_recipe::{pick_portable_exe, InstallMethod, TargetKind};
use eh_shared::package_plan::{plan, PackagePlan};
use eh_shared::PackageScenario;

use crate::cancel::CancelFlag;
use crate::install::copier;
use crate::install::detector::{DetectionResult, InstallState, RealSystem, SystemProbe};
use crate::install::downloader::{safe_name, DownloadError, Downloader};
use crate::install::extractor::{self, ArchiveError};
use crate::install::ledger::{InstalledRecord, Ledger};
use crate::install::locator;
use crate::install::program_detection::{pick_new_entry, ProgramDetection};
use crate::install::uninstaller::UninstallHooks;
use crate::model::{PackageFileInfo, Resource, ResourcePackage};
use crate::platform::signature::SignatureState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallStage {
    Preparing,
    /// Ждёт своей очереди: скачивания, установки или другой задачи.
    Queued,
    Downloading,
    Verifying,
    Extracting,
    Launching,
    Waiting,
    /// Копирование portable-версии или файлов плагина.
    Copying,
    Checking,
    Installed,
    /// Установщик отработал, но проверить результат нечем.
    Unconfirmed,
    /// Автоматически ставить нельзя: файлы скачаны, дальше — по инструкции.
    Manual,
    Failed,
    Cancelled,
    /// Удаление: работает деинсталлятор или снимаются файлы
    Uninstalling,
    /// Удаление подтверждено повторной проверкой
    Removed,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InstallStatus {
    pub stage: InstallStage,
    pub text: String,
    /// None — неопределённый индикатор.
    pub percent: Option<f64>,
    pub detail: Option<String>,
}

impl InstallStatus {
    pub fn new(stage: InstallStage, text: impl Into<String>) -> Self {
        InstallStatus { stage, text: text.into(), percent: None, detail: None }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct InstallOutcome {
    pub installed: bool,
    pub message: String,
    pub detection: Option<DetectionResult>,
    /// Установщик завершился, но подтвердить установку нечем.
    pub unconfirmed: bool,
    /// Папка с файлами для ручной установки (или куда поставлена portable-версия).
    pub folder: Option<PathBuf>,
    /// Удаление: деинсталлятор программы не справился — можно предложить ручное.
    pub fallback: bool,
}

/// Вопрос перед запуском любого скачанного EXE/MSI.
#[derive(Debug, Clone, Default)]
pub struct LaunchRequest {
    pub installer: PathBuf,
    pub display_name: String,
    /// Название программы и id версии из карточки
    pub title: String,
    pub resource_id: String,
    pub signature: SignatureState,
    pub sha256: String,
    pub size: u64,
    /// «RePack by X», «Официальная версия», «Сборка неизвестного происхождения».
    pub build: Option<String>,
    pub warnings: Vec<String>,
    /// Параметры запуска установщика из карточки — показываются пользователю.
    pub args: Option<String>,
    /// Все скачанные файлы совпали с SHA-256, проверенным на сервере
    pub verified: bool,
    /// Автозапуск включён, но этот файл ему не подошёл: почему
    pub auto_skipped: Vec<String>,
}

/// Параметры, с которыми установщик ставит программу без своих окон.
pub fn is_silent_args(args: &str) -> bool {
    const SILENT: &[&str] = &["/s", "/silent", "/verysilent", "/q", "/qn", "/qb", "/qr", "/quiet", "/passive", "-s", "-q", "--silent", "--quiet", "-silent", "-quiet", "/unattended", "--unattended", "--mode=unattended"];
    args.split_whitespace().map(|a| a.trim_matches('"').to_lowercase()).any(|a| SILENT.contains(&a.as_str()) || a.starts_with("/qn") || a.starts_with("/qb"))
}

/// Почему скачанный установщик нельзя открыть автоматически (пусто — можно). Автозапуск
/// не разрешение запускать что угодно: только файл, сверенный с проверенным на сервере,
/// без недействительной подписи, предупреждений и тихой установки.
pub fn auto_launch_blockers(request: &LaunchRequest) -> Vec<String> {
    let mut out = vec![];
    if !request.verified {
        out.push(t("файл не сверен с проверенным на сервере", "the file is not matched against the server-verified copy").to_string());
    }
    if request.signature == SignatureState::Invalid {
        out.push(t("подпись установщика недействительна", "the installer signature is invalid").to_string());
    }
    if !request.warnings.is_empty() {
        out.push(t("к файлам поста есть предупреждения", "there are warnings about the files in the post").to_string());
    }
    if request.args.as_deref().is_some_and(is_silent_args) {
        out.push(t("параметры запуска ставят программу без окон установщика", "the launch parameters install the program without the installer's windows").to_string());
    }
    out
}

/// Вопрос перед копированием в папку, куда без прав администратора писать нельзя.
#[derive(Debug, Clone)]
pub struct CopyRequest {
    pub target: PathBuf,
    pub files: usize,
    pub elevated: bool,
}

pub type Progress = Arc<dyn Fn(InstallStatus) + Send + Sync>;
pub type ChooseInstaller = Arc<dyn Fn(Vec<PathBuf>, PathBuf) -> BoxFuture<'static, Option<PathBuf>> + Send + Sync>;
pub type ConfirmLaunch = Arc<dyn Fn(LaunchRequest) -> BoxFuture<'static, bool> + Send + Sync>;
pub type ConfirmCopy = Arc<dyn Fn(CopyRequest) -> BoxFuture<'static, bool> + Send + Sync>;
/// Выбор папки: заголовок диалога и предлагаемая папка.
pub type ChooseFolder = Arc<dyn Fn(String, PathBuf) -> BoxFuture<'static, Option<PathBuf>> + Send + Sync>;
/// Выбор из списка: вопрос и варианты; ответ — номер варианта.
pub type ChooseOption = Arc<dyn Fn(String, Vec<String>) -> BoxFuture<'static, Option<usize>> + Send + Sync>;
/// Копирование пар файлов; второй аргумент — нужны права администратора.
pub type CopyFiles = Arc<dyn Fn(Vec<(PathBuf, PathBuf)>, bool) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;
pub type RunInstaller = Arc<
    dyn Fn(PathBuf, Option<String>, Arc<dyn Fn() -> bool + Send + Sync>, Arc<dyn Fn(&str) + Send + Sync>, CancelFlag) -> BoxFuture<'static, Result<Option<i32>, String>>
        + Send
        + Sync,
>;

/// Что нужно движку от системы; тесты подменяют всё внешнее.
#[derive(Clone)]
pub struct InstallContext {
    pub access: Option<Arc<crate::session::SessionService>>,
    pub root: PathBuf,
    pub downloader: Arc<Downloader>,
    pub detection: Arc<ProgramDetection>,
    pub system: Arc<dyn SystemProbe>,
    /// Сброс кэша реестра перед свежей проверкой.
    pub invalidate: Arc<dyn Fn() + Send + Sync>,
    pub choose_installer: Option<ChooseInstaller>,
    /// Без подтверждения EXE не запускается: None — запуск невозможен.
    pub confirm_launch: Option<ConfirmLaunch>,
    /// Настройка «запускать установщик после скачивания»: читается перед каждым запуском
    pub auto_launch: Arc<dyn Fn() -> bool + Send + Sync>,
    pub confirm_copy: Option<ConfirmCopy>,
    pub choose_folder: Option<ChooseFolder>,
    pub choose_option: Option<ChooseOption>,
    pub copy_files: CopyFiles,
    pub check_signature: Arc<dyn Fn(&Path) -> SignatureState + Send + Sync>,
    pub run_installer: RunInstaller,
    pub detection_grace: Duration,
    /// Исполнитель распаковки RAR (exe приложения с флагом --eh-extract-worker); None — в этом процессе.
    pub extract_worker: Option<PathBuf>,
    /// Папки профиля: «Документы» (пресеты AE) и Roaming (CEP-расширения).
    pub documents: PathBuf,
    pub appdata: PathBuf,
    /// Предлагаемая папка для portable-программ.
    pub portable_root: PathBuf,
    /// Что поставлено через Editor Helper (для удаления)
    pub ledger: Arc<Ledger>,
    pub uninstall: UninstallHooks,
    /// Очередь: одна загрузка и одна установка за раз
    pub queue: crate::install::queue::Queue,
}

fn env_dir(var: &str) -> PathBuf {
    std::env::var(var).map(PathBuf::from).unwrap_or_default()
}

impl InstallContext {
    /// Настоящая система: реестр, WinVerifyTrust, запуск через оболочку Windows.
    pub fn system(root: PathBuf, downloader: Arc<Downloader>, detection: Arc<ProgramDetection>) -> InstallContext {
        let real = Arc::new(RealSystem::default());
        let inv = real.clone();
        let ledger = Arc::new(Ledger::new(detection.store_file().with_file_name("installed-apps.json")));
        InstallContext {
            access: None,
            ledger,
            uninstall: UninstallHooks::default(),
            queue: Default::default(),
            root,
            downloader,
            detection,
            system: real,
            invalidate: Arc::new(move || inv.invalidate()),
            choose_installer: None,
            confirm_launch: None,
            auto_launch: Arc::new(|| false),
            confirm_copy: None,
            choose_folder: None,
            choose_option: None,
            copy_files: Arc::new(|pairs, elevated| {
                Box::pin(async move {
                    if elevated {
                        return copier::copy_elevated(pairs).await;
                    }
                    tokio::task::spawn_blocking(move || copier::copy_files(&pairs)).await.map_err(|_| t("Копирование прервано.", "Copying was interrupted.").to_string())?.map_err(|e| match e
                    {
                        copier::CopyError::AccessDenied => t("Нет доступа к папке назначения.", "No access to the destination folder.").to_string(),
                        copier::CopyError::Failed(m) => m,
                    })
                })
            }),
            check_signature: Arc::new(crate::platform::signature::check),
            run_installer: Arc::new(|path, args, installed, status, cancel| {
                Box::pin(async move {
                    let check = move || installed();
                    let st = move |s: &str| status(s);
                    crate::install::runner::run(&path, args.as_deref(), &check, &st, &cancel).await.map_err(|e| e.to_string())
                })
            }),
            detection_grace: Duration::from_secs(15),
            extract_worker: std::env::current_exe().ok(),
            documents: crate::platform::known_folders::documents().unwrap_or_else(|| env_dir("USERPROFILE").join("Documents")),
            appdata: env_dir("APPDATA"),
            portable_root: env_dir("LOCALAPPDATA").join("Programs"),
        }
    }

    pub fn work_folder(&self, resource: &Resource) -> PathBuf {
        self.root.join(safe_name(&resource.id))
    }
    async fn ensure_access(&self)->Result<(),String> {
        match &self.access { Some(s)=>s.ensure_access().await,None=>Ok(()) }
    }
}

/// Файлы, которые движок скачивает: активаторы и опасные файлы из поста не берутся вовсе.
pub fn wanted_files(package: &ResourcePackage) -> Vec<PackageFileInfo> {
    package.files.iter().filter(|f| !is_forbidden_executable(&f.name)).cloned().collect()
}

fn fingerprint(files: &[PackageFileInfo]) -> String {
    files.iter().map(|f| format!("{}:{}", f.name, f.size_bytes)).collect::<Vec<_>>().join("|")
}

/// Отпечаток пакета хранится как JSON-строка, как у C# (`JsonSerializer.Serialize(string)`).
fn read_stamp(work: &Path) -> Option<String> {
    let text = std::fs::read_to_string(work.join("package.json")).ok()?;
    serde_json::from_str::<String>(text.trim_start_matches('\u{feff}')).ok()
}

/// Все файлы пакета уже скачаны: повторный запуск сразу откроет установщик.
pub fn has_downloaded(ctx: &InstallContext, resource: &Resource) -> bool {
    let Some(package) = resource.package.as_ref().filter(|p| !p.files.is_empty()) else { return false };
    let files = wanted_files(package);
    let work = ctx.work_folder(resource);
    if files.is_empty() || read_stamp(&work).as_deref() != Some(fingerprint(&files).as_str()) {
        return false;
    }
    files.iter().all(|f| std::fs::metadata(work.join("download").join(safe_name(&f.name))).map(|m| m.len() as i64 == f.size_bytes).unwrap_or(false))
}

fn reset_if_changed(work: &Path, fp: &str) {
    if let Some(previous) = read_stamp(work) {
        if previous == fp {
            return;
        }
        crate::install::cache::delete_at(work);
    }
    let _ = std::fs::create_dir_all(work);
    let _ = crate::safe_file::write_atomic(&work.join("package.json"), &serde_json::to_string(fp).unwrap_or_default());
}

fn fail(progress: &Progress, message: impl Into<String>) -> InstallOutcome {
    let m = message.into();
    progress(InstallStatus::new(InstallStage::Failed, m.clone()));
    InstallOutcome { message: m, ..Default::default() }
}

fn cancelled_with(progress: &Progress, text: &str) -> InstallOutcome {
    progress(InstallStatus::new(InstallStage::Cancelled, text));
    InstallOutcome { message: t("Отменено.", "Cancelled.").into(), ..Default::default() }
}

fn cancelled(progress: &Progress) -> InstallOutcome {
    cancelled_with(progress, t("Отменено. Скачанное сохранено: повторный запуск продолжит с места остановки.", "Cancelled. The download is kept: starting again continues where it stopped."))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueuedFor {
    Download,
    Install,
    Uninstall,
}

/// Подпись ожидания в очереди; `ahead` — сколько задач впереди.
pub fn queued_text(what: QueuedFor, ahead: usize) -> String {
    match what {
        QueuedFor::Download => tf!("В очереди на скачивание (впереди: {ahead})", "Queued for download ({ahead} ahead)"),
        QueuedFor::Install => tf!("Скачано. В очереди на установку (впереди: {ahead})", "Downloaded. Queued for installation ({ahead} ahead)"),
        QueuedFor::Uninstall => tf!("В очереди на удаление (впереди: {ahead})", "Queued for removal ({ahead} ahead)"),
    }
}

fn format_size(b: i64) -> String {
    crate::format::file_size(b)
}

/// Общие данные шагов одной установки.
struct Job<'a> {
    ctx: &'a InstallContext,
    resource: &'a Resource,
    package: ResourcePackage,
    plan: PackagePlan,
    several: bool,
    work: PathBuf,
    downloads: PathBuf,
    extracted: PathBuf,
    progress: Progress,
    cancel: CancelFlag,
}

pub async fn install(ctx: &InstallContext, resource: &Resource, progress: Progress, cancel: CancelFlag) -> InstallOutcome {
    if let Err(e)=ctx.ensure_access().await { return fail(&progress,e); }
    let Some(package) = resource.package.clone() else { return fail(&progress, t("У карточки нет пакета установки.", "The card has no installation package.")) };
    let method = package.install_method();
    progress(InstallStatus::new(InstallStage::Preparing, t("Подготовка", "Preparing")));

    // ---------- проверка безопасности до скачивания
    if let Some(block) = package.build.as_ref().and_then(|b| b.findings.iter().find(|f| f.severity == Severity::Block)) {
        return fail(&progress, tf!("Автоматическая установка заблокирована: «{}» — {}", "Automatic installation is blocked: “{}” — {}", block.file, crate::remote_text::localize(&block.reason)));
    }
    let files = wanted_files(&package);
    if files.is_empty() {
        return fail(&progress, t("В посте нет файлов, которые Editor Helper может установить.", "The post has no files Editor Helper can install."));
    }
    let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
    let p = plan(&names, &package.mode, package.installer_path.as_deref());
    let missing_parts = p.archives.iter().any(|a| !a.missing.is_empty());
    let blocking = match method {
        InstallMethod::Installer | InstallMethod::Portable => !p.is_complete(),
        InstallMethod::Copy | InstallMethod::Manual => missing_parts,
    };
    if blocking {
        return fail(&progress, p.problem.clone().unwrap_or_else(|| t("Пакет не поддерживается.", "The package is not supported.").into()));
    }
    let work = ctx.work_folder(resource);
    reset_if_changed(&work, &fingerprint(&files));
    let job = Job {
        ctx,
        resource,
        several: resource.install_packages().len() > 1,
        downloads: work.join("download"),
        extracted: work.join("extract"),
        work,
        package,
        plan: p,
        progress,
        cancel,
    };

    // ---------- получение файлов и проверка: одна загрузка за раз
    {
        let pr = job.progress.clone();
        let wait = move |ahead: usize| pr(InstallStatus::new(InstallStage::Queued, queued_text(QueuedFor::Download, ahead)));
        let Some(_pass) = ctx.queue.downloads.enter(&resource.id, &job.cancel, &wait).await else { return cancelled(&job.progress) };
        if let Err(out) = job.download(&files).await {
            return out;
        }
    }
    // ---------- распаковка и установка: одна за раз, загрузка следующей задачи уже идёт
    let pr = job.progress.clone();
    let wait = move |ahead: usize| pr(InstallStatus::new(InstallStage::Queued, queued_text(QueuedFor::Install, ahead)));
    let Some(_pass) = ctx.queue.installs.enter(&resource.id, &job.cancel, &wait).await else { return cancelled(&job.progress) };
    if let Err(out) = job.extract().await {
        return out;
    }
    // ---------- подготовка, подтверждение, установка, проверка результата
    let outcome = match method {
        InstallMethod::Installer => job.run_installer_step().await,
        InstallMethod::Portable => job.portable_step().await,
        InstallMethod::Copy => job.copy_step().await,
        InstallMethod::Manual => job.manual_step(None),
    };
    // ---------- очистка: скачанное больше не нужно
    if outcome.installed {
        crate::install::cache::delete_at(&job.work);
    }
    outcome
}

impl Job<'_> {
    fn has_archives(&self) -> bool {
        !self.plan.archives.is_empty()
    }

    /// Где лежат файлы для шага установки: распакованное или скачанное как есть.
    fn source(&self) -> PathBuf {
        if self.has_archives() {
            self.extracted.clone()
        } else {
            self.downloads.clone()
        }
    }

    async fn download(&self, files: &[PackageFileInfo]) -> Result<(), InstallOutcome> {
        let pr = self.progress.clone();
        let report = move |d: crate::install::downloader::DownloadProgress| {
            let percent = if d.total_size > 0 { Some(100.0 * d.total_bytes as f64 / d.total_size as f64) } else { None };
            let text = match (d.file_count > 1, percent) {
                (true, Some(pc)) => tf!("Скачивание части {} из {} — {pc:.0}%", "Downloading part {} of {} — {pc:.0}%", d.file_index + 1, d.file_count),
                (true, None) => tf!("Скачивание части {} из {}", "Downloading part {} of {}", d.file_index + 1, d.file_count),
                (false, Some(pc)) => tf!("Скачивание — {pc:.0}%", "Downloading — {pc:.0}%"),
                (false, None) => t("Скачивание", "Downloading").into(),
            };
            let mut detail = tf!("{} из {}", "{} of {}", format_size(d.total_bytes), format_size(d.total_size));
            if d.bytes_per_second > 0.0 {
                detail += &tf!(" · {}/с", " · {}/s", format_size(d.bytes_per_second as i64));
            }
            pr(InstallStatus { stage: InstallStage::Downloading, text, percent, detail: Some(detail) });
        };
        match self.ctx.downloader.download_all(files, &self.downloads, &report, &self.cancel).await {
            Ok(_) => {}
            Err(DownloadError::Cancelled) => return Err(cancelled(&self.progress)),
            Err(DownloadError::Fatal(m)) | Err(DownloadError::Transient(m)) => return Err(fail(&self.progress, m)),
        }
        (self.progress)(InstallStatus::new(InstallStage::Verifying, t("Проверка файлов", "Verifying files")));
        for f in files {
            let ok = std::fs::metadata(self.downloads.join(safe_name(&f.name))).map(|m| m.len() as i64 == f.size_bytes).unwrap_or(false);
            if !ok {
                return Err(fail(&self.progress, tf!("Файл «{}» скачан не полностью. Повторите установку.", "The file “{}” was not downloaded completely. Try installing again.", f.name)));
            }
        }
        // Файлы, которые сервер проверил полной загрузкой, сверяются по SHA-256: подменённый
        // или испорченный по дороге файл не распаковывается и не запускается
        for f in files.iter().filter(|f| f.sha256.as_deref().is_some_and(|h| h.len() == 64)) {
            (self.progress)(InstallStatus::new(InstallStage::Verifying, tf!("Проверка файла «{}» (SHA-256)", "Verifying the file “{}” (SHA-256)", f.name)));
            let path = self.downloads.join(safe_name(&f.name));
            let p = path.clone();
            let got = tokio::task::spawn_blocking(move || crate::install::hash::sha256_file(&p)).await.ok().flatten().map(|(_, h)| h);
            if !got.as_deref().is_some_and(|h| h.eq_ignore_ascii_case(f.sha256.as_deref().unwrap_or(""))) {
                let _ = std::fs::remove_file(&path);
                return Err(fail(
                    &self.progress,
                    tf!("Файл «{}» не совпадает с проверенным на сервере (SHA-256): он повреждён или подменён. Файл удалён — повторите установку.", "The file “{}” does not match the one verified on the server (SHA-256): it is damaged or was replaced. The file was deleted — try installing again.", f.name),
                ));
            }
        }
        Ok(())
    }

    async fn extract(&self) -> Result<(), InstallOutcome> {
        let marker = self.extracted.join(".complete");
        if marker.exists() {
            return Ok(());
        }
        // ZXP — это ZIP: расширение CEP распаковывается так же, как архив
        let zxp: Vec<PathBuf> = std::fs::read_dir(&self.downloads)
            .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("zxp"))).collect())
            .unwrap_or_default();
        if !self.has_archives() && zxp.is_empty() {
            return Ok(());
        }
        if self.extracted.exists() {
            let _ = std::fs::remove_dir_all(&self.extracted); // недораспакованное начинаем заново
        }
        let separate = self.plan.archives.len() > 1;
        let count = self.plan.archives.len();
        for (i, set) in self.plan.archives.iter().enumerate() {
            let destination = if separate { self.extracted.join(safe_name(&set.base_name)) } else { self.extracted.clone() };
            (self.progress)(InstallStatus::new(
                InstallStage::Extracting,
                if count > 1 { tf!("Распаковка архива {} из {count}", "Extracting archive {} of {count}", i + 1) } else { t("Распаковка", "Extracting").into() },
            ));
            let (set, dl, pr, cancel, worker) =
                (set.clone(), self.downloads.clone(), self.progress.clone(), self.cancel.clone(), self.ctx.extract_worker.clone());
            let result = tokio::task::spawn_blocking(move || {
                let report = move |e: extractor::ExtractProgress| {
                    let percent = (e.total_bytes > 0).then(|| 100.0 * e.bytes as f64 / e.total_bytes as f64);
                    let label = if e.archive_count > 1 {
                        tf!("Распаковка архива {} из {}", "Extracting archive {} of {}", e.archive_index + 1, e.archive_count)
                    } else {
                        t("Распаковка", "Extracting").into()
                    };
                    pr(InstallStatus {
                        stage: InstallStage::Extracting,
                        text: percent.map(|v| format!("{label} — {v:.0}%")).unwrap_or(label),
                        percent,
                        detail: None,
                    });
                };
                let lower = set.first_volume.to_lowercase();
                let is_rar = !lower.ends_with(".zip") && !lower.contains(".7z") && !lower.contains(".zip.");
                match worker.filter(|_| is_rar) {
                    Some(w) => crate::install::worker::extract_in_worker(&w, &set, &dl, &destination, i, count, &report, &cancel),
                    None => extractor::extract(&set, &dl, &destination, i, count, &report, &cancel),
                }
            })
            .await;
            match result {
                Ok(Ok(())) => {}
                Ok(Err(ArchiveError::Cancelled)) => return Err(cancelled(&self.progress)),
                Ok(Err(ArchiveError::Message(m))) => return Err(fail(&self.progress, m)),
                Err(_) => return Err(fail(&self.progress, t("Распаковка прервана.", "Extraction was interrupted."))),
            }
        }
        for file in zxp {
            let name = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let set = eh_shared::ArchiveSet {
                base_name: name.clone(),
                volumes: vec![name.clone()],
                first_volume: name.clone(),
                is_multi_volume: false,
                missing: vec![],
            };
            let stem = file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            let destination = self.extracted.join(safe_name(&stem));
            let (dl, cancel) = (self.downloads.clone(), self.cancel.clone());
            let r = tokio::task::spawn_blocking(move || extractor::extract_zip_named(&set, &dl, &destination, &cancel)).await;
            match r {
                Ok(Ok(())) => {}
                Ok(Err(ArchiveError::Cancelled)) => return Err(cancelled(&self.progress)),
                Ok(Err(ArchiveError::Message(m))) => return Err(fail(&self.progress, m)),
                Err(_) => return Err(fail(&self.progress, t("Распаковка прервана.", "Extraction was interrupted."))),
            }
        }
        let _ = std::fs::write(&marker, chrono::Utc::now().to_rfc3339());
        Ok(())
    }

    /// Шаг для ручной установки: файлы на месте, дальше — человек.
    fn manual_step(&self, reason: Option<String>) -> InstallOutcome {
        let folder = if self.extracted.exists() { self.extracted.clone() } else { self.downloads.clone() };
        let why = reason.unwrap_or_else(|| t("Для этой версии автоматическая установка не настроена.", "Automatic installation is not set up for this version.").into());
        let message = tf!("{why} Файлы скачаны{}: {}", "{why} The files were downloaded{}: {}", if self.has_archives() { t(" и распакованы", " and extracted") } else { "" }, folder.display());
        (self.progress)(InstallStatus::new(InstallStage::Manual, message.clone()));
        InstallOutcome { message, folder: Some(folder), ..Default::default() }
    }

    fn check(&self) -> Arc<dyn Fn() -> DetectionResult + Send + Sync> {
        let (det, sys, inv, res, several) =
            (self.ctx.detection.clone(), self.ctx.system.clone(), self.ctx.invalidate.clone(), self.resource.clone(), self.several);
        Arc::new(move || {
            inv();
            det.detect(&res, several, sys.as_ref())
        })
    }

    fn installed(&self, detection: DetectionResult) -> InstallOutcome {
        (self.progress)(InstallStatus {
            stage: InstallStage::Installed, text: t("Установлено", "Installed").into(), percent: Some(100.0), detail: detection.evidence.clone()
        });
        InstallOutcome { installed: true, message: t("Установлено", "Installed").into(), detection: Some(detection), ..Default::default() }
    }

    fn build_label(&self) -> Option<String> {
        self.package.build.as_ref().map(|b| b.info().label())
    }

    // ------------------------------------------------------------------ установщик

    async fn locate_installer(&self) -> Result<PathBuf, InstallOutcome> {
        if self.plan.scenario == PackageScenario::SingleInstaller {
            return Ok(self.downloads.join(safe_name(self.plan.installer.as_deref().unwrap_or(""))));
        }
        let search = locator::find(&self.extracted, self.package.installer_path.as_deref());
        if let Some(i) = search.installer {
            return Ok(i);
        }
        let mut chosen = None;
        if search.needs_choice {
            if let Some(choose) = &self.ctx.choose_installer {
                chosen = choose(search.candidates.clone(), self.extracted.clone()).await;
            }
        }
        let Some(chosen) = chosen else { return Err(fail(&self.progress, search.problem.unwrap_or_else(|| t("Установщик не выбран.", "No installer was chosen.").into()))) };
        // Выбрать можно только из найденного внутри распакованной папки
        if !search.candidates.iter().any(|c| c.to_string_lossy().eq_ignore_ascii_case(&chosen.to_string_lossy())) {
            return Err(fail(&self.progress, t("Выбран файл вне распакованного архива.", "The chosen file is outside the extracted archive.")));
        }
        Ok(chosen)
    }

    /// Любой скачанный EXE запускается только с согласия пользователя: вопросом перед
    /// запуском или заранее включённым автозапуском — и тогда лишь для проверенного файла.
    async fn confirm(&self, installer: &Path) -> bool {
        if self.ctx.ensure_access().await.is_err() { return false; }
        let Some(confirm) = &self.ctx.confirm_launch else { return false };
        let path = installer.to_path_buf();
        let (size, sha256) = tokio::task::spawn_blocking(move || crate::install::hash::sha256_file(&path)).await.ok().flatten().unwrap_or((0, String::new()));
        let warnings: Vec<String> =
            self.package.build.as_ref().map(|b| b.findings.iter().map(|f| format!("«{}»: {}", f.file, crate::remote_text::localize(&f.reason))).collect()).unwrap_or_default();
        let files = wanted_files(&self.package);
        let mut request = LaunchRequest {
            installer: installer.to_path_buf(),
            display_name: installer.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            title: self.resource.title.clone(),
            resource_id: self.resource.id.clone(),
            signature: (self.ctx.check_signature)(installer),
            sha256,
            size,
            build: self.build_label(),
            warnings,
            args: self.package.installer_args.clone().filter(|a| !a.trim().is_empty()),
            // download() уже сверил каждый файл с хэшем сервера и удалил несовпавший
            verified: !files.is_empty() && files.iter().all(|f| f.sha256.as_deref().is_some_and(|h| h.len() == 64)),
            auto_skipped: vec![],
        };
        if (self.ctx.auto_launch)() {
            let blockers = auto_launch_blockers(&request);
            if blockers.is_empty() {
                eh_shared::diagnostics::info("install", &format!("{}: installer opened automatically (verified file, auto-launch on)", self.resource.title));
                return true;
            }
            eh_shared::diagnostics::info("install", &format!("{}: auto-launch skipped: {}", self.resource.title, blockers.join("; ")));
            request.auto_skipped = blockers;
        }
        confirm(request).await
    }

    async fn run_installer_step(&self) -> InstallOutcome {
        let installer = match self.locate_installer().await {
            Ok(i) => i,
            Err(out) => return out,
        };
        if !self.confirm(&installer).await {
            (self.progress)(InstallStatus::new(InstallStage::Cancelled, t("Установка отложена. Файл сохранён — нажмите «Установить», когда будете готовы.", "Installation postponed. The file is kept — press “Install” when you are ready.")));
            return InstallOutcome { message: t("Установка отложена.", "Installation postponed.").into(), ..Default::default() };
        }
        let explicit = self.package.detection.has_rules();
        let before: Option<HashSet<String>> = (!explicit).then(|| {
            (self.ctx.invalidate)();
            self.ctx.system.uninstall_entries().into_iter().map(|(n, _)| n).collect()
        });
        let check = self.check();
        (self.progress)(InstallStatus::new(InstallStage::Launching, t("Запуск установщика", "Starting the installer")));
        let installed_probe: Arc<dyn Fn() -> bool + Send + Sync> = {
            let c = check.clone();
            Arc::new(move || c().state == InstallState::Installed)
        };
        let pr = self.progress.clone();
        let status: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(move |t: &str| pr(InstallStatus::new(InstallStage::Waiting, t)));
        if let Err(e)=self.ctx.ensure_access().await { return fail(&self.progress,e); }
        let exit_code = match (self.ctx.run_installer)(installer.clone(), self.package.installer_args.clone().filter(|a| !a.trim().is_empty()), installed_probe, status, self.cancel.clone()).await {
            Ok(code) => code,
            Err(m) => return fail(&self.progress, m),
        };
        if self.cancel.is_cancelled() {
            return cancelled(&self.progress);
        }

        (self.progress)(InstallStatus::new(InstallStage::Checking, t("Проверка установки", "Checking the installation")));
        let mut detection = check();
        let deadline = Instant::now() + self.ctx.detection_grace;
        while detection.state != InstallState::Installed && Instant::now() < deadline {
            if let Some(before) = &before {
                let after: Vec<String> = self.ctx.system.uninstall_entries().into_iter().map(|(n, _)| n).collect();
                if let Some(added) = pick_new_entry(self.resource, before, &after) {
                    self.ctx.detection.remember(&self.resource.id, &added);
                    detection = check();
                    if detection.state == InstallState::Installed {
                        break;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(1000).min(self.ctx.detection_grace)).await;
            detection = check();
        }
        if detection.state == InstallState::Installed {
            self.ctx.ledger.put(
                &self.resource.id,
                InstalledRecord {
                    method: "installer".into(),
                    uninstall_name: self.ctx.detection.remembered(&self.resource.id).filter(|v| !v.starts_with("files:") && !v.starts_with("exe:")),
                    version: self.package.version.clone(),
                    installed_at: now_secs(),
                    ..Default::default()
                },
            );
            return self.installed(detection);
        }
        let reason = match exit_code {
            Some(c) if c != 0 => tf!(" (код выхода {c})", " (exit code {c})"),
            _ => String::new(),
        };
        if explicit {
            return fail(
                &self.progress,
                tf!("Ошибка установки: установщик закрылся{reason}, но программа не найдена. Возможно, установка прервана. Скачанные файлы сохранены для повтора.", "Installation error: the installer closed{reason}, but the program was not found. The installation may have been interrupted. The downloaded files are kept for another try."),
            );
        }
        // Признаков нет или они предположены по названию: «не установлено» утверждать нельзя
        let message = if exit_code.is_some_and(|c| c != 0) {
            tf!("Не удалось подтвердить установку: установщик закрылся{reason}, а программа не появилась в «Установленных приложениях» Windows. Если установка прервалась, запустите установщик снова.", "Could not confirm the installation: the installer closed{reason}, and the program did not appear in Windows “Installed apps”. If the installation was interrupted, run the installer again.")
        } else {
            t("Не удалось подтвердить установку: установщик закрылся, но программа не появилась в «Установленных приложениях» Windows. Если установка прервалась, запустите установщик снова.", "Could not confirm the installation: the installer closed, but the program did not appear in Windows “Installed apps”. If the installation was interrupted, run the installer again.").to_string()
        };
        (self.progress)(InstallStatus::new(InstallStage::Unconfirmed, message.clone()));
        InstallOutcome { message, unconfirmed: true, ..Default::default() }
    }

    // ------------------------------------------------------------------ portable

    async fn portable_step(&self) -> InstallOutcome {
        let source = self.source();
        let tree: Vec<(PathBuf, PathBuf)> = if self.plan.scenario == PackageScenario::SingleInstaller {
            let name = PathBuf::from(safe_name(self.plan.installer.as_deref().unwrap_or("")));
            vec![(name.clone(), name)]
        } else {
            copier::collect_tree(&source)
        };
        if tree.is_empty() {
            return fail(&self.progress, t("После распаковки не осталось файлов программы.", "No program files were left after extraction."));
        }
        let rel: Vec<String> = tree.iter().map(|(r, _)| r.to_string_lossy().replace('\\', "/")).collect();
        // Главный EXE: из конфигурации, иначе единственный/по названию, иначе спросить
        let configured = self.package.portable_exe.as_deref().map(|c| c.replace('\\', "/").to_lowercase());
        let mut main = configured.as_deref().and_then(|c| rel.iter().find(|r| r.to_lowercase() == c || r.to_lowercase().ends_with(&format!("/{c}")))).cloned();
        if main.is_none() {
            let names: Vec<&str> = rel.iter().map(String::as_str).collect();
            let product = eh_shared::build_info::product_from_title(&self.resource.title);
            match pick_portable_exe(&names, product.as_deref()) {
                Ok(m) => main = Some(m),
                Err(cands) if !cands.is_empty() => {
                    if let Some(choose) = &self.ctx.choose_installer {
                        let full: Vec<PathBuf> = cands.iter().map(|c| source.join(c)).collect();
                        if let Some(picked) = choose(full.clone(), source.clone()).await {
                            if full.iter().any(|f| f == &picked) {
                                main = picked.strip_prefix(&source).ok().map(|p| p.to_string_lossy().replace('\\', "/"));
                            }
                        }
                    }
                }
                Err(_) => {}
            }
        }
        let Some(main) = main else { return fail(&self.progress, t("Не удалось определить главный EXE portable-версии.", "Could not determine the main EXE of the portable version.")) };

        let chosen = match &self.ctx.choose_folder {
            Some(choose) => {
                choose(tf!("Куда поставить «{}»? Внутри будет создана папка программы.", "Where to put “{}”? A program folder will be created inside.", self.resource.title), self.ctx.portable_root.clone()).await
            }
            None => None,
        };
        let Some(base) = chosen else {
            return cancelled_with(&self.progress, t("Папка не выбрана. Скачанное сохранено: установку можно повторить.", "No folder was chosen. The download is kept: the installation can be repeated."));
        };
        let dest = base.join(safe_name(&self.resource.title));
        let pairs: Vec<(PathBuf, PathBuf)> = tree.iter().map(|(s, d)| (source.join(s), dest.join(d))).collect();
        let dirs = self.created_dirs(&dest, &pairs);
        (self.progress)(InstallStatus::new(InstallStage::Copying, tf!("Копирование в {}", "Copying to {}", dest.display())));
        let files: Vec<PathBuf> = pairs.iter().map(|(_, d)| d.clone()).collect();
        if let Err(e)=self.ctx.ensure_access().await { return fail(&self.progress,e); }
        if let Err(m) = (self.ctx.copy_files)(pairs, false).await {
            return fail(&self.progress, tf!("Не удалось скопировать программу: {m}. Выберите папку, доступную для записи.", "Could not copy the program: {m}. Choose a folder you can write to."));
        }
        let exe = dest.join(main.replace('/', std::path::MAIN_SEPARATOR_STR));
        self.ctx.detection.remember_exe(&self.resource.id, &exe);
        self.record_files("portable", files, dirs, &dest, false);
        (self.progress)(InstallStatus::new(InstallStage::Checking, t("Проверка установки", "Checking the installation")));
        let detection = self.check()();
        if detection.state != InstallState::Installed {
            return fail(&self.progress, tf!("Файлы скопированы, но {} не найден.", "The files were copied, but {} was not found.", exe.display()));
        }
        let mut out = self.installed(detection);
        out.folder = Some(dest);
        out
    }

    /// Папки, которые создаст копирование (+ созданные прошлой установкой этой же версии).
    fn created_dirs(&self, dest: &Path, pairs: &[(PathBuf, PathBuf)]) -> Vec<PathBuf> {
        let files: Vec<PathBuf> = pairs.iter().map(|(_, d)| d.clone()).collect();
        let mut dirs = crate::install::ledger::missing_dirs(dest, &files);
        if let Some(prev) = self.ctx.ledger.get(&self.resource.id) {
            for d in prev.dirs {
                if !dirs.contains(&d) && d.starts_with(dest) {
                    dirs.push(d);
                }
            }
        }
        dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
        dirs
    }

    fn record_files(&self, method: &str, mut files: Vec<PathBuf>, dirs: Vec<PathBuf>, root: &Path, elevated: bool) {
        // Переустановка с другим набором файлов: старые тоже наши
        if let Some(prev) = self.ctx.ledger.get(&self.resource.id) {
            for f in prev.files {
                if !files.contains(&f) && f.exists() {
                    files.push(f);
                }
            }
        }
        self.ctx.ledger.put(
            &self.resource.id,
            InstalledRecord {
                method: method.into(),
                files,
                dirs,
                root: Some(root.to_path_buf()),
                elevated,
                version: self.package.version.clone(),
                installed_at: now_secs(),
                ..Default::default()
            },
        );
    }

    // ------------------------------------------------------------------ плагины и скрипты

    async fn copy_step(&self) -> InstallOutcome {
        let Some(target) = self.package.target.clone() else {
            return self.manual_step(Some(t("Не указана папка редактора для этого ресурса.", "No editor folder is specified for this resource.").into()));
        };
        let source = self.source();
        let payload = match copier::collect_payload(target.kind, &source) {
            Ok(p) => p,
            Err(e) => {
                // В архиве не плагин, а его установщик — он ставится как программа
                if self.has_archives() && locator::find(&self.extracted, self.package.installer_path.as_deref()).installer.is_some() {
                    return self.run_installer_step().await;
                }
                return fail(&self.progress, e);
            }
        };
        let app = target.kind.app();
        let (root, version) = if target.kind == TargetKind::CepExtension {
            (None, None)
        } else {
            let installs = self.ctx.system.editor_installs(app);
            if installs.is_empty() {
                return fail(&self.progress, tf!("{app} не найден на этом компьютере. Установите редактор и повторите установку.", "{app} was not found on this computer. Install the editor and try again."));
            }
            let matching: Vec<(String, PathBuf)> = installs
                .iter()
                .filter(|(v, _)| target.versions.is_empty() || target.versions.iter().any(|t| v.contains(t.as_str()) || t.contains(v.as_str())))
                .cloned()
                .collect();
            let pool = if matching.is_empty() { installs } else { matching.clone() };
            let index = if pool.len() == 1 && !matching.is_empty() {
                0
            } else {
                let Some(choose) = &self.ctx.choose_option else { return fail(&self.progress, tf!("Нужно выбрать версию {app}.", "A version of {app} has to be chosen.")) };
                let question = if matching.is_empty() {
                    tf!("Ресурс рассчитан на {app} {}, а установлены другие версии. Куда установить?", "The resource is meant for {app} {}, but other versions are installed. Where to install it?", target.versions.join(", "))
                } else {
                    tf!("В какую версию {app} установить?", "Which version of {app} to install into?")
                };
                let labels: Vec<String> = pool.iter().map(|(v, _)| format!("{app} {v}")).collect();
                match choose(question, labels).await {
                    Some(i) if i < pool.len() => i,
                    _ => return cancelled_with(&self.progress, t("Версия редактора не выбрана. Скачанное сохранено.", "No editor version was chosen. The download is kept.")),
                }
            };
            (Some(pool[index].1.clone()), Some(pool[index].0.clone()))
        };
        let Some(dest) = copier::target_folder(target.kind, root.as_deref(), version.as_deref(), &self.resource.title, &self.ctx.documents, &self.ctx.appdata)
        else {
            return fail(&self.progress, t("Не удалось определить папку редактора.", "Could not determine the editor folder."));
        };
        let pairs: Vec<(PathBuf, PathBuf)> = payload.pairs.iter().map(|(s, d)| (source.join(s), dest.join(d))).collect();
        let elevated = copier::needs_elevation(&dest);
        if elevated {
            let Some(confirm) = &self.ctx.confirm_copy else {
                return fail(&self.progress, t("Для записи в папку редактора нужны права администратора.", "Administrator rights are needed to write to the editor folder."));
            };
            if !confirm(CopyRequest { target: dest.clone(), files: pairs.len(), elevated }).await {
                return cancelled_with(&self.progress, t("Копирование отменено. Скачанное сохранено.", "Copying was cancelled. The download is kept."));
            }
        }
        let dirs = self.created_dirs(&dest, &pairs);
        let files: Vec<PathBuf> = pairs.iter().map(|(_, d)| d.clone()).collect();
        (self.progress)(InstallStatus::new(InstallStage::Copying, tf!("Копирование в {}", "Copying to {}", dest.display())));
        if let Err(e)=self.ctx.ensure_access().await { return fail(&self.progress,e); }
        if let Err(m) = (self.ctx.copy_files)(pairs, elevated).await {
            return fail(&self.progress, tf!("Не удалось скопировать файлы: {m}", "Could not copy the files: {m}"));
        }
        let main: Vec<PathBuf> = payload.main.iter().map(|m| dest.join(m)).collect();
        self.ctx.detection.remember_files(&self.resource.id, &main);
        self.record_files("copy", files, dirs, &dest, elevated);
        (self.progress)(InstallStatus::new(InstallStage::Checking, t("Проверка установки", "Checking the installation")));
        let detection = self.check()();
        if detection.state != InstallState::Installed {
            return fail(&self.progress, t("Файлы скопированы, но проверка их не нашла.", "The files were copied, but the check did not find them."));
        }
        let mut out = self.installed(detection);
        out.folder = Some(dest);
        out
    }
}

fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}
