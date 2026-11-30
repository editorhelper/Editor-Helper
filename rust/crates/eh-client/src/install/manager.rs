//! Глобальный менеджер установок и скачиваний (перенос InstallManager.cs). Задача живёт
//! отдельно от страниц: переход в другой раздел или сворачивание окна её не прерывает.
//! На одну карточку — одна активная задача; повторный запуск возвращает идущую.

use crate::lang::t;
use crate::tf;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use crate::cancel::CancelFlag;
use crate::install::installer::{self, InstallContext, InstallOutcome, InstallStage, InstallStatus};
use crate::model::Resource;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    Package,
    Download,
    /// Удаление версии; в итоге `installed` = удалено и подтверждено проверкой
    Uninstall,
}

#[derive(Debug, Clone)]
pub struct JobSnapshot {
    pub resource_id: String,
    pub title: String,
    pub kind: JobKind,
    pub status: InstallStatus,
    pub running: bool,
    pub waiting_for_user: bool,
    /// Ждёт именно решения о запуске скачанного установщика (а не выбора файла)
    pub asking_launch: bool,
    pub outcome: Option<InstallOutcome>,
    pub downloaded_path: Option<String>,
    pub cancel_requested: bool,
}

struct Job {
    snapshot: JobSnapshot,
    cancel: CancelFlag,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobEvent {
    Changed,
    Finished,
    NeedsUser,
}

pub type Listener = Arc<dyn Fn(JobEvent, &JobSnapshot) + Send + Sync>;

pub struct InstallManager {
    jobs: Mutex<HashMap<String, Job>>,
    listeners: Mutex<Vec<Listener>>,
    ctx: InstallContext,
    updates_root: PathBuf,
    runtime: tokio::runtime::Handle,
    /// Как часто повторять удаление, если установщик ещё держит файлы.
    pub cleanup_retry: Duration,
}

fn key(id: &str) -> String {
    id.to_lowercase()
}

impl InstallManager {
    pub fn new(ctx: InstallContext, updates_root: PathBuf, runtime: tokio::runtime::Handle) -> Arc<InstallManager> {
        Arc::new(InstallManager {
            jobs: Mutex::new(HashMap::new()),
            listeners: Mutex::new(vec![]),
            ctx,
            updates_root,
            runtime,
            cleanup_retry: Duration::from_secs(30),
        })
    }

    pub fn context(&self) -> &InstallContext {
        &self.ctx
    }

    pub fn subscribe(&self, listener: Listener) {
        self.listeners.lock().unwrap().push(listener);
    }

    fn raise(&self, event: JobEvent, snapshot: &JobSnapshot) {
        let listeners = self.listeners.lock().unwrap().clone();
        for l in listeners {
            l(event, snapshot);
        }
    }

    pub fn find(&self, resource_id: &str) -> Option<JobSnapshot> {
        self.jobs.lock().unwrap().get(&key(resource_id)).map(|j| j.snapshot.clone())
    }

    pub fn active_jobs(&self) -> Vec<JobSnapshot> {
        self.jobs.lock().unwrap().values().filter(|j| j.snapshot.running).map(|j| j.snapshot.clone()).collect()
    }

    /// Сколько задач запускалось за сеанс (идущие и завершённые) — для проверок, что
    /// просмотр каталога ничего не скачивает.
    pub fn job_count(&self) -> usize {
        self.jobs.lock().unwrap().len()
    }

    pub fn has_active_jobs(&self) -> bool {
        !self.active_jobs().is_empty()
    }

    pub fn has_downloaded(&self, resource: &Resource) -> bool {
        installer::has_downloaded(&self.ctx, resource)
    }

    pub fn downloaded_size(&self, resource: &Resource) -> u64 {
        crate::install::cache::size_at(&self.ctx.work_folder(resource))
    }

    /// «Удалить установщик»: всё скачанное для версии; идущую установку не трогаем.
    pub fn delete_files(&self, resource: &Resource) -> u64 {
        if self.find(&resource.id).is_some_and(|j| j.running) {
            return 0;
        }
        crate::install::cache::delete_at(&self.ctx.work_folder(resource))
    }

    fn busy_folders(&self) -> std::collections::HashSet<String> {
        self.jobs
            .lock()
            .unwrap()
            .values()
            .filter(|j| j.snapshot.running)
            .map(|j| crate::install::downloader::safe_name(&j.snapshot.resource_id).to_lowercase())
            .collect()
    }

    pub fn sweep_cache(&self) -> u64 {
        crate::install::cache::sweep(&self.ctx.root, &self.updates_root, SystemTime::now(), &self.busy_folders())
    }

