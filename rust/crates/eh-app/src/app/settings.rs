//! Настройки и обновления (перенос LoadSettingsPage и MainWindow.Updates.cs). Обновления
//! проверяются через свой сервер: сразу после входа и затем примерно раз в 10 минут, пока
//! программа запущена (и свёрнутой, и в трее). Новая версия — обязательное окно обновления
//! (закрыть его без установки значит закрыть приложение) и, если окно не на виду,
//! уведомление Windows. Ставится обновление только кнопкой «Обновить».
//!
//! Фоновая проверка: одна за раз (повтор во время идущей пропускается), при ошибке сети
//! следующая — через 10, 20, 40, 60 минут (сервер недоступен или нет интернета), время
//! последней удачной проверки сохраняется. Тем же шагом проверяются обновления
//! установленных плагинов, скриптов и программ (по свежему каталогу).

use std::rc::Rc;
use std::time::Duration;

use eh_client::cancel::CancelFlag;
use eh_client::rollout::{self, RolloutMemory};
use eh_client::updates::{ChannelLimits, Choice, Limits, UpdateRelease, UpdateService};
use eh_shared::update_policy::{Decision, RollbackOrder};

use super::{download_folder, post, App};
use crate::strings::{is_russian, l, lf};
use crate::{Page, UpdateState};

/// Ключ настройки «Автоматически запускать установщик после скачивания» в app-prefs.json.
/// По умолчанию выключено: Editor Helper спрашивает «Установить / Позже».
pub const AUTO_LAUNCH_PREF: &str = "AutoLaunchInstallers";

fn t(ru: &str, en: &str) -> String {
    if is_russian() {
        ru.to_string()
    } else {
        en.to_string()
    }
}

#[derive(Default)]
pub struct UpdateCtl {
    pub busy: bool,
    pub status: UpdateStatus,
    pub pending: Option<UpdateRelease>,
    pub beta: bool,
    pub cancel: Option<CancelFlag>,
    pub downloading: bool,
    pub progress: f32,
    pub dialog_open: bool,
    pub watch: Option<slint::Timer>,
    /// Фоновые проверки: ошибок подряд и когда следующая
    pub failures: u32,
    pub next_check: Option<std::time::Instant>,
    /// Идёт фоновая проверка обновлений установленного
    pub packages_busy: bool,
    /// О какой версии уже записано «предложено старше установленной»
    pub downgrade_noted: Option<String>,
    /// Сервер сообщал, что один из списков релизов недоступен
    pub sources_missing: bool,
}

/// Состояние блока «Обновления». Текст собирается при отрисовке, поэтому после смены
/// языка строка сразу на новом языке, а не ждёт следующей проверки.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum UpdateStatus {
    #[default]
    Idle,
    Checking,
    Available {
        version: String,
        current: String,
    },
    UpToDate {
        current: String,
        beta: bool,
    },
    CheckFailed(String),
    Downloading,
    Starting,
    Failed(String),
}

impl UpdateStatus {
    /// Строка состояния и пояснение под ней.
    pub fn texts(&self) -> (String, String) {
        let installed = || lf("Current version: {0}", &[&UpdateService::current_version()]);
        match self {
            Self::Idle => (installed(), l("No check has been run in this session.")),
            Self::Checking => (l("Checking for updates…"), String::new()),
            Self::Available { version, current } => (lf("Version {0} is available", &[version]), lf("Current version: {0}", &[current])),
            Self::UpToDate { current, beta } => (
                lf("No updates — version {0} is current.", &[current]),
                if *beta { l("Beta channel is on: access granted by the administrator.") } else { String::new() },
            ),
            Self::CheckFailed(error) => (lf("Could not check for updates: {0}", &[error]), String::new()),
            Self::Downloading => (l("Downloading update…"), installed()),
            Self::Starting => (l("Update downloaded and verified. Starting the installer…"), installed()),
            Self::Failed(message) => (message.clone(), installed()),
        }
    }
}

/// Шаг фоновых проверок.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(10 * 60);

/// Через сколько повторить после `failures` ошибок подряд: 10, 20, 40, затем 60 минут.
pub fn backoff(failures: u32) -> Duration {
    if failures == 0 {
        return CHECK_INTERVAL;
    }
    (CHECK_INTERVAL * 2u32.saturating_pow(failures.min(6) - 1)).min(Duration::from_secs(60 * 60))
}

