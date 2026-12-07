//! EditorHelperSetup.exe: мастер установки, автообновление (`--update`) и деинсталлятор
//! (`--uninstall` или копия в папке `uninstall`). Коды выхода как у C#: 0 — успех,
//! 1 — ошибка установки, 2 — уже запущен другой установщик, 3 — повреждённый дистрибутив.
//!
//! Без вшитого пакета приложения установщик работает онлайн: ставит последнюю стабильную
//! версию с GitHub (см. `online`), проверив контрольную сумму и подпись.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[allow(dead_code)]
#[path = "../../eh-app/src/background.rs"]
mod background;

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::{Duration, Instant};

use eh_setup::args::SetupArgs;
use eh_setup::engine::{Engine, EngineOptions, InstallOptions, PayloadSource, Progress};
use eh_setup::online::{self, Release};
use eh_setup::uninstall::{UninstallOptions, Uninstaller};
use eh_setup::{embedded, log, sys};
use eh_shared::lang::t;
use eh_shared::tf;
use slint::ComponentHandle;

slint::include_modules!();

static EXIT_CODE: AtomicI32 = AtomicI32::new(0);
/// Онлайн-загрузку отменил пользователь (кнопкой или закрытием окна)
static CANCEL: AtomicBool = AtomicBool::new(false);
/// Идёт загрузка с GitHub: её можно прервать, в отличие от замены файлов
static DOWNLOADING: AtomicBool = AtomicBool::new(false);
/// Окно закрыли во время загрузки: выйти, как только она остановится
static QUIT_AFTER_CANCEL: AtomicBool = AtomicBool::new(false);

fn exit_with_logs(code: i32) -> ! {
    eh_shared::diagnostics::log(
        if code == 0 { eh_shared::diagnostics::Level::Info } else { eh_shared::diagnostics::Level::Error },
        "installer.exit",
        &format!("Завершение установщика: {code}"),
    );
    let _ = eh_shared::diagnostics::flush(Duration::from_secs(2));
    std::process::exit(code)
}

fn main() {
    eh_shared::diagnostics::init("installer.log");
    eh_shared::diagnostics::install_panic_hook("installer.panic");
    let args = SetupArgs::parse(std::env::args().skip(1));
    eh_setup::lang::init();
    log(&format!("start update={} uninstall={} self-check={}", args.update, args.uninstall, args.self_check));

    // Проверка готового дистрибутива при сборке: без окна, только код выхода
    if args.self_check {
        let code = match Engine::new(engine_options()).verify_embedded() {
            Ok(entries) => {
                log(&format!("self-check ok: {} files, {} MB", entries.len(), entries.iter().map(|e| e.size).sum::<u64>() / 1048576));
                0
            }
            Err(e) => {
                log(&format!("self-check failed: {e}"));
                eprintln!("{e}");
                3
            }
        };
        exit_with_logs(code);
    }

    // Два процесса, пишущих в одну папку, дали бы испорченную установку
    let Some(_guard) = sys::SingleInstance::acquire("Local\\EditorHelperSetup") else {
        log("another setup instance is running");
        if !args.update {
            message_box(t(
                "Установка или удаление Editor Helper уже выполняется. Дождитесь завершения и запустите снова.",
                "Editor Helper is already being installed or uninstalled. Wait until it finishes and start again.",
            ));
        }
        exit_with_logs(2);
    };

    let exe = std::env::current_exe().unwrap_or_default();
    let uninstall = args.uninstall || (!args.update && eh_setup::uninstall::is_uninstaller_copy(&exe));
    // Пакет не вшит — онлайн-установка последней стабильной версии. Вшит, но повреждён, —
    // ошибка, как раньше; автообновление без пакета тоже ошибка
    let mut online = false;
    if !uninstall {
        match Engine::new(engine_options()).has_payload() {
            Ok(true) => {}
            Ok(false) if !args.update => online = true,
            other => {
                log(&format!("payload check: {other:?}"));
                message_box(embedded::damaged());
                exit_with_logs(3);
            }
        }
    }
    log(&format!("online={online}"));

    select_backend();
    let ui = SetupWindow::new().expect("окно установщика");
    ui.global::<Theme>().set_motion(true);
    ui.global::<L>().set_english(eh_shared::lang::english());
    let state = Rc::new(State {
        ui: ui.as_weak(),
        args: args.clone(),
        running: Cell::new(false),
        installed: Cell::new(None),
        restored: Cell::new(false),
        bg: RefCell::new(background::SpaceBackground::new()),
        online,
        release: RefCell::new(None),
    });
    STATE.with(|s| *s.borrow_mut() = Some(state.clone()));
    wire(&state, &ui);
    if uninstall {
        start_uninstall_mode(&state, &ui);
    } else {
        start_setup_mode(&state, &ui);
    }
    start_background(&state);
    when_window_ready(&ui, 0);
    autopilot(&state, uninstall);
    if let Err(e) = ui.run() {
        log(&format!("ui: {e}"));
    }
    // Неудачное автообновление: прежняя версия на месте — открываем её, человек не
    // остаётся без приложения
    if args.update && state.installed.take().is_none() && state.restored.get() && !args.no_launch {
        if let Some(folder) = args.install_dir.clone().map(PathBuf::from).or_else(|| Engine::new(engine_options()).find_existing().map(|r| r.folder)) {
            sys::launch(&folder.join("EditorHelper.exe"));
        }
    }
    let code = EXIT_CODE.load(Ordering::Relaxed);
    log(&format!("exit {code}"));
    exit_with_logs(code);
}