    pub fn cache_size(&self) -> u64 {
        crate::install::cache::size(&self.ctx.root, &self.updates_root)
    }

    pub fn clear_cache(&self) -> u64 {
        crate::install::cache::clear(&self.ctx.root, &self.updates_root, SystemTime::now(), &self.busy_folders())
    }

    fn update(self: &Arc<Self>, id: &str, change: impl FnOnce(&mut JobSnapshot)) -> Option<JobSnapshot> {
        let (snap, stage_changed, progress_changed) = {
            let mut jobs = self.jobs.lock().unwrap();
            let job = jobs.get_mut(&key(id))?;
            let before = job.snapshot.status.stage;
            let bucket = job.snapshot.status.percent.map(|p| (p / 10.0) as i32);
            change(&mut job.snapshot);
            (job.snapshot.clone(), before != job.snapshot.status.stage, bucket != job.snapshot.status.percent.map(|p| (p / 10.0) as i32))
        };
        if stage_changed {
            let level = if snap.status.stage == InstallStage::Failed { eh_shared::diagnostics::Level::Error } else { eh_shared::diagnostics::Level::Info };
            eh_shared::diagnostics::log(level, "install", &format!("{}: {:?} — {}", snap.title, snap.status.stage, snap.status.text));
        } else if progress_changed {
            eh_shared::diagnostics::debug("install.progress", &format!("{}: {}", snap.title, snap.status.text));
        }
        self.raise(JobEvent::Changed, &snap);
        Some(snap)
    }

    /// Начать задачу; если для карточки уже идёт задача — вернуть её.
    fn start(self: &Arc<Self>, resource: &Resource, kind: JobKind) -> Result<(JobSnapshot, CancelFlag), JobSnapshot> {
        let mut jobs = self.jobs.lock().unwrap();
        if let Some(existing) = jobs.get(&key(&resource.id)).filter(|j| j.snapshot.running) {
            return Err(existing.snapshot.clone());
        }
        let cancel = CancelFlag::default();
        eh_shared::diagnostics::info("operations", &format!("Начата операция {kind:?}: {}", resource.title));
        let snapshot = JobSnapshot {
            resource_id: resource.id.clone(),
            title: resource.title.clone(),
            kind,
            status: InstallStatus::new(
                if kind == JobKind::Uninstall { InstallStage::Uninstalling } else { InstallStage::Preparing },
                match kind {
                    JobKind::Package => t("Подготовка", "Preparing"),
                    JobKind::Download => t("Подготовка к скачиванию", "Preparing to download"),
                    JobKind::Uninstall => t("Подготовка к удалению", "Preparing to uninstall"),
                },
            ),
            running: true,
            waiting_for_user: false,
            asking_launch: false,
            outcome: None,
            downloaded_path: None,
            cancel_requested: false,
        };
        jobs.insert(key(&resource.id), Job { snapshot: snapshot.clone(), cancel: cancel.clone() });
        Ok((snapshot, cancel))
    }

    fn finish(self: &Arc<Self>, id: &str, outcome: InstallOutcome) {
        let snap = {
            let mut jobs = self.jobs.lock().unwrap();
            let Some(job) = jobs.get_mut(&key(id)) else { return };
            job.snapshot.outcome = Some(outcome);
            job.snapshot.running = false;
            job.snapshot.waiting_for_user = false;
            job.snapshot.asking_launch = false;
            job.snapshot.clone()
        };
        self.raise(JobEvent::Changed, &snap);
        self.raise(JobEvent::Finished, &snap);
        let outcome = snap.outcome.as_ref().unwrap();
        eh_shared::diagnostics::log(if outcome.installed { eh_shared::diagnostics::Level::Info } else { eh_shared::diagnostics::Level::Warn }, "operations", &format!("{}: {}", snap.title, outcome.message));
    }