fn service(app: &App) -> Option<UpdateService> {
    let session = app.session.borrow().clone()?;
    if !session.is_authenticated() {
        return None;
    }
    let base = session.base_url().to_string();
    UpdateService::new(&base, session).ok()
}

/// Фоновые проверки: таймер раз в минуту смотрит, не пора ли (одна проверка за раз,
/// отступ после ошибок). Минутный шаг — без перерисовок и почти без работы.
pub fn start_update_watch(app: &Rc<App>) {
    let timer = slint::Timer::default();
    let weak = Rc::downgrade(app);
    app.update.borrow_mut().next_check = Some(std::time::Instant::now() + CHECK_INTERVAL);
    timer.start(slint::TimerMode::Repeated, Duration::from_secs(60), move || {
        let Some(app) = weak.upgrade() else { return };
        let due = app.update.borrow().next_check.is_none_or(|t| std::time::Instant::now() >= t);
        if due {
            let failures = app.update.borrow().failures;
            app.update.borrow_mut().next_check = Some(std::time::Instant::now() + backoff(failures));
            eh_shared::diagnostics::debug("updates", "Background update check");
            check_updates(&app, false);
            check_package_updates(&app);
        }
    });
    app.update.borrow_mut().watch = Some(timer);
}

/// Окно обновления уже открыто или найдено обновление — показать его снова (переход
/// по уведомлению). false — показывать нечего.
pub fn reopen_update_offer(app: &Rc<App>) -> bool {
    if app.update.borrow().dialog_open {
        return true;
    }
    let pending = app.update.borrow().pending.clone();
    match pending {
        Some(release) => {
            show_update_dialog(app, release);
            true
        }
        None => false,
    }
}

/// Обновления установленных плагинов, скриптов и программ: свежий каталог против журнала
/// установок. О каждом обновлении — одно уведомление (пока программа запущена).
pub fn check_package_updates(app: &Rc<App>) {
    if app.update.borrow().packages_busy {
        return;
    }
    app.update.borrow_mut().packages_busy = true;
    let catalog = app.catalog.borrow().clone();
    let ledger = app.installs.context().ledger.clone();
    app.rt.spawn(async move {
        let result = catalog.all().await;
        let updates = match &result {
            Ok(list) => {
                let list = list.clone();
                tokio::task::spawn_blocking(move || eh_client::install::ledger::available_updates(&list, &ledger)).await.unwrap_or_default()
            }
            Err(e) => {
                eh_shared::diagnostics::debug("updates", &format!("Package update check skipped: {}", e.message));
                vec![]
            }
        };
        post(move |app| {
            app.update.borrow_mut().packages_busy = false;
            if !updates.is_empty() {
                eh_shared::diagnostics::info("updates", &format!("Updates for installed items: {}", updates.len()));
            }
            for u in &updates {
                let key = format!("package-update:{}:{}", u.variant_id, u.available);
                let lines = vec![
                    lf("An update for {0} is available.", &[&u.title]),
                    lf("Version {0} (installed {1})", &[&u.available, &u.installed]),
                ];
                if app.user_away() {
                    app.notify_event(&key, "Editor Helper", lines, Some(l("View update")), crate::notify::Target::Resource(u.card_id.clone()), crate::tray::Kind::Info);
                } else if app.mark_announced(&key) {
                    app.toast(&lines.join(" "), true);
                }
            }
            *app.package_updates.borrow_mut() = updates;
            app.refresh_home_updates();
        });
    });
}