struct State {
    ui: slint::Weak<SetupWindow>,
    args: SetupArgs,
    running: Cell<bool>,
    installed: Cell<Option<PathBuf>>,
    restored: Cell<bool>,
    bg: RefCell<background::SpaceBackground>,
    /// Онлайн-установка: версия и файлы — из последнего стабильного релиза на GitHub.
    online: bool,
    release: RefCell<Option<Release>>,
}

/// Для проверок: окно без активации и сразу в заданном месте (как у приложения).
fn select_backend() {
    let mut selector = slint::BackendSelector::new().backend_name("winit".into());
    let no_activate = std::env::var_os("EH_NO_ACTIVATE").is_some();
    let position = std::env::var("EH_WINDOW_POS").ok().and_then(|v| {
        let (x, y) = v.split_once(',')?;
        Some((x.trim().parse::<i32>().ok()?, y.trim().parse::<i32>().ok()?))
    });
    selector = selector.with_winit_window_attributes_hook(move |mut attrs| {
        if no_activate {
            attrs = attrs.with_active(false);
        }
        if let Some((x, y)) = position {
            attrs = attrs.with_position(slint::winit_030::winit::dpi::PhysicalPosition::new(x, y));
        }
        attrs.with_resizable(false)
    });
    let _ = selector.select();
}

fn wire(state: &Rc<State>, ui: &SetupWindow) {
    let s = state.clone();
    ui.on_close_window(move || {
        // Посреди замены файлов не закрываемся: журнал спасёт, но лучше не доводить.
        // Загрузку закрытие прерывает: недокачанный файл удаляется, потом выход
        if !s.running.get() {
            let _ = slint::quit_event_loop();
        } else if DOWNLOADING.load(Ordering::Relaxed) {
            QUIT_AFTER_CANCEL.store(true, Ordering::Relaxed);
            CANCEL.store(true, Ordering::Relaxed);
        }
    });
    // Alt+F4 и закрытие с панели задач посреди замены файлов тоже не закрывают окно
    let s = state.clone();
    ui.window().on_close_requested(move || {
        if !s.running.get() {
            return slint::CloseRequestResponse::HideWindow;
        }
        if DOWNLOADING.load(Ordering::Relaxed) {
            QUIT_AFTER_CANCEL.store(true, Ordering::Relaxed);
            CANCEL.store(true, Ordering::Relaxed);
        }
        slint::CloseRequestResponse::KeepWindowShown
    });
    ui.on_cancel_download(|| {
        if DOWNLOADING.load(Ordering::Relaxed) {
            log("download cancelled by the user");
            CANCEL.store(true, Ordering::Relaxed);
        }
    });
    let w = ui.as_weak();
    ui.on_minimize(move || {
        if let Some(ui) = w.upgrade() {
            ui.window().set_minimized(true);
        }
    });
    let w = ui.as_weak();
    ui.on_drag(move || {
        if let Some(ui) = w.upgrade() {
            use slint::winit_030::WinitWindowAccessor;
            ui.window().with_winit_window(|win| {
                let _ = win.drag_window();
            });
        }
    });
    let s = state.clone();
    ui.on_pointer_moved(move |x, y| s.bg.borrow_mut().pointer(x as f64, y as f64));
}

