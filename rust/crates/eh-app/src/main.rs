//! Editor Helper для Windows (Rust + Slint). Одна программа выполняет четыре роли:
//! главное окно, исполнитель распаковки RAR (`--eh-extract-worker`), копирование
//! плагина в папку редактора с правами администратора (`--eh-copy-worker`), его удаление
//! оттуда (`--eh-delete-worker`) и, для
//! проверок, самоснимок окна (`EH_SNAPSHOT_DIR`).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod background;
mod gpu_background;
mod notify;
mod perf;
mod platform;
mod prefs;
mod snapshot;
mod strings;
mod tray;
#[cfg(feature = "ui-script")]
mod uiscript;
mod window;

slint::include_modules!();

// те же, что preferred- и min- размеры MainWindow в app.slint
const WINDOW_PREFERRED: (f64, f64) = (1400.0, 860.0);
const WINDOW_MIN: (f64, f64) = (900.0, 520.0);

fn main() {
    perf::startup_stage("main");
    eh_shared::diagnostics::init(if std::env::args().nth(1).is_some_and(|s| s.starts_with("--eh-")) { "installer.log" } else { "editor-helper.log" });
    eh_client::crash_log::install_panic_hook();
    eh_shared::diagnostics::info("startup", &format!("Editor Helper {} запускается", eh_client::VERSION));
    // Исполнитель распаковки: без окна, задание в stdin
    if std::env::args().nth(1).as_deref() == Some(eh_client::install::worker::WORKER_FLAG) {
        exit_worker(eh_client::install::worker::worker_main());
    }
    // Копирование плагина в папку редактора с правами администратора (запущено через UAC)
    if std::env::args().nth(1).as_deref() == Some(eh_client::install::copier::COPY_FLAG) {
        let job = std::env::args().nth(2).map(std::path::PathBuf::from).unwrap_or_default();
        exit_worker(eh_client::install::copier::run_copy_worker(&job));
    }
    if std::env::args().nth(1).as_deref() == Some(eh_client::install::uninstaller::DELETE_FLAG) {
        let job = std::env::args().nth(2).map(std::path::PathBuf::from).unwrap_or_default();
        exit_worker(eh_client::install::uninstaller::run_delete_worker(&job));
    }
    // Ручное удаление программы с правами администратора: задание заново сверяется с реестром
    if std::env::args().nth(1).as_deref() == Some(eh_client::install::manual_uninstall::WORKER_FLAG) {
        let job = std::env::args().nth(2).map(std::path::PathBuf::from).unwrap_or_default();
        exit_worker(eh_client::install::manual_uninstall::run_worker(&job));
    }

    // Запуск по нажатию на уведомление Windows: ссылка editorhelper:… (разбирается строго)
    let open_link = match (std::env::args().nth(1).as_deref(), std::env::args().nth(2)) {
        (Some(notify::OPEN_FLAG), Some(uri)) => {
            let target = notify::Target::parse(&uri);
            if target.is_none() {
                eh_shared::diagnostics::warn("notify", "Ignored an unknown editorhelper: link at startup");
            }
            target
        }
        _ => None,
    };

    // Вторая копия не запускается: показываем уже открытое окно (и передаём ему ссылку)
    let _instance = match single_instance(open_link.as_ref()) {
        Some(guard) => guard,
        None => {
            let _ = eh_shared::diagnostics::flush(std::time::Duration::from_secs(1));
            return;
        }
    };
    // «Позже» из старого уведомления, когда программа уже закрыта: отвечать некому
    if matches!(open_link, Some(notify::Target::Launch { install: false, .. })) {
        return;
    }

    let mut selector = slint::BackendSelector::new().backend_name("winit".into());
    // Диагностика: другой рендерер Slint (femtovg — OpenGL по умолчанию, software)
    if let Ok(renderer) = std::env::var("EH_RENDERER") {
        selector = selector.renderer_name(renderer);
    }
    // Проверки: окно без активации (фокус остаётся у пользователя) и сразу в заданном месте
    // (EH_WINDOW_POS="x,y" в физических пикселях, например на втором мониторе)
    let no_activate = std::env::var_os("EH_NO_ACTIVATE").is_some();
    let position = std::env::var("EH_WINDOW_POS").ok().and_then(|v| {
        let (x, y) = v.split_once(',')?;
        Some((x.trim().parse::<i32>().ok()?, y.trim().parse::<i32>().ok()?))
    });
    // Визуальные проверки: размер окна (EH_WINDOW_SIZE="w,h", логические пиксели) и
    // развёрнутое окно (EH_WINDOW_MAXIMIZED=1)
    let size = std::env::var("EH_WINDOW_SIZE").ok().and_then(|v| {
        let (w, h) = v.split_once(',')?;
        Some((w.trim().parse::<f64>().ok()?, h.trim().parse::<f64>().ok()?))
    });
    let maximized = std::env::var_os("EH_WINDOW_MAXIMIZED").is_some_and(|v| v == "1");
    if no_activate || position.is_some() || size.is_some() {
        selector = selector.with_winit_window_attributes_hook(move |mut attrs| {
            if no_activate {
                attrs = attrs.with_active(false);
            }
            if let Some((x, y)) = position {
                attrs = attrs.with_position(slint::winit_030::winit::dpi::PhysicalPosition::new(x, y));
            }
            if let Some((w, h)) = size {
                attrs = attrs.with_inner_size(slint::winit_030::winit::dpi::LogicalSize::new(w, h));
            }
            attrs
        });
    }
    if let Err(e) = selector.select() {
        eh_client::crash_log::write("startup", &format!("backend: {e}"));
    }

    // Признак здоровья для обновлятора: версия стартовала, «здорова» — через несколько
    // секунд работы окна (см. ниже)
    let data_dir = eh_client::paths::user_data();
    let version = eh_client::updates::UpdateService::current_version();
    eh_client::rollout::mark_started(&data_dir, &version);

    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().thread_name("eh-worker").build().expect("tokio");
    perf::startup_stage("runtime");
    let ui = MainWindow::new().expect("главное окно");
    perf::startup_stage("window_created");
    let app = app::App::start(&ui, runtime.handle().clone());

    // размер под монитор до показа: 1400×860 не влезает при 150% и на 1366×768
    if size.is_none() && !maximized {
        if let Some((work, monitor_scale)) = window::work_area(position) {
            // масштаб, заданный Slint вручную, важнее масштаба монитора
            let scale = std::env::var("SLINT_SCALE_FACTOR").ok().and_then(|v| v.parse::<f64>().ok()).filter(|s| *s > 0.0).unwrap_or(monitor_scale);
            let (fit, centered) = window::fit_initial(WINDOW_PREFERRED, WINDOW_MIN, work, scale);
            ui.window().set_size(slint::LogicalSize::new(fit.0 as f32, fit.1 as f32));
            if position.is_none() {
                ui.window().set_position(slint::PhysicalPosition::new(centered.0, centered.1));
            }
            let at = position.unwrap_or(centered);
            eh_shared::diagnostics::info(
                "window.geometry",
                &format!("initial {}x{} at {},{} (work area {}x{}, scale {scale:.2})", fit.0, fit.1, at.0, at.1, work.2, work.3),
            );
        }
    }
    ui.show().expect("показ окна");
    perf::startup_stage("show_requested");
    // winit создаёт настоящее окно только внутри цикла событий: HWND для подкласса
    // (перетаскивание, изменение размера) и трея появляется после его запуска
    app::App::when_window_ready(&app, 0);
    if let Some(target) = open_link {
        // Окно и каталог ещё готовятся: переход выполнится, когда каталог загрузится
        let app = app.clone();
        slint::Timer::single_shot(std::time::Duration::from_millis(300), move || app.open_target(target));
    }
    snapshot::maybe_start(&app);
    // Наблюдение за подвисаниями — после запуска: сама инициализация окна не в счёт
    slint::Timer::single_shot(std::time::Duration::from_secs(2), perf::start_stall_watch);
    slint::Timer::single_shot(std::time::Duration::from_secs(8), move || eh_client::rollout::mark_healthy(&data_dir, &version));
    if let Err(e) = slint::run_event_loop_until_quit() {
        eh_client::crash_log::write("event loop", &e.to_string());
    }
    drop(app);
    runtime.shutdown_timeout(std::time::Duration::from_secs(2));
    eh_shared::diagnostics::info("shutdown", "Приложение завершено");
    let _ = eh_shared::diagnostics::flush(std::time::Duration::from_secs(2));
}