/// Проверка: `manual` — с кнопки (показывает причину ошибки), иначе тихо в фоне.
pub fn check_updates(app: &Rc<App>, manual: bool) {
    let Some(svc) = service(app) else {
        if manual {
            app.render_settings();
        }
        return;
    };
    if app.update.borrow().busy {
        return;
    }
    {
        let mut u = app.update.borrow_mut();
        u.busy = true;
        if manual {
            u.status = UpdateStatus::Checking;
        }
    }
    app.render_settings();
    app.rt.spawn(async move {
        // Канал всегда beta: сервер отдаёт бету только аккаунтам с доступом
        let result = svc.check(true).await;
        // Подписанные политики: пауза, проблемные версии, команда отката. Stable-канал
        // касается всех, бета — ещё и тестировщиков: им приходят релизы обоих каналов
        let mut policies = vec![];
        if let Ok(c) = &result {
            for channel in c.policy_channels() {
                policies.push((channel.to_string(), svc.policy(channel).await));
            }
        }
        // Итог прошлой работы обновлятора — на сервер, для статистики отката
        if let Some(previous) = rollout::take_result(&eh_client::paths::user_data()) {
            svc.report(&previous).await;
        }
        post(move |app| {
            let current = UpdateService::current_version();
            let mut offer = None;
            let mut limits = Limits::default();
            for (channel, policy) in policies {
                match policy {
                    Ok(Some(signed)) => match apply_policy(app, &channel, &signed, &current) {
                        PolicyOutcome::Rollback => {
                            app.update.borrow_mut().busy = false;
                            return;
                        }
                        PolicyOutcome::Limits(paused, blocked) => *limits.channel_mut(&channel) = ChannelLimits { paused, blocked },
                    },
                    Ok(None) => {}
                    Err(e) => eh_client::crash_log::write("policy", &e),
                }
            }
            // Итог для фоновых проверок: отступ после ошибок, время последней удачной
            match &result {
                Ok(_) => {
                    let mut u = app.update.borrow_mut();
                    if u.failures > 0 {
                        eh_shared::diagnostics::info("updates", "Update server is reachable again");
                    }
                    u.failures = 0;
                    u.next_check = Some(std::time::Instant::now() + CHECK_INTERVAL);
                    crate::prefs::set_i64("LastUpdateCheck", chrono::Utc::now().timestamp());
                }
                Err(e) => {
                    let mut u = app.update.borrow_mut();
                    u.failures = u.failures.saturating_add(1);
                    let wait = backoff(u.failures);
                    u.next_check = Some(std::time::Instant::now() + wait);
                    // Нет сети — одна запись на серию ошибок, не каждые 10 минут
                    if u.failures == 1 || manual {
                        eh_shared::diagnostics::warn("updates", &format!("Update check failed: {e}. Next attempt in {} min", wait.as_secs() / 60));
                    }
                }
            }
            let mut found: Option<String> = None;
            {
                let mut u = app.update.borrow_mut();
                u.busy = false;
                match result {
                    Ok(check) => {
                        u.beta = check.beta_allowed;
                        if check.beta_unavailable != u.sources_missing {
                            u.sources_missing = check.beta_unavailable;
                            if check.beta_unavailable {
                                eh_shared::diagnostics::warn("updates", "The server could not read one of the release lists: only the rest is offered");
                            }
                        }
                        // Остановленная раздача и проблемные версии не предлагаются, даже
                        // если сервер их почему-то прислал; назад версия не идёт
                        match check.choose(&current, &limits) {
                            Choice::Update(c) => {
                                u.status = UpdateStatus::Available { version: c.version.clone(), current: current.clone() };
                                u.pending = Some(c.clone());
                                found = Some(c.version.clone());
                                offer = Some(c);
                            }
                            Choice::UpToDate { older } => {
                                u.pending = None;
                                u.status = UpdateStatus::UpToDate { current: current.clone(), beta: check.beta_allowed };
                                // одна запись на версию, а не каждые десять минут
                                if let Some(older) = older.filter(|o| u.downgrade_noted.as_deref() != Some(o.version.as_str())) {
                                    eh_shared::diagnostics::warn(
                                        "updates",
                                        &format!("Newest offered release {} ({}) is older than installed {current}: downgrade skipped", older.version, older.channel),
                                    );
                                    u.downgrade_noted = Some(older.version);
                                }
                            }
                        }
                    }
                    Err(e) => {
                        if manual {
                            u.status = UpdateStatus::CheckFailed(e.to_string());
                        }
                    }
                }
            }
            app.render_settings();
            if let Some(version) = found {
                eh_shared::diagnostics::info("updates", &format!("Editor Helper {version} is available"));
                // Окно не на виду — уведомление Windows (одно на версию); нажатие откроет
                // окно обновления, ставится оно только кнопкой «Обновить»
                if app.user_away() {
                    app.notify_event(
                        &format!("update:{version}"),
                        "Editor Helper",
                        vec![l("A new update is available."), lf("Version {0} is ready to install.", &[&version])],
                        Some(l("Open Editor Helper")),
                        crate::notify::Target::Updates,
                        crate::tray::Kind::Info,
                    );
                }
            }
            if let Some(release) = offer {
                show_update_dialog(app, release);
            }
        });
    });
}