// ---------------------------------------------------------------------- установка

fn start_setup_mode(state: &Rc<State>, ui: &SetupWindow) {
    let engine = Engine::new(engine_options());
    ui.set_version_text(tf!("версия {}", "version {}", engine.version()).into());
    if state.online {
        ui.set_version_text("Проверяем последнюю версию на GitHub…".into());
        resolve_latest(state);
    }
    let mut folder = Engine::default_install_folder();
    if let Some(existing) = engine.find_existing() {
        let note = if existing.version != engine.version() && !existing.version.is_empty() {
            tf!(
                "Найдена версия {}. Файлы будут обновлены до {}; настройки и данные пользователя в %LOCALAPPDATA% не затрагиваются.",
                "Version {} was found. The files will be updated to {}; user settings and data in %LOCALAPPDATA% are not affected.",
                existing.version,
                engine.version()
            )
        } else {
            tf!(
                "Найдена версия {}. Установка продолжит поверх неё; настройки и данные пользователя в %LOCALAPPDATA% не затрагиваются.",
                "Version {} was found. Setup will install over it; user settings and data in %LOCALAPPDATA% are not affected.",
                existing.version
            )
        };
        ui.set_upgrade_note(note.into());
        folder = existing.folder;
    }
    ui.set_folder(folder.display().to_string().into());
    update_path_hint(ui, &engine);

    let w = ui.as_weak();
    ui.on_folder_edited(move |_| {
        if let Some(ui) = w.upgrade() {
            update_path_hint(&ui, &Engine::new(engine_options()));
        }
    });
    let w = ui.as_weak();
    ui.on_browse(move || {
        let Some(ui) = w.upgrade() else { return };
        let current = PathBuf::from(ui.get_folder().as_str());
        let mut dialog = rfd::FileDialog::new().set_title(t("Выберите папку для установки Editor Helper", "Choose a folder for Editor Helper"));
        if current.is_dir() {
            dialog = dialog.set_directory(&current);
        } else if let Some(parent) = current.parent().filter(|p| p.is_dir()) {
            dialog = dialog.set_directory(parent);
        }
        dialog = dialog.set_parent(&ui.window().window_handle());
        if let Some(dir) = dialog.pick_folder() {
            // Выбрана существующая папка не «Editor Helper» — ставим во вложенную
            let dir = if dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case(sys::APP_NAME)) || dir.read_dir().is_ok_and(|mut d| d.next().is_none()) {
                dir
            } else {
                dir.join(sys::APP_NAME)
            };
            ui.set_folder(dir.display().to_string().into());
            update_path_hint(&ui, &Engine::new(engine_options()));
        }
    });
    let s = state.clone();
    ui.on_install(move || run_install(&s));
    let s = state.clone();
    ui.on_retry(move || run_install(&s));
    let s = state.clone();
    ui.on_finish(move || {
        if let (Some(ui), Some(folder)) = (s.ui.upgrade(), s.installed.take()) {
            if ui.get_launch() && !sys::launch(&folder.join("EditorHelper.exe")) {
                message_box(&tf!(
                    "Не удалось запустить приложение. Запустите его вручную:\n{}",
                    "Could not launch the app. Start it manually:\n{}",
                    folder.join("EditorHelper.exe").display()
                ));
            }
        }
        let _ = slint::quit_event_loop();
    });

    if state.args.update {
        // Автообновление: без мастера, поверх текущей установки, с теми же ярлыками
        let target = state
            .args
            .install_dir
            .clone()
            .map(PathBuf::from)
            .or_else(|| engine.find_existing().map(|r| r.folder))
            .unwrap_or_else(Engine::default_install_folder);
        ui.set_folder(target.display().to_string().into());
        let (desktop, menu) = engine.detect_shortcuts();
        ui.set_desktop(desktop);
        ui.set_start_menu(menu);
        ui.set_progress_title(t("Обновление Editor Helper", "Updating Editor Helper").into());
        run_install(state);
    }
}