fn exit_worker(code: i32) -> ! {
    eh_shared::diagnostics::log(
        if code == 0 { eh_shared::diagnostics::Level::Info } else { eh_shared::diagnostics::Level::Error },
        "worker",
        &format!("Исполнитель завершён: {code}"),
    );
    let _ = eh_shared::diagnostics::flush(std::time::Duration::from_secs(2));
    std::process::exit(code)
}

/// Именованный мьютекс сеанса: вторая копия находит окно первой и показывает его, а
/// ссылку из уведомления передаёт ему (WM_COPYDATA).
#[cfg(windows)]
fn single_instance(open_link: Option<&notify::Target>) -> Option<isize> {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    if std::env::var_os("EH_ALLOW_SECOND_INSTANCE").is_some() {
        return Some(0);
    }
    let name: Vec<u16> = "Local\\EditorHelper.Rust.SingleInstance".encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: создание именованного мьютекса; дескриптор живёт до конца процесса
    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        use windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW;
        let title: Vec<u16> = "Editor Helper".encode_utf16().chain(std::iter::once(0)).collect();
        let hwnd = unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) };
        if !hwnd.is_null() {
            let forwarded = open_link.is_some_and(|t| notify::forward_to_running(hwnd as isize, &t.to_uri()));
            if !forwarded {
                // Окно спрятано в трей: показать его может только сама программа — просим её
                if !notify::forward_to_running(hwnd as isize, &notify::Target::Home.to_uri()) {
                    window::bring_to_front(hwnd as isize);
                }
            }
        }
        return None;
    }
    Some(handle as isize)
}

#[cfg(not(windows))]
fn single_instance(_open_link: Option<&notify::Target>) -> Option<isize> {
    Some(0)
}