enum PolicyOutcome {
    /// Запущен откат: окно обновления уже открыто.
    Rollback,
    /// Ограничения раздачи: пауза и проблемные версии.
    Limits(bool, Vec<String>),
}

/// Проверка подписанной политики ключом из приложения и выполнение её решения.
fn apply_policy(app: &Rc<App>, channel: &str, signed: &eh_shared::update_policy::SignedPolicy, current: &str) -> PolicyOutcome {
    let dir = eh_client::paths::user_data();
    let mut memory = RolloutMemory::load(&dir);
    let keys: Vec<String> = eh_shared::update_policy::TRUSTED_POLICY_KEYS.iter().map(|k| k.to_string()).collect();
    let user = app.session.borrow().as_ref().and_then(|s| s.current_user()).map(|u| u.id);
    let now = chrono::Utc::now().timestamp();
    let accepted = match rollout::evaluate(&keys, signed, &memory, channel, current, user, now) {
        Ok(a) => a,
        Err(e) => {
            // Не наша подпись, старая или чужая политика — не выполняем и не падаем
            eh_client::crash_log::write("policy", &e.to_string());
            return PolicyOutcome::Limits(false, vec![]);
        }
    };
    memory.remember_seq(channel, accepted.policy.seq);
    memory.save(&dir);
    match accepted.decision {
        Decision::Rollback(order) => {
            start_rollback(app, order, channel.to_string());
            PolicyOutcome::Rollback
        }
        Decision::Refused { order_id, reason } => {
            memory.mark_done(&order_id);
            memory.save(&dir);
            if let Some(svc) = service(app) {
                let r = eh_shared::update_job::UpdaterResult {
                    id: order_id,
                    kind: "rollback".into(),
                    channel: channel.into(),
                    from_version: current.into(),
                    to_version: current.into(),
                    status: "refused".into(),
                    error: Some(reason),
                    ..Default::default()
                };
                app.rt.spawn(async move { svc.report(&r).await });
            }
            PolicyOutcome::Limits(accepted.policy.paused, accepted.policy.blocked)
        }
        Decision::Nothing => PolicyOutcome::Limits(accepted.policy.paused, accepted.policy.blocked),
    }
}

/// Команда отката: обязательное окно, загрузка начинается сразу. Настройки, вход и
/// установленные программы лежат вне папки приложения и не меняются.
fn start_rollback(app: &Rc<App>, order: RollbackOrder, channel: String) {
    if app.update.borrow().dialog_open || app.update.borrow().downloading {
        return;
    }
    app.update.borrow_mut().dialog_open = true;
    let ui = app.ui();
    let release = rollout::rollback_release(&order, &channel);
    ui.set_update_dialog_current(UpdateService::current_version().into());
    ui.set_update_dialog_next(order.target_version.clone().into());
    let reason = if order.reason.trim().is_empty() { "—".to_string() } else { order.reason.clone() };
    ui.set_update_dialog_notes(
        format!(
            "{}\n\n{}{}",
            t(
                "В этой версии нашли ошибку, поэтому Editor Helper возвращается к стабильной версии.",
                "A problem was found in this version, so Editor Helper is returning to the stable version."
            ),
            t("Причина: ", "Reason: "),
            reason
        )
        .into(),
    );
    ui.set_update_dialog_progress(0.0);
    ui.set_update_dialog_progress_text(t("Настройки, вход и установленные программы сохраняются.", "Settings, sign-in and installed programs are kept.").into());
    ui.set_update_dialog_open(true);
    let weak = Rc::downgrade(app);
    let (o, c) = (order.clone(), channel.clone());
    ui.on_update_dialog_go(move || {
        if let Some(app) = weak.upgrade() {
            download_and_run(&app, rollout::rollback_release(&o, &c), true, Some((o.clone(), c.clone())));
        }
    });
    let weak = Rc::downgrade(app);
    ui.on_update_dialog_close(move || {
        if let Some(app) = weak.upgrade() {
            if let Some(c) = app.update.borrow().cancel.clone() {
                c.cancel();
            }
            app.installs.suspend_all(Duration::from_secs(2));
            let _ = slint::quit_event_loop();
        }
    });
    download_and_run(app, release, true, Some((order, channel)));
}

/// Описание релиза на языке интерфейса.
fn notes_text(release: &UpdateRelease) -> String {
    let notes = release.notes_for(!is_russian());
    if notes.trim().is_empty() {
        l("No release notes attached to this release.")
    } else {
        notes.to_string()
    }
}