/// Онлайн-режим: какая версия будет установлена (в фоне, окно не ждёт сети).
fn resolve_latest(state: &Rc<State>) {
    let w = state.ui.clone();
    std::thread::spawn(move || {
        let result = online::latest();
        log(&format!("latest release: {:?}", result.as_ref().map(|r| r.version.clone())));
        let _ = slint::invoke_from_event_loop(move || {
            STATE.with(|s| {
                let Some(state) = s.borrow().clone() else { return };
                let Some(ui) = w.upgrade() else { return };
                match result {
                    Ok(release) => {
                        ui.set_version_text(tf!("Будет установлена последняя версия {} · {}", "The latest version {} will be installed · {}", release.version, size_text(release.size)).into());
                        if let Some(existing) = Engine::new(engine_options()).find_existing() {
                            let note = if existing.version == release.version {
                                tf!("Версия {} уже установлена. Установка обновит файлы; настройки и данные пользователя в %LOCALAPPDATA% не затрагиваются.", "Version {} is already installed. Setup will refresh the files; user settings and data in %LOCALAPPDATA% are not affected.", existing.version)
                            } else {
                                tf!(
                                    "Найдена версия {}. Будет установлена последняя версия {}; настройки и данные пользователя в %LOCALAPPDATA% не затрагиваются.", "Version {} was found. The latest version {} will be installed; user settings and data in %LOCALAPPDATA% are not affected.",
                                    existing.version, release.version
                                )
                            };
                            ui.set_upgrade_note(note.into());
                        }
                        *state.release.borrow_mut() = Some(release);
                    }
                    // Не страшно: при нажатии «Установить» запрос повторится
                    Err(e) => ui.set_version_text(tf!("Последнюю версию узнать не удалось: {e}", "Could not find out the latest version: {e}").into()),
                }
            });
        });
    });
}

fn size_text(bytes: u64) -> String {
    if bytes == 0 {
        return t("размер неизвестен", "size unknown").into();
    }
    tf!("{} МБ", "{} MB", decimal(bytes as f64 / 1048576.0))
}

/// Число с одним знаком после запятой: в русском — запятая, в английском — точка.
fn decimal(value: f64) -> String {
    let text = format!("{value:.1}");
    if eh_shared::lang::english() {
        text
    } else {
        text.replace('.', ",")
    }
}

fn update_path_hint(ui: &SetupWindow, engine: &Engine) {
    let folder = ui.get_folder().to_string();
    let need = engine.required_mb;
    if folder.trim().is_empty() {
        ui.set_path_hint("".into());
        ui.set_can_install(false);
        return;
    }
    let problems = eh_setup::requirements::folder_problems(&folder, need * 1048576, sys::free_space);
    let free = sys::free_space(Path::new(folder.trim()));
    let hint = match (problems.first(), free) {
        (Some(p), _) => p.clone(),
        (None, Some(f)) => tf!("Требуется ~{need} МБ · свободно {} ГБ", "About {need} MB required · {} GB free", decimal(f as f64 / 1073741824.0)),
        (None, None) => tf!("Требуется ~{need} МБ", "About {need} MB required"),
    };
    ui.set_path_hint(hint.into());
    ui.set_can_install(problems.is_empty());
}