    /// Ставит программу из поста. Диалоги (выбор установщика, подпись) идут через контекст.
    pub fn start_package(self: &Arc<Self>, resource: Resource) -> JobSnapshot {
        let (snapshot, cancel) = match self.start(&resource, JobKind::Package) {
            Ok(v) => v,
            Err(existing) => return existing,
        };
        self.raise(JobEvent::Changed, &snapshot);
        let me = self.clone();
        let id = resource.id.clone();
        self.runtime.spawn(async move {
            let progress_owner = me.clone();
            let pid = id.clone();
            let progress: installer::Progress = Arc::new(move |status: InstallStatus| {
                progress_owner.update(&pid, |s| s.status = status);
            });
            let mut ctx = me.ctx.clone();
            // Вопрос пользователю: задача помечается «ждёт решения», окно может быть свёрнуто
            if let Some(choose) = ctx.choose_installer.clone() {
                let (owner, jid) = (me.clone(), id.clone());
                ctx.choose_installer = Some(Arc::new(move |candidates, root| {
                    let (owner, jid, choose) = (owner.clone(), jid.clone(), choose.clone());
                    Box::pin(async move {
                        if let Some(s) = owner.update(&jid, |s| s.waiting_for_user = true) {
                            owner.raise(JobEvent::NeedsUser, &s);
                        }
                        let r = choose(candidates, root).await;
                        owner.update(&jid, |s| s.waiting_for_user = false);
                        r
                    })
                }));
            }
            if let Some(confirm) = ctx.confirm_launch.clone() {
                let (owner, jid) = (me.clone(), id.clone());
                ctx.confirm_launch = Some(Arc::new(move |request| {
                    let (owner, jid, confirm) = (owner.clone(), jid.clone(), confirm.clone());
                    Box::pin(async move {
                        if let Some(s) = owner.update(&jid, |s| {
                            s.waiting_for_user = true;
                            s.asking_launch = true;
                        }) {
                            owner.raise(JobEvent::NeedsUser, &s);
                        }
                        let r = confirm(request).await;
                        owner.update(&jid, |s| {
                            s.waiting_for_user = false;
                            s.asking_launch = false;
                        });
                        r
                    })
                }));
            }
            let outcome = installer::install(&ctx, &resource, progress, cancel).await;
            if outcome.installed {
                me.delete_after_install(&resource, &id);
            }
            me.finish(&id, outcome);
        });
        snapshot
    }

    /// Удаляет версию по плану (подтверждение пользователя — до вызова). На одну версию —
    /// одна задача: пока идёт установка, удалить её нельзя, и наоборот.
    pub fn start_uninstall(self: &Arc<Self>, resource: Resource, several: bool, plan: crate::install::uninstaller::UninstallPlan) -> JobSnapshot {
        let (snapshot, cancel) = match self.start(&resource, JobKind::Uninstall) {
            Ok(v) => v,
            Err(existing) => return existing,
        };
        self.raise(JobEvent::Changed, &snapshot);
        let me = self.clone();
        let id = resource.id.clone();
        self.runtime.spawn(async move {
            let (owner, pid) = (me.clone(), id.clone());
            let progress: installer::Progress = Arc::new(move |status: InstallStatus| {
                owner.update(&pid, |s| s.status = status);
            });
            let out = crate::install::uninstaller::uninstall(&me.ctx, &resource, several, &plan, progress, cancel).await;
            me.finish(&id, InstallOutcome { installed: out.removed, message: out.message, fallback: out.fallback, ..Default::default() });
        });
        snapshot
    }

    /// Ручное удаление по заданию, которое пользователь уже подтвердил. Отчёт — в `on_report`
    /// (до события Finished), итог задачи — по повторной проверке.
    pub fn start_manual_uninstall(
        self: &Arc<Self>,
        resource: Resource,
        several: bool,
        job: crate::install::manual_uninstall::Job,
        on_report: Box<dyn FnOnce(crate::install::manual_uninstall::Report) + Send>,
    ) -> JobSnapshot {
        let (snapshot, _cancel) = match self.start(&resource, JobKind::Uninstall) {
            Ok(v) => v,
            Err(existing) => return existing,
        };
        self.raise(JobEvent::Changed, &snapshot);
        let me = self.clone();
        let id = resource.id.clone();
        self.runtime.spawn(async move {
            let (owner, pid) = (me.clone(), id.clone());
            let progress: installer::Progress = Arc::new(move |status: InstallStatus| {
                owner.update(&pid, |s| s.status = status);
            });
            let (removed, message, report) = crate::install::manual_uninstall::uninstall(&me.ctx, &resource, several, job, progress).await;
            let backup = report.backup.clone();
            on_report(report);
            me.finish(&id, InstallOutcome { installed: removed, message, folder: backup, ..Default::default() });
        });
        snapshot
    }

    /// Установщик иногда держит свои файлы после установки: удаление повторяется, пока не отпустит.
    fn delete_after_install(self: &Arc<Self>, resource: &Resource, job_id: &str) {
        let work = self.ctx.work_folder(resource);
        if !work.exists() {
            return;
        }
        let me = self.clone();
        let jid = job_id.to_string();
        self.runtime.spawn(async move {
            let deadline = std::time::Instant::now() + Duration::from_secs(30 * 60);
            while work.exists() && std::time::Instant::now() < deadline {
                tokio::time::sleep(me.cleanup_retry).await;
                // Пользователь уже запустил новую установку этой версии — её файлы не наши
                if me.find(&jid).is_some_and(|j| j.running) {
                    return;
                }
                crate::install::cache::delete_at(&work);
            }
        });
    }