fn show_update_dialog(app: &Rc<App>, release: UpdateRelease) {
    if app.update.borrow().dialog_open {
        return;
    }
    app.update.borrow_mut().dialog_open = true;
    let ui = app.ui();
    ui.set_update_dialog_current(UpdateService::current_version().into());
    ui.set_update_dialog_next(format!("{}{}", release.version, if release.prerelease { t(" (предрелиз)", " (pre-release)") } else { String::new() }).into());
    ui.set_update_dialog_notes(notes_text(&release).into());
    ui.set_update_dialog_progress_text(Default::default());
    ui.set_update_dialog_progress(0.0);
    ui.set_update_dialog_busy(false);
    ui.set_update_dialog_button(l("Update now").into());
    ui.set_update_dialog_open(true);
    let weak = Rc::downgrade(app);
    ui.on_update_dialog_go(move || {
        if let Some(app) = weak.upgrade() {
            download_and_run(&app, release.clone(), true, None);
        }
    });
    let weak = Rc::downgrade(app);
    ui.on_update_dialog_close(move || {
        if let Some(app) = weak.upgrade() {
            // Обновление обязательно: окно закрыли без установки — закрываем приложение
            if let Some(c) = app.update.borrow().cancel.clone() {
                c.cancel();
            }
            app.installs.suspend_all(Duration::from_secs(2));
            let _ = slint::quit_event_loop();
        }
    });
}

pub fn install_update(app: &Rc<App>) {
    eh_shared::diagnostics::info("updates", "Начата загрузка и проверка обновления");
    let Some(release) = app.update.borrow().pending.clone() else { return };
    download_and_run(app, release, false, None);
}

pub fn cancel_update(app: &Rc<App>) {
    if let Some(c) = app.update.borrow().cancel.clone() {
        c.cancel();
    }
}