fn run_install(state: &Rc<State>) {
    let Some(ui) = state.ui.upgrade() else { return };
    if state.running.replace(true) {
        return;
    }
    ui.set_error_text("".into());
    ui.set_stage(Stage::Progress);
    ui.set_progress_value(0.0);
    ui.set_progress_indeterminate(true);
    ui.set_progress_percent("".into());
    ui.set_progress_file("".into());
    ui.set_progress_detail(
        if state.args.update && state.args.wait_pid.is_some() {
            t("Ожидание закрытия приложения…", "Waiting for the app to close…")
        } else {
            t("Подготовка…", "Preparing…")
        }
        .into(),
    );
    let options = InstallOptions {
        folder: ui.get_folder().to_string(),
        desktop_shortcut: ui.get_desktop(),
        start_menu_shortcut: ui.get_start_menu(),
        register: !state.args.no_register,
    };
    let wait_pid = if state.args.update { state.args.wait_pid } else { None };
    let online = state.online;
    CANCEL.store(false, Ordering::Relaxed);
    let cached = state.release.borrow().clone();
    let w = ui.as_weak();
    std::thread::spawn(move || {
        if let Some(pid) = wait_pid {
            // Приложение, запустившее обновление, закрывается само; даём ему время
            sys::wait_for_pid(pid, 15000);
        }
        let mut engine_opts = engine_options();
        let last = std::sync::Mutex::new(Instant::now() - Duration::from_secs(1));
        let progress_ui = w.clone();
        let progress = move |p: Progress| {
            // Не чаще 30 раз в секунду, но этапы и 100% — всегда
            let mut l = last.lock().unwrap();
            if p.percent >= 0 && p.percent < 100 && l.elapsed() < Duration::from_millis(33) {
                return;
            }
            *l = Instant::now();
            let w = progress_ui.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = w.upgrade() {
                    ui.set_progress_indeterminate(p.percent < 0);
                    if p.percent >= 0 {
                        ui.set_progress_value(p.percent as f32 / 100.0);
                        ui.set_progress_percent(format!("{}%", p.percent).into());
                    }
                    if let Some(s) = p.stage {
                        ui.set_progress_detail(s.into());
                    }
                    if let Some(f) = p.file {
                        ui.set_progress_file(f.into());
                    }
                }
            });
        };
        // Онлайн: сначала последняя стабильная версия с GitHub, проверенная по сумме и подписи
        let mut download_dir = None;
        let prepared: Result<(), eh_setup::engine::InstallError> = if online {
            match cached.map(Ok).unwrap_or_else(online::latest) {
                Err(e) => Err(eh_setup::engine::InstallError { message: e, previous_restored: true }),
                Ok(release) => {
                    let dir = std::env::temp_dir().join(format!("EditorHelper-Online-{}", std::process::id()));
                    download_dir = Some(dir.clone());
                    let title = tf!("Загрузка Editor Helper {}", "Downloading Editor Helper {}", release.version);
                    progress(Progress { percent: if release.size > 0 { 0 } else { -1 }, stage: Some(format!("{title}…")), file: None });
                    set_downloading(&w, true);
                    let started = Instant::now();
                    let report = |done: u64, total: u64| {
                        let mb = |b: f64| decimal(b / 1048576.0);
                        let amount = if total > 0 {
                            tf!("{} из {} МБ", "{} of {} MB", mb(done as f64), mb(total as f64))
                        } else {
                            tf!("{} МБ", "{} MB", mb(done as f64))
                        };
                        let secs = started.elapsed().as_secs_f64();
                        let speed = if secs >= 0.5 { tf!(" · {} МБ/с", " · {} MB/s", mb(done as f64 / secs)) } else { String::new() };
                        progress(Progress {
                            percent: if total > 0 { (done * 100 / total).min(99) as i32 } else { -1 },
                            stage: Some(title.clone()),
                            file: Some(format!("{amount}{speed}")),
                        });
                    };
                    let downloaded = online::download(&release, &dir, &report, &|| CANCEL.load(Ordering::Relaxed));
                    set_downloading(&w, false);
                    // Строка «N из M МБ» относится только к загрузке: дальше распаковка
                    progress(Progress { percent: -1, stage: None, file: Some(String::new()) });
                    match downloaded {
                        Ok(installer) => {
                            log(&format!("downloaded {} ({})", release.installer_name, release.version));
                            engine_opts.payload = PayloadSource::Embedded(installer);
                            engine_opts.version = release.version.clone();
                            Ok(())
                        }
                        Err(e) => Err(eh_setup::engine::InstallError { message: e, previous_restored: true }),
                    }
                }
            }
        } else {
            Ok(())
        };
        let mut engine = Engine::new(engine_opts);
        let result = prepared.and_then(|()| engine.install(&options, &progress));
        if let Some(dir) = download_dir {
            let _ = std::fs::remove_dir_all(dir);
        }
        eh_shared::diagnostics::log(
            if result.is_ok() { eh_shared::diagnostics::Level::Info } else { eh_shared::diagnostics::Level::Error },
            "installer",
            &format!("install {}: {:?}", options.folder, result.as_ref().err()),
        );
        let folder = engine.installed_folder.clone();
        let _ = slint::invoke_from_event_loop(move || {
            STATE.with(|s| {
                let Some(state) = s.borrow().clone() else { return };
                state.running.set(false);
                if QUIT_AFTER_CANCEL.load(Ordering::Relaxed) && result.is_err() {
                    EXIT_CODE.store(1, Ordering::Relaxed);
                    let _ = slint::quit_event_loop();
                    return;
                }
                let Some(ui) = state.ui.upgrade() else { return };
                match result {
                    Ok(()) => {
                        let folder = folder.unwrap_or_else(|| PathBuf::from(options.folder.trim()));
                        EXIT_CODE.store(0, Ordering::Relaxed);
                        ui.set_progress_detail(t("Готово", "Done").into());
                        ui.set_progress_file("".into());
                        ui.set_done_text(tf!("Установлено в {}", "Installed to {}", folder.display()).into());
                        state.installed.set(Some(folder.clone()));
                        if state.args.update {
                            // Автообновление: сразу новая версия, мастер не нужен
                            let launch = !state.args.no_launch;
                            slint::Timer::single_shot(Duration::from_millis(500), move || {
                                if launch {
                                    sys::launch(&folder.join("EditorHelper.exe"));
                                }
                                let _ = slint::quit_event_loop();
                            });
                        } else {
                            slint::Timer::single_shot(Duration::from_millis(350), move || {
                                if let Some(ui) = state.ui.upgrade() {
                                    ui.set_stage(Stage::Done);
                                }
                            });
                        }
                    }
                    Err(e) => {
                        EXIT_CODE.store(1, Ordering::Relaxed);
                        state.restored.set(e.previous_restored);
                        ui.set_progress_detail(t("Установка прервана", "Installation interrupted").into());
                        ui.set_progress_file("".into());
                        ui.set_progress_percent("".into());
                        ui.set_progress_indeterminate(false);
                        ui.set_error_text(e.message.into());
                    }
                }
            });
        });
    });
}