    /// Обычное скачивание файла ресурса в папку загрузок.
    pub fn start_download(
        self: &Arc<Self>,
        resource: Resource,
        folder: PathBuf,
        overwrite: bool,
        on_done: Option<Arc<dyn Fn(String) + Send + Sync>>,
    ) -> JobSnapshot {
        let (snapshot, cancel) = match self.start(&resource, JobKind::Download) {
            Ok(v) => v,
            Err(existing) => return existing,
        };
        self.raise(JobEvent::Changed, &snapshot);
        let me = self.clone();
        let id = resource.id.clone();
        self.runtime.spawn(async move {
            me.update(&id, |s| s.status = InstallStatus::new(InstallStage::Downloading, t("Скачивание", "Downloading")));
            let (owner, pid) = (me.clone(), id.clone());
            let progress = move |received: i64, total: i64| {
                let percent = if total > 0 { (received * 100 / total) as f64 } else { 0.0 };
                owner.update(&pid, |s| {
                    s.status = InstallStatus {
                        stage: InstallStage::Downloading,
                        text: if total > 0 { tf!("Скачивание — {percent:.0}%", "Downloading — {percent:.0}%") } else { t("Скачивание", "Downloading").into() },
                        percent: (total > 0).then_some(percent),
                        detail: (total > 0).then(|| tf!("{} из {}", "{} of {}", crate::format::file_size(received), crate::format::file_size(total))),
                    }
                });
            };
            let downloader = me.ctx.downloader.clone();
            let authorize = move |r: reqwest::RequestBuilder| downloader.authorize(r);
            let result = crate::file_download::download(&resource, &folder, overwrite, &progress, &authorize, &cancel).await;
            let outcome = match result {
                Ok(r) => {
                    let path = r.file_path.display().to_string();
                    me.update(&id, |s| s.downloaded_path = Some(path.clone()));
                    if let Some(cb) = &on_done {
                        cb(path.clone());
                    }
                    // Совпавшая контрольная сумма — обычный случай, отдельного сообщения не нужно
                    let text = t("Загрузка завершена", "Download complete");
                    if r.checksum == crate::file_download::ChecksumStatus::Verified {
                        eh_shared::diagnostics::info("download", &format!("{}: checksum verified", resource.title));
                    }
                    me.update(&id, |s| {
                        s.status = InstallStatus {
                            stage: InstallStage::Installed,
                            text: text.into(),
                            percent: Some(100.0),
                            detail: r.file_path.file_name().map(|n| n.to_string_lossy().into_owned()),
                        }
                    });
                    InstallOutcome { installed: true, message: text.into(), detection: None, ..Default::default() }
                }
                Err(_) if cancel.is_cancelled() => {
                    me.update(&id, |s| s.status = InstallStatus::new(InstallStage::Cancelled, t("Скачивание отменено", "Download cancelled")));
                    InstallOutcome { installed: false, message: t("Скачивание отменено.", "Download cancelled.").into(), detection: None, ..Default::default() }
                }
                Err(e) => {
                    let message = tf!("Не удалось скачать: {e}", "Could not download: {e}");
                    me.update(&id, |s| s.status = InstallStatus::new(InstallStage::Failed, message.clone()));
                    InstallOutcome { installed: false, message, detection: None, ..Default::default() }
                }
            };
            me.finish(&id, outcome);
        });
        snapshot
    }

    /// Отмена задачи. Пока работает установщик Windows, отмена лишь прекращает ожидание.
    pub fn cancel(self: &Arc<Self>, resource_id: &str) {
        let flag = self.jobs.lock().unwrap().get(&key(resource_id)).filter(|j| j.snapshot.running).map(|j| j.cancel.clone());
        if let Some(f) = flag {
            eh_shared::diagnostics::info("operations", "Запрошена отмена операции");
            f.cancel();
            self.update(resource_id, |s| s.cancel_requested = true);
        }
    }

    /// Отменяет все задачи (выход из приложения) и ждёт их завершения не дольше timeout.
    pub fn cancel_all(self: &Arc<Self>, timeout: Duration) {
        let ids: Vec<String> = self.active_jobs().into_iter().map(|j| j.resource_id).collect();
        for id in &ids {
            self.cancel(id);
        }
        let deadline = std::time::Instant::now() + timeout;
        while self.has_active_jobs() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Убирает завершённую задачу, чтобы страница показала исходное состояние.
    pub fn forget(&self, resource_id: &str) {
        let mut jobs = self.jobs.lock().unwrap();
        if jobs.get(&key(resource_id)).is_some_and(|j| !j.snapshot.running) {
            jobs.remove(&key(resource_id));
        }
    }
}