/// Скачать, проверить сумму и подпись, запустить установщик в режиме --update и выйти.
/// При любой ошибке приложение остаётся на текущей версии.
fn download_and_run(app: &Rc<App>, release: UpdateRelease, from_dialog: bool, rollback: Option<(RollbackOrder, String)>) {
    let Some(svc) = service(app) else { return };
    if app.update.borrow().downloading {
        return;
    }
    let cancel = CancelFlag::default();
    {
        let mut u = app.update.borrow_mut();
        u.downloading = true;
        u.progress = 0.0;
        u.cancel = Some(cancel.clone());
        u.status = UpdateStatus::Downloading;
    }
    let ui = app.ui();
    if from_dialog {
        ui.set_update_dialog_busy(true);
        ui.set_update_dialog_button(t("Обновление…", "Updating…").into());
        ui.set_update_dialog_progress_text(t("Скачивание…", "Downloading…").into());
    }
    app.render_settings();
    let folder = eh_client::paths::updates_root();
    app.rt.spawn(async move {
        let progress = |received: i64, total: i64| {
            post(move |app| {
                let fraction = if total > 0 { received as f32 / total as f32 } else { 0.0 };
                let text = if total > 0 {
                    lf("Downloading… {0} of {1}", &[&eh_client::format::file_size(received), &eh_client::format::file_size(total)])
                } else {
                    format!("{} {}", t("Скачивание…", "Downloading…"), eh_client::format::file_size(received))
                };
                app.update.borrow_mut().progress = fraction;
                let ui = app.ui();
                ui.set_update_dialog_progress(fraction);
                ui.set_update_dialog_progress_text(text.into());
                if app.page.get() == Page::Settings {
                    app.render_settings();
                }
            });
        };
        let result = svc.download_verified(&release, &folder, &progress, &cancel).await.and_then(|v| match &rollback {
            // Команда отката называет точный файл: другой, даже подписанный, не подходит
            Some((order, _)) if !v.sha256.eq_ignore_ascii_case(&order.installer_sha256) => {
                let _ = std::fs::remove_file(&v.path);
                Err(t("Файл отката не совпал с командой сервера.", "The rollback file does not match the server order."))
            }
            _ => Ok(v),
        });
        post(move |app| {
            let ui = app.ui();
            app.update.borrow_mut().downloading = false;
            match result {
                Ok(verified) => {
                    let installer = verified.path.clone();
                    ui.set_update_dialog_progress(1.0);
                    ui.set_update_dialog_progress_text(
                        t("Проверка… целостность подтверждена. Установка — приложение закроется", "Verified. Installing — the app will close").into(),
                    );
                    app.update.borrow_mut().status = UpdateStatus::Starting;
                    app.render_settings();
                    let dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|p| p.to_path_buf())).unwrap_or_default();
                    let weak = Rc::downgrade(app);
                    slint::Timer::single_shot(Duration::from_millis(700), move || {
                        // Обновлятор (отдельный процесс) дождётся выхода, проверит файл ещё раз,
                        // поставит версию, убедится, что она запускается, а нет — вернёт прежнюю.
                        // Без обновлятора (сборка разработчика) — прежний путь через установщик
                        let launched = match eh_client::rollout::bundled_updater() {
                            Some(updater) => {
                                let data = eh_client::paths::user_data();
                                let (id, kind, channel) = match &rollback {
                                    Some((order, channel)) => (order.id.clone(), "rollback", channel.clone()),
                                    None => (format!("update-{}", release.version), "update", if release.channel == "beta" { "beta" } else { "stable" }.to_string()),
                                };
                                let job = eh_shared::update_job::UpdaterJob {
                                    id: id.clone(),
                                    kind: kind.into(),
                                    channel,
                                    from_version: UpdateService::current_version(),
                                    to_version: release.version.clone(),
                                    installer: installer.display().to_string(),
                                    installer_sha256: verified.sha256.clone(),
                                    signature: verified.signature.clone(),
                                    install_dir: dir.display().to_string().trim_end_matches(['\\', '/']).to_string(),
                                    wait_pid: Some(std::process::id()),
                                    health_timeout_seconds: 120,
                                    created_at: chrono::Utc::now().timestamp(),
                                };
                                let r = eh_client::rollout::launch_updater(&data, &updater, &job);
                                if r.is_ok() && rollback.is_some() {
                                    // Одна команда — одна попытка: после возврата она не повторится
                                    let mut memory = RolloutMemory::load(&data);
                                    memory.mark_done(&id);
                                    memory.save(&data);
                                }
                                r
                            }
                            None => eh_client::updates::launch_update(&installer, &dir),
                        };
                        match launched {
                            Ok(()) => {
                                if let Some(app) = weak.upgrade() {
                                    app.installs.suspend_all(Duration::from_secs(2));
                                }
                                let _ = slint::quit_event_loop();
                            }
                            Err(e) => {
                                if let Some(app) = weak.upgrade() {
                                    reset_after_failure(&app, &lf("Update error: {0}", &[&e]));
                                }
                            }
                        }
                    });
                }
                Err(e) => {
                    let message = if cancel_requested(app) { l("Download canceled.") } else { lf("Could not download the update: {0}", &[&e]) };
                    reset_after_failure(app, &message);
                }
            }
        });
    });
}

fn cancel_requested(app: &App) -> bool {
    app.update.borrow().cancel.as_ref().is_some_and(|c| c.is_cancelled())
}

fn reset_after_failure(app: &Rc<App>, message: &str) {
    eh_shared::diagnostics::error("updates", message);
    {
        let mut u = app.update.borrow_mut();
        u.downloading = false;
        u.cancel = None;
        u.status = UpdateStatus::Failed(message.to_string());
    }
    let ui = app.ui();
    ui.set_update_dialog_busy(false);
    ui.set_update_dialog_button(t("Повторить", "Retry").into());
    ui.set_update_dialog_progress_text(
        format!("{message} {}", t("Приложение продолжает работу на текущей версии.", "The app keeps running on the current version.")).into(),
    );
    app.render_settings();
}

impl App {
    pub fn load_settings(self: &Rc<Self>) {
        self.render_settings();
        // Размер кэша установщиков считается в фоне
        let installs = self.installs.clone();
        self.rt.spawn_blocking(move || {
            let size = installs.cache_size();
            post(move |app| app.show_cache_size(size));
        });
    }

    fn show_cache_size(&self, size: u64) {
        let ui = self.ui();
        let mut data = ui.get_settings();
        data.cache_text = if size > 0 { lf("Taking up: {0}", &[&eh_client::format::file_size(size as i64)]) } else { l("Nothing is stored") }.into();
        data.cache_empty = size == 0;
        ui.set_settings(data);
    }