thread_local! {
    static STATE: RefCell<Option<Rc<State>>> = const { RefCell::new(None) };
}

/// Загрузка идёт: показать «Отменить» (замену файлов отменить нельзя, там кнопки нет).
fn set_downloading(w: &slint::Weak<SetupWindow>, on: bool) {
    DOWNLOADING.store(on, Ordering::Relaxed);
    let w = w.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = w.upgrade() {
            ui.set_can_cancel(on);
        }
    });
}

// ---------------------------------------------------------------------- удаление

fn start_uninstall_mode(state: &Rc<State>, ui: &SetupWindow) {
    ui.set_uninstall_mode(true);
    let u = Uninstaller::new(UninstallOptions::default().with_test_overrides());
    ui.set_folder_text(
        match u.find_install() {
            Some(f) => tf!("Папка: {}", "Folder: {}", f.display()),
            None => t("Установка не найдена: файлы приложения уже отсутствуют. Удалятся оставшиеся ярлыки и запись в списке программ.", "The installation was not found: the application files are already gone. The remaining shortcuts and the entry in the list of programs will be removed.").into(),
        }
        .into(),
    );
    let s = state.clone();
    ui.on_uninstall(move || {
        let Some(ui) = s.ui.upgrade() else { return };
        if s.running.replace(true) {
            return;
        }
        ui.set_ustage(UStage::Progress);
        ui.set_progress_indeterminate(true);
        ui.set_progress_detail(t("Удаление файлов…", "Removing files…").into());
        let w = ui.as_weak();
        std::thread::spawn(move || {
            let u = Uninstaller::new(UninstallOptions::default().with_test_overrides());
            let folder = u.find_install();
            let pw = w.clone();
            let result = u.uninstall(folder.as_deref(), &move |p: Progress| {
                let w = pw.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = w.upgrade() {
                        ui.set_progress_indeterminate(p.percent < 0);
                        if p.percent >= 0 {
                            ui.set_progress_value(p.percent as f32 / 100.0);
                        }
                        if let Some(s) = p.stage {
                            ui.set_progress_detail(s.into());
                        }
                    }
                });
            });
            eh_shared::diagnostics::log(if result.failed.is_empty() { eh_shared::diagnostics::Level::Info } else { eh_shared::diagnostics::Level::Error }, "installer", &format!("uninstall {:?}: removed {}, failed {}", folder, result.removed, result.failed.len()));
            let _ = slint::invoke_from_event_loop(move || {
                STATE.with(|s| {
                    if let Some(state) = s.borrow().clone() {
                        state.running.set(false);
                    }
                });
                if let Some(ui) = w.upgrade() {
                    ui.set_done_note(
                        if result.failed.is_empty() {
                            t("Файлы приложения и ярлыки удалены.\nНастройки и данные аккаунта сохранены в %LOCALAPPDATA%\\EditorHelper.", "The application files and shortcuts were removed.\nSettings and account data are kept in %LOCALAPPDATA%\\EditorHelper.").to_string()
                        } else {
                            tf!("Не удалось удалить файлов: {} (они заняты другой программой).\nЗакройте её или перезагрузите компьютер и запустите удаление снова.", "Could not remove files: {} (they are in use by another program).\nClose it or restart the computer and run the uninstall again.", result.failed.len())
                        }
                        .into(),
                    );
                    ui.set_ustage(UStage::Done);
                }
            });
        });
    });
}