    pub fn render_settings(&self) {
        let ui = self.ui();
        let s = self.settings.borrow();
        let mut data = ui.get_settings();
        let catalog = self.catalog.borrow();
        data.language = if s.language.eq_ignore_ascii_case("ru") { "ru" } else { "en" }.into();
        data.download_folder = download_folder(&s).display().to_string().into();
        data.close_to_tray = crate::prefs::get_bool("CloseToTray", true);
        data.auto_launch = crate::prefs::get_bool(AUTO_LAUNCH_PREF, false);
        data.catalog_source = if catalog.is_remote() {
            format!("{} {}{}", l("Server"), s.api_base_url, if catalog.is_offline_copy() { format!(" ({})", l("offline copy")) } else { String::new() })
        } else {
            format!("{} {}", l("Local file"), eh_client::paths::catalog_file().display())
        }
        .into();
        data.data_folder = eh_client::paths::user_data().display().to_string().into();
        if data.cache_text.is_empty() {
            data.cache_text = "…".into();
        }
        ui.set_settings(data);

        let u = self.update.borrow();
        let (status, detail) = u.status.texts();
        let signed_in = self.session.borrow().as_ref().is_some_and(|s| s.is_authenticated());
        ui.set_update(UpdateState {
            signed_in,
            busy: u.busy,
            status: status.into(),
            detail: detail.into(),
            notes: u
                .pending
                .as_ref()
                .map(notes_text)
                .unwrap_or_default()
                .into(),
            available: u.pending.is_some(),
            version: u.pending.as_ref().map(|p| p.version.clone()).unwrap_or_default().into(),
            progress: u.progress,
            downloading: u.downloading,
            beta: u.beta,
            release_url: u.pending.as_ref().map(|p| p.html_url.clone()).filter(|h| eh_client::updates::is_safe_web_url(h)).unwrap_or_default().into(),
        });
    }

    pub fn set_language(self: &Rc<Self>, language: &str) {
        if self.settings.borrow().language.eq_ignore_ascii_case(language) {
            return;
        }
        {
            let mut s = self.settings.borrow_mut();
            s.language = language.to_string();
            s.save();
        }
        crate::strings::apply_language(language);
        self.update_account_button();
        self.toast(&l("Language changed"), true);
        self.load_page(Page::Settings);
    }

    pub fn choose_folder(self: &Rc<Self>) {
        let dialog = rfd::AsyncFileDialog::new().set_title(l("Download Location")).set_directory(download_folder(&self.settings.borrow()));
        let dialog = match crate::platform::DialogParent::of(self.hwnd.get()) {
            Some(p) => dialog.set_parent(&p),
            None => dialog,
        };
        self.rt.spawn(async move {
            let Some(folder) = dialog.pick_folder().await else { return };
            let path = folder.path().to_path_buf();
            // Проверка записи до сохранения: недоступная папка не должна сломать загрузки
            let probe = path.join(".eh-write-probe");
            let writable = std::fs::write(&probe, b"probe").and_then(|_| std::fs::remove_file(&probe)).is_ok();
            post(move |app| {
                if !writable {
                    app.toast(&l("Could not access the selected folder"), false);
                    return;
                }
                {
                    let mut s = app.settings.borrow_mut();
                    s.download_folder = Some(path.display().to_string());
                    s.save();
                }
                app.toast(&format!("{}: {}", l("Folder changed"), path.display()), true);
                app.render_settings();
            });
        });
    }

    pub fn clear_installers(self: &Rc<Self>) {
        let installs = self.installs.clone();
        self.rt.spawn_blocking(move || {
            let freed = installs.clear_cache();
            let left = installs.cache_size();
            post(move |app| {
                app.toast(&lf("Freed: {0}", &[&eh_client::format::file_size(freed as i64)]), true);
                app.show_cache_size(left);
            });
        });
    }

    pub fn set_close_to_tray(&self, on: bool) {
        crate::prefs::set_bool("CloseToTray", on);
        self.render_settings();
    }

    pub fn set_auto_launch(self: &Rc<Self>, on: bool) {
        crate::prefs::set_bool(AUTO_LAUNCH_PREF, on);
        eh_shared::diagnostics::info("settings", &format!("Auto-launch of installers: {}", if on { "on" } else { "off" }));
        self.render_settings();
        self.toast(&l(if on { "Installers will open automatically after downloading" } else { "Editor Helper will ask before opening installers" }), true);
    }
}