// ---------------------------------------------------------------------- окно и фон

/// HWND появляется после запуска цикла событий: тогда — скругление углов DWM.
fn when_window_ready(ui: &SetupWindow, attempt: u32) {
    let w = ui.as_weak();
    slint::Timer::single_shot(Duration::from_millis(if attempt == 0 { 0 } else { 25 }), move || {
        let Some(ui) = w.upgrade() else { return };
        match hwnd_of(ui.window()) {
            Some(hwnd) => round_corners(hwnd),
            None if attempt < 200 => when_window_ready(&ui, attempt + 1),
            None => {}
        }
    });
}

fn hwnd_of(window: &slint::Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match window.window_handle().window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}

#[cfg(windows)]
fn round_corners(hwnd: isize) {
    use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
    let round: u32 = 2; // DWMWCP_ROUND
    let dark: u32 = 1;
    // SAFETY: собственное окно; атрибуты 33 (углы) и 20 (тёмная рамка)
    unsafe {
        DwmSetWindowAttribute(hwnd as _, 33, &round as *const u32 as *const _, 4);
        DwmSetWindowAttribute(hwnd as _, 20, &dark as *const u32 as *const _, 4);
    }
}

#[cfg(not(windows))]
fn round_corners(_: isize) {}

fn start_background(state: &Rc<State>) {
    let timer = Box::leak(Box::new(slint::Timer::default()));
    let s = state.clone();
    let last = Cell::new(Instant::now());
    let started = Instant::now();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(16), move || {
        let Some(ui) = s.ui.upgrade() else { return };
        let scale = ui.window().scale_factor();
        let size = ui.window().size();
        let (w, h) = (size.width as f64 / scale as f64, size.height as f64 / scale as f64);
        if w < 1.0 || h < 1.0 || ui.window().is_minimized() {
            return;
        }
        let mut bg = s.bg.borrow_mut();
        let resized = (w, h) != bg.logical_size();
        if resized {
            bg.resize(w, h, scale);
        } else if last.get().elapsed() < Duration::from_millis(30) {
            return;
        }
        last.set(Instant::now());
        bg.step();
        ui.global::<Theme>().set_clock(started.elapsed().as_millis() as i64);
        if let Some((stars, nebula)) = bg.render() {
            ui.set_stars(image(stars));
            ui.set_nebula(image(nebula));
        }
    });
}

fn image(p: &tiny_skia::Pixmap) -> slint::Image {
    slint::Image::from_rgba8_premultiplied(slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(p.data(), p.width(), p.height()))
}

#[cfg(windows)]
fn message_box(text: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONINFORMATION, MB_OK};
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    // SAFETY: строки с нулём живут до конца вызова
    unsafe { MessageBoxW(std::ptr::null_mut(), wide(text).as_ptr(), wide(sys::APP_NAME).as_ptr(), MB_OK | MB_ICONINFORMATION) };
}

#[cfg(not(windows))]
fn message_box(text: &str) {
    eprintln!("{text}");
}

fn engine_options() -> EngineOptions {
    EngineOptions::default().with_test_overrides()
}

// ---------------------------------------------------------------------- проверки

/// `EH_SETUP_AUTOPILOT=<папка снимков>`: окно само проходит свои экраны (как человек,
/// кнопками мастера), снимает каждый (`take_snapshot`, без захвата экрана) и ставит в
/// `EH_SETUP_FOLDER`. Используется tools/setup/check.ps1 с тестовым ключом реестра.
fn autopilot(state: &Rc<State>, uninstall: bool) {
    let Some(dir) = engine_env_dir("EH_SETUP_AUTOPILOT") else { return };
    // Проверка без тестового ключа реестра (и папки — при установке) прошла бы по настоящей
    // установке пользователя: так однажды автоматические проверки и правили её. Отказ.
    let isolated = std::env::var_os("EH_SETUP_REGISTRY_KEY").is_some_and(|v| !v.is_empty())
        && (uninstall || state.args.update || engine_env_dir("EH_SETUP_FOLDER").is_some());
    if !isolated {
        log("autopilot refused: EH_SETUP_REGISTRY_KEY/EH_SETUP_FOLDER not set, real installation would be touched");
        message_box(t(
            "Автопроверка установщика запускается только с тестовыми EH_SETUP_REGISTRY_KEY и EH_SETUP_FOLDER.",
            "The installer self-check runs only with the test EH_SETUP_REGISTRY_KEY and EH_SETUP_FOLDER.",
        ));
        exit_with_logs(1);
    }
    let _ = std::fs::create_dir_all(&dir);
    let snap = {
        let dir = dir.clone();
        move |ui: &SetupWindow, name: &str| {
            if let Ok(buf) = ui.window().take_snapshot() {
                let _ = image_save(&dir.join(format!("{name}.png")), &buf);
            }
        }
    };
    let s = state.clone();
    let step = Rc::new(Cell::new(0u32));
    let timer = Box::leak(Box::new(slint::Timer::default()));
    let started = Instant::now();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(150), move || {
        let Some(ui) = s.ui.upgrade() else { return };
        let t = started.elapsed();
        let n = step.get();
        if uninstall {
            match n {
                0 if t > Duration::from_millis(1500) => {
                    snap(&ui, "u1-confirm");
                    ui.invoke_uninstall();
                    step.set(1);
                }
                1 if ui.get_ustage() == UStage::Done || ui.get_ustage() == UStage::Error => {
                    snap(&ui, "u2-result");
                    step.set(2);
                    slint::Timer::single_shot(Duration::from_millis(300), || {
                        let _ = slint::quit_event_loop();
                    });
                }
                _ => {}
            }
            return;
        }
        if s.args.update {
            // Обновление идёт само: снимок прогресса и итога, выход — по завершении
            if n == 0 && ui.get_stage() == Stage::Progress && t > Duration::from_millis(400) {
                snap(&ui, "up1-progress");
                step.set(1);
            } else if n == 1 && ui.get_error_text() != "" {
                snap(&ui, "up2-error");
                step.set(2);
            }
            return;
        }
        match n {
            0 if t > Duration::from_millis(1500) => {
                snap(&ui, "01-welcome");
                ui.set_stage(Stage::Options);
                step.set(1);
            }
            1 if t > Duration::from_millis(2300) => {
                snap(&ui, "02-options");
                if let Some(folder) = engine_env_dir("EH_SETUP_FOLDER") {
                    ui.set_folder(folder.display().to_string().into());
                    ui.invoke_folder_edited(folder.display().to_string().into());
                }
                ui.invoke_install();
                step.set(2);
            }
            2 if ui.get_stage() == Stage::Progress && t > Duration::from_millis(2600) => {
                snap(&ui, "03-progress");
                step.set(3);
            }
            3 if ui.get_stage() == Stage::Done => {
                snap(&ui, "04-done");
                ui.set_launch(false);
                ui.invoke_finish();
                step.set(4);
            }
            3 if ui.get_error_text() != "" => {
                snap(&ui, "03-error");
                step.set(4);
                let _ = slint::quit_event_loop();
            }
            _ => {}
        }
    });
}

fn engine_env_dir(name: &str) -> Option<PathBuf> {
    eh_setup::engine::env_path(name)
}

fn image_save(path: &Path, buf: &slint::SharedPixelBuffer<slint::Rgba8Pixel>) -> Result<(), String> {
    let file = std::io::BufWriter::new(std::fs::File::create(path).map_err(|e| e.to_string())?);
    let mut enc = png::Encoder::new(file, buf.width(), buf.height());
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(buf.as_bytes()).map_err(|e| e.to_string())
}
