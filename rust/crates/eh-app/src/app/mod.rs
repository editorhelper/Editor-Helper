//! Контроллер главного окна: состояние приложения живёт в потоке интерфейса (Rc), сетевые
//! и дисковые операции — в tokio. Результаты возвращаются в поток интерфейса через `post`.

mod account;
mod admin;
mod admin_auto;
mod admin_users;
mod background_ops;
mod cards;
mod cover_art;
pub(crate) mod detail;
mod installed;
mod logs;
mod pages;
mod settings;
mod uninstall;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Наибольшая частота кадров живого фона.
const MAX_BACKGROUND_FPS: u32 = 60;

use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use eh_client::admin::AdminService;
use eh_client::catalog::Catalog;
use eh_client::favorites::{DownloadsIndex, Favorites};
use eh_client::install::manager::{InstallManager, JobEvent, JobKind, JobSnapshot};
use eh_client::model::Resource;
use eh_client::session::SessionService;
use eh_client::settings::AppSettings;

use crate::background::SpaceBackground;
use crate::strings::{l, lf};
use crate::tray::{self, Tray};
use crate::{window, MainWindow, MenuItem, Page, Theme, Toast};

pub use pages::SectionSrc;

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

/// Выполнить действие в потоке интерфейса с доступом к приложению.
pub fn post(f: impl FnOnce(&Rc<App>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        let app = APP.with(|a| a.borrow().clone());
        if let Some(app) = app {
            f(&app);
        }
    });
}

/// Что ждёт ответа в модальном вопросе.
type ConfirmHandler = Box<dyn FnOnce(&Rc<App>, &str)>;
/// Что делать при выборе пункта всплывающего меню.
type MenuHandler = Box<dyn Fn(&Rc<App>, &str)>;

/// Недавние ответы проверки установки: (номер состояния системы, когда, ответ)
type Memo<T> = RefCell<HashMap<String, (u64, Instant, T)>>;

pub struct App {
    pub console: logs::ConsoleState,
    pub ui: slint::Weak<MainWindow>,
    pub rt: tokio::runtime::Handle,
    pub settings: RefCell<AppSettings>,
    pub session: RefCell<Option<Arc<SessionService>>>,
    pub catalog: RefCell<Arc<Catalog>>,
    pub favorites: RefCell<Arc<Favorites>>,
    pub downloads: Arc<DownloadsIndex>,
    pub installs: Arc<InstallManager>,
    pub admin: RefCell<Option<Arc<AdminService>>>,
    pub resources: RefCell<Option<Arc<Vec<Resource>>>>,
    pub page: Cell<Page>,
    pub content_version: Cell<u64>,
    /// Растёт при смене учётной записи: каталог прежней записи в память не попадает
    pub account_epoch: Cell<u64>,
    /// Установка, которую пользователь поставил в очередь за редактором: (версия, за кем)
    pub queue_after: RefCell<Option<(String, Vec<String>)>>,
    /// Очередь прошлого запуска уже продолжена (делается один раз, после входа)
    pub queue_restored: Cell<bool>,
    pub installed_memo: Memo<bool>,
    pub other_memo: Memo<Option<String>>,
    pub page_serial: Cell<i32>,
    pub sections: RefCell<Vec<SectionSrc>>,
    pub row_models: RefCell<Vec<Rc<VecModel<crate::CardData>>>>,
    pub covers: RefCell<HashMap<String, Option<slint::Image>>>,
    cover_lru: RefCell<std::collections::VecDeque<String>>,
    cover_checked: RefCell<HashMap<String, Instant>>,
    pub covers_pending: RefCell<HashSet<String>>,
    cover_retry: RefCell<HashMap<String, u8>>,
    cover_epoch: tokio::sync::watch::Sender<u64>,
    /// Обложки сервера, созданные в едином стиле: их клиент показывает живой сценой
    pub covers_generated: RefCell<HashSet<String>>,
    /// Из них — в фирменном стиле, но не из генератора: показываются только сценой из слоёв
    pub covers_restyled: RefCell<HashSet<String>>,
    /// Сцены обложек по программам (None — не удалась) и те, что рисуются сейчас
    pub cover_art: RefCell<HashMap<String, Option<crate::CoverArt>>>,
    art_lru: RefCell<std::collections::VecDeque<String>>,
    /// сцены, которые рисуются сейчас; true — среди задач есть срочная (наведение)
    pub art_pending: RefCell<HashMap<String, bool>>,
    /// Уведомления: одна модель на всё время — новое добавляется строкой, уходящее
    /// помечается, поэтому показанные уведомления не пересоздаются и не мигают.
    toasts: Rc<VecModel<Toast>>,
    toast_id: Cell<i32>,
    /// О технических работах уже сказали всплывающим сообщением в этом запуске.
    pub maintenance_noted: Cell<bool>,
    confirm: RefCell<Option<ConfirmHandler>>,
    menu: RefCell<Option<MenuHandler>>,
    pub search_timer: slint::Timer,
    pub installed: RefCell<installed::InstalledFilter>,
    pub detail: RefCell<Option<detail::DetailState>>,
    pub detail_models: detail::DetailModels,
    pub auth: RefCell<account::AuthState>,
    pub update: RefCell<settings::UpdateCtl>,
    pub admin_state: RefCell<admin::AdminState>,
    bg: RefCell<SpaceBackground>,
    bg_timer: slint::Timer,
    bg_last: Cell<Option<Instant>>,
    /// Кадр фона уже передан окну (для диагностики EH_PERF_BG)
    bg_last_image: Cell<bool>,
    /// Фон на видеокарте (под интерфейсом); недоступен — рисует процессор
    gpu_bg: RefCell<GpuBg>,
    gpu_frame: RefCell<crate::background::Frame>,
    gpu_since: Cell<Option<Instant>>,
    /// Часы анимаций интерфейса: стоят, пока окно свёрнуто или в трее
    anim: RefCell<AnimClock>,
    hz: u32,
    pub hwnd: Cell<isize>,
    pub tray: RefCell<Option<Tray>>,
    /// Показанные уведомления (ключ события → когда): без повторов одного события
    notified: RefCell<HashMap<String, Instant>>,
    /// Штатные удаления в работе (id версии → карточка, версия, несколько версий): если
    /// деинсталлятор не справится, по ним предлагается ручное удаление
    pub(crate) uninstall_targets: RefCell<HashMap<String, (Resource, Resource, bool)>>,
    /// Доступные обновления установленного (фоновая проверка каталога)
    pub package_updates: RefCell<Vec<eh_client::install::ledger::PackageUpdate>>,
    /// Номер запуска задачи по ресурсу и шла ли она при прошлом событии
    job_serials: RefCell<HashMap<String, (u64, bool)>>,
    /// Системные уведомления зарегистрированы (иначе — уведомление значка в трее)
    pub(crate) toasts_ready: Cell<bool>,
    /// Переход по уведомлению, который ждёт загрузки каталога
    pending_target: RefCell<Option<crate::notify::Target>>,
    /// Открытый вопрос о запуске установщика: одноразовый ключ его кнопок в уведомлении
    pub(crate) pending_launch: RefCell<Option<String>>,
    close_confirmed: Cell<bool>,
    pub reduced_motion: bool,
}

impl App {
    pub fn ui(&self) -> MainWindow {
        self.ui.upgrade().expect("главное окно живо")
    }

    // ------------------------------------------------------------------ запуск

    pub fn start(ui: &MainWindow, rt: tokio::runtime::Handle) -> Rc<App> {
        eh_client::paths::migrate_legacy_state();
        let settings = AppSettings::load();
        crate::perf::startup_stage("settings_loaded");
        crate::strings::apply_language(&settings.language);

        let session = settings.is_remote().then(|| SessionService::system(&settings.api_base_url));
        let session_for_catalog = session.clone().unwrap_or_else(|| SessionService::system(&settings.api_base_url));
        let (catalog, warning) = eh_client::catalog::from_settings(&settings, session_for_catalog);
        let favorites = Arc::new(match &session {
            Some(s) => Favorites::server(&settings.api_base_url, s.clone()),
            None => Favorites::local(eh_client::paths::favorites_file()),
        });

        let installs = Self::create_installs(&session, &rt);
        crate::perf::startup_stage("services_created");
        // Проверки (EH_REDUCED_MOTION=1, ключ -NoEffects скриптов замеров) — как системное
        // «уменьшить движение»: отдельной настройки эффектов у приложения нет
        let reduced_motion = window::prefers_reduced_motion() || std::env::var_os("EH_REDUCED_MOTION").is_some_and(|v| v == "1");

        let app = Rc::new(App {
            console: logs::ConsoleState::default(),
            ui: ui.as_weak(),
            rt: rt.clone(),
            settings: RefCell::new(settings),
            session: RefCell::new(session),
            catalog: RefCell::new(Arc::new(catalog)),
            favorites: RefCell::new(favorites),
            downloads: Arc::new(DownloadsIndex::open(eh_client::paths::downloads_index_file())),
            installs,
            admin: RefCell::new(None),
            resources: RefCell::new(None),
            page: Cell::new(Page::Home),
            content_version: Cell::new(0),
            account_epoch: Cell::new(0),
            queue_after: RefCell::default(),
            queue_restored: Cell::new(false),
            installed_memo: RefCell::default(),
            other_memo: RefCell::default(),
            page_serial: Cell::new(0),
            sections: RefCell::new(vec![]),
            row_models: RefCell::new(vec![]),
            covers: RefCell::new(HashMap::new()),
            cover_lru: RefCell::default(),
            cover_checked: RefCell::default(),
            covers_pending: RefCell::new(HashSet::new()),
            cover_retry: RefCell::new(HashMap::new()),
            cover_epoch: tokio::sync::watch::channel(0).0,
            covers_generated: RefCell::new(HashSet::new()),
            covers_restyled: RefCell::new(HashSet::new()),
            cover_art: RefCell::new(HashMap::new()),
            art_lru: RefCell::default(),
            art_pending: RefCell::new(HashMap::new()),
            toasts: Rc::new(VecModel::default()),
            toast_id: Cell::new(0),
            maintenance_noted: Cell::new(false),
            confirm: RefCell::new(None),
            menu: RefCell::new(None),
            search_timer: slint::Timer::default(),
            installed: RefCell::default(),
            detail: RefCell::new(None),
            detail_models: Default::default(),
            auth: RefCell::new(account::AuthState::default()),
            update: RefCell::new(settings::UpdateCtl::default()),
            admin_state: RefCell::new(admin::AdminState::default()),
            bg: RefCell::new(SpaceBackground::new()),
            bg_timer: slint::Timer::default(),
            bg_last: Cell::new(None),
            bg_last_image: Cell::new(false),
            gpu_bg: RefCell::new(GpuBg::Unknown),
            gpu_frame: RefCell::new(crate::background::Frame::default()),
            gpu_since: Cell::new(None),
            anim: RefCell::default(),
            hz: window::refresh_rate(),
            hwnd: Cell::new(0),
            tray: RefCell::new(None),
            notified: RefCell::default(),
            uninstall_targets: RefCell::default(),
            job_serials: RefCell::default(),
            package_updates: RefCell::default(),
            toasts_ready: Cell::new(false),
            pending_target: RefCell::new(None),
            pending_launch: RefCell::new(None),
            close_confirmed: Cell::new(false),
            reduced_motion,
        });
        APP.with(|a| *a.borrow_mut() = Some(app.clone()));

        app.wire(ui);
        logs::install(&app);
        app.apply_effects();
        ui.set_version(SharedString::from(eh_client::VERSION));
        app.update_account_button();
        app.load_page(Page::Home);
        crate::perf::startup_stage("home_requested");

        // Восстановление сессии и серверного избранного
        if let Some(s) = app.session.borrow().clone() {
            app.rt.spawn(async move {
                let user = s.restore().await;
                // смена аккаунта сбрасывает страницу (и отбрасывает её запросы) — её надо
                // загрузить заново, иначе главная навсегда оставалась в «Загрузке каталога»
                post(move |app| {
                    let signed_in = user.is_some();
                    app.on_account_changed(user, true);
                    if signed_in {
                        app.resume_queue();
                    }
                });
            });
        }
        if let Some(w) = warning {
            app.toast(w.as_str(), false);
        }

        // Уборка ненужных установщиков: при запуске, через 11 минут и затем раз в 6 часов
        app.sweep_installers();
        // Списки «Установленных приложений» и Program Files — заранее и в фоне: первая
        // сетка карточек не ждёт реестр в потоке интерфейса
        let ctx = app.installs.context().clone();
        app.rt.spawn_blocking(move || {
            let _ = ctx.system.uninstall_entries();
            let _ = ctx.system.uninstall_details();
            let _ = ctx.system.program_folders();
        });
        let sweep = slint::Timer::default();
        sweep.start(slint::TimerMode::Repeated, Duration::from_secs(11 * 60), || {
            post(|app| app.sweep_installers());
        });
        std::mem::forget(sweep);
        settings::start_update_watch(&app);
        account::start_access_watch(&app);
        app
    }

    fn create_installs(session: &Option<Arc<SessionService>>, rt: &tokio::runtime::Handle) -> Arc<InstallManager> {
        use eh_client::install::downloader::Downloader;
        use eh_client::install::installer::InstallContext;
        use eh_client::install::program_detection::ProgramDetection;
        let s = session.clone();
        let downloader = Downloader::new(
            reqwest::Client::builder().connect_timeout(Duration::from_secs(20)).build().unwrap_or_default(),
            Arc::new(move |r: reqwest::RequestBuilder| match &s {
                Some(s) => s.authorize(r),
                None => r,
            }),
        );
        let detection = Arc::new(ProgramDetection::new(eh_client::paths::user_data().join("installed-programs.json")));
        let mut ctx = InstallContext::system(eh_client::paths::installs_root(), Arc::new(downloader), detection);
        ctx.access = session.clone();
        ctx.choose_installer = Some(Arc::new(|candidates, root| Box::pin(detail::choose_installer(candidates, root))));
        ctx.confirm_launch = Some(Arc::new(|request| Box::pin(detail::confirm_launch(request))));
        ctx.auto_launch = Arc::new(|| crate::prefs::get_bool(settings::AUTO_LAUNCH_PREF, false));
        ctx.confirm_copy = Some(Arc::new(|request| Box::pin(detail::confirm_copy(request))));
        ctx.choose_folder = Some(Arc::new(|title, suggested| Box::pin(detail::choose_folder(title, suggested))));
        ctx.choose_option = Some(Arc::new(|question, options| Box::pin(detail::choose_option(question, options))));
        // Сценарные проверки: редакторы — в подменённых Program Files стенда, не настоящие
        #[cfg(feature = "ui-script")]
        if let Some(root) = std::env::var_os("EH_FAKE_PROGRAM_FILES").map(std::path::PathBuf::from) {
            ctx.system = Arc::new(FakeProgramFiles { real: ctx.system.clone(), root });
        }
        // сброс кэша реестра — запомненные ответы проверки установки тоже устарели
        let reset = ctx.invalidate.clone();
        ctx.invalidate = Arc::new(move || {
            cards::DETECT_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            reset()
        });
        let manager = InstallManager::new(ctx, eh_client::paths::updates_root(), rt.clone());
        manager.subscribe(Arc::new(|event, snap: &JobSnapshot| {
            let snap = snap.clone();
            post(move |app| app.on_job(event, snap));
        }));
        manager
    }

    /// Очередь установок, прерванная закрытием приложения, продолжается сама.
    fn resume_queue(self: &Rc<Self>) {
        if self.queue_restored.replace(true) || self.installs.saved_count() == 0 {
            return;
        }
        let installs = self.installs.clone();
        self.rt.spawn_blocking(move || {
            let resumed = installs.restore();
            if resumed.is_empty() {
                return;
            }
            post(move |app| {
                let names = resumed.iter().take(3).map(|j| format!("«{}»", j.title)).collect::<Vec<_>>().join(", ");
                let ru = crate::strings::is_russian();
                let more = if resumed.len() <= 3 {
                    ""
                } else if ru {
                    " и другие"
                } else {
                    " and others"
                };
                app.toast(&format!("{} {names}{more}", if ru { "Продолжаю установку:" } else { "Resuming installation:" }), false);
                app.refresh_card_labels();
                app.render_detail();
            });
        });
    }

    fn sweep_installers(&self) {
        let installs = self.installs.clone();
        self.rt.spawn_blocking(move || {
            let _ = installs.sweep_cache();
        });
    }

    // ------------------------------------------------------------------ привязка событий

    fn wire(self: &Rc<Self>, ui: &MainWindow) {
        ui.global::<crate::CoverRequests>().on_request(|id| {
            APP.with(|app| {
                if let Some(app) = app.borrow().as_ref() {
                    app.prepare_art(id.as_str());
                }
            });
        });
        ui.global::<crate::CoverRequests>().on_prewarm(|id| {
            APP.with(|app| {
                if let Some(app) = app.borrow().as_ref() {
                    app.prewarm_art(id.as_str());
                }
            });
        });
        macro_rules! on {
            ($method:ident, |$app:ident $(, $arg:ident)*| $body:expr) => {{
                ui.$method(move |$($arg),*| {
                    if let Some($app) = APP.with(|a| a.borrow().clone()) {
                        $body
                    }
                });
            }};
        }

        // Окно
        on!(on_minimize, |app| {
            #[cfg(feature = "ui-script")]
            crate::uiscript::trace("нажата кнопка «Свернуть» окна");
            app.ui().window().set_minimized(true)
        });
        on!(on_toggle_maximize, |app| {
            let w = app.ui();
            let max = w.window().is_maximized();
            w.window().set_maximized(!max);
        });
        on!(on_close_window, |app| app.request_close());
        on!(on_pointer_moved, |app, x, y| app.bg.borrow_mut().pointer(x as f64, y as f64));
        ui.window().on_close_requested(|| {
            let app = APP.with(|a| a.borrow().clone());
            match app {
                Some(app) if !app.close_confirmed.get() => {
                    app.request_close();
                    slint::CloseRequestResponse::KeepWindowShown
                }
                _ => slint::CloseRequestResponse::HideWindow,
            }
        });

        // Навигация и каталог
        on!(on_navigate, |app, page| app.load_page(page));
        on!(on_search, |app, q| app.on_search(q.to_string()));
        on!(on_clear_search, |app| app.clear_search());
        on!(on_open_resource, |app, id| app.open_resource(&id));
        on!(on_show_more, |app, i| app.show_more(i as usize));
        on!(on_retry_catalog, |app| {
            app.catalog.borrow().clear_cache();
            app.load_page(app.page.get());
        });
        on!(on_empty_action, |app| app.empty_action());
        on!(on_catalog_installed_toggled, |app, on| app.set_installed_only(on));
        on!(on_resume_last, |app| app.resume_last());
        on!(on_open_home_update, |app, id| app.open_home_update(&id));

        // Шапка, меню, уведомления, вопросы
        on!(on_account_clicked, |app| app.account_clicked());
        on!(on_menu_chosen, |app, id| app.menu_chosen(&id));
        on!(on_menu_dismiss, |app| app.close_menu());
        on!(on_dismiss_toast, |app, id| app.dismiss_toast(id));
        on!(on_confirm_answer, |app, answer| app.confirm_answer(&answer));
        on!(on_confirm_item_toggled, |app, index, value| app.confirm_item_toggled(index, value));

        // Вход
        on!(on_auth_start, |app| app.auth_start());
        on!(on_auth_cancel, |app| app.auth_cancel());
        on!(on_auth_close, |app| app.close_auth());

        // Настройки
        on!(on_set_language, |app, lang| app.set_language(&lang));
        on!(on_choose_folder, |app| app.choose_folder());
        on!(on_clear_cache, |app| app.clear_installers());
        on!(on_set_close_to_tray, |app, v| app.set_close_to_tray(v));
        on!(on_set_auto_launch, |app, v| app.set_auto_launch(v));
        on!(on_check_updates, |app| settings::check_updates(&app, true));
        on!(on_install_update, |app| settings::install_update(&app));
        on!(on_cancel_update, |app| settings::cancel_update(&app));
        on!(on_open_url, |app, url| app.open_url(&url));
        on!(on_open_support, |app| app.open_contact("support"));
        on!(on_open_contact, |app, kind| app.open_contact(&kind));
        on!(on_toggle_logs, |app| logs::toggle(&app));
        on!(on_logs_filter, |app| logs::refresh(&app, true));
        on!(on_logs_action, |app, action| logs::action(&app, &action));
        on!(on_open_data_folder, |app| {
            let _ = app;
            eh_client::platform::process::shell_open(&eh_client::paths::user_data().display().to_string());
        });

        // Страница ресурса
        on!(on_detail_back, |app| app.close_detail(true));
        on!(on_detail_primary, |app| app.detail_primary());
        on!(on_detail_secondary, |app| app.detail_secondary());
        on!(on_detail_cancel, |app| app.detail_cancel());
        on!(on_detail_favorite, |app| app.detail_favorite());
        on!(on_detail_version, |app, id| app.detail_version(&id));
        on!(on_detail_delete_files, |app| app.detail_delete_files());
        on!(on_detail_uninstall, |app| app.detail_uninstall());
        on!(on_card_quick, |app, id, action, x, top, below| app.card_quick(&id, &action, x, top, below));
        on!(on_detail_open_folder, |app| app.detail_open_folder());
        on!(on_detail_copy, |app, text| {
            crate::platform::copy_text(&text, app.hwnd.get());
            app.toast(&l("Copied"), false);
        });
        on!(on_menu_copy_telegram_id, |app| app.copy_profile_telegram_id());

        // Админка
        on!(on_admin_search, |app, _q| app.admin_render(true));
        on!(on_admin_filter, |app| app.admin_render(true));
        on!(on_admin_reload, |app| app.admin_reload());
        on!(on_admin_create, |app| app.admin_open_editor(None));
        on!(on_admin_run_import, |app| app.admin_run_import());
        on!(on_admin_auto_run, |app| app.admin_auto_run());
        on!(on_admin_auto_action, |app, key, action| app.admin_auto_action(&key, &action));
        on!(on_admin_user_find, |app| app.admin_user_find());
        on!(on_admin_user_unbind, |app| app.admin_user_unbind());
        on!(on_admin_edit, |app, id| app.admin_open_editor(Some(id.to_string())));
        on!(on_admin_action, |app, id, action| app.admin_action(&id, &action));
        on!(on_admin_page, |app, p| app.admin_go_page(p));
        on!(on_editor_save, |app| app.editor_save());
        on!(on_editor_cancel, |app| app.close_editor(false));
        on!(on_editor_add_package, |app| app.editor_add_package());
        on!(on_editor_remove_package, |app, i| app.editor_remove_package(i as usize));
        on!(on_editor_check_package, |app, i| app.editor_check_package(i as usize));
        on!(on_editor_pick_file, |app| app.editor_pick_file());
        on!(on_editor_pick_banner, |app| app.editor_pick_banner());
        on!(on_editor_generate_cover, |app| app.editor_generate_cover());
    }

    /// Ждём HWND окна (появляется после запуска цикла событий), затем `on_shown`.
    pub fn when_window_ready(app: &Rc<Self>, attempt: u32) {
        let weak = Rc::downgrade(app);
        slint::Timer::single_shot(Duration::from_millis(if attempt == 0 { 0 } else { 25 }), move || {
            let Some(app) = weak.upgrade() else { return };
            if window::hwnd_of(app.ui().window()).is_some() {
                app.on_shown();
            } else if attempt < 400 {
                Self::when_window_ready(&app, attempt + 1);
            } else {
                eh_client::crash_log::write("startup", "окно не получило HWND за 10 с: безрамочный режим и трей не включены");
            }
        });
    }

    /// Окно показано: подкласс для безрамочного режима, значок в трее, фон.
    pub fn on_shown(self: &Rc<Self>) {
        let ui = self.ui();
        if let Some(hwnd) = window::hwnd_of(ui.window()) {
            self.hwnd.set(hwnd);
            self.log_geometry("before frame change");
            let installed = window::install(hwnd);
            // разворот только после показа: при создании Slint сбрасывает его своим размером
            if std::env::var_os("EH_WINDOW_MAXIMIZED").is_some_and(|v| v == "1") {
                ui.window().set_maximized(true);
            }
            self.sync_hit_test();
            self.log_geometry("after frame change");
            // поздняя проверка: размер интерфейса не отстал от окна
            let weak = Rc::downgrade(self);
            slint::Timer::single_shot(Duration::from_secs(1), move || {
                if let Some(app) = weak.upgrade() {
                    app.log_geometry("1 s after start");
                }
            });
            // Внутри системного цикла перемещения окна таймеры и анимации продвигаются вручную
            // (EH_NO_MODAL_TICK — выключить, для сравнительных замеров)
            if std::env::var_os("EH_NO_MODAL_TICK").is_none() {
                window::on_modal_tick(slint::platform::update_timers_and_animations);
            }
            #[cfg(feature = "ui-script")]
            crate::uiscript::trace(&format!("окно: hwnd {hwnd:#x}, подкласс {installed}"));
            if !installed {
                eh_client::crash_log::write("startup", "подкласс окна не установлен: перетаскивание и изменение размера недоступны");
            }
            let tray = Tray::new(
                hwnd,
                Box::new(|| {
                    post(|app| app.bring_to_front());
                }),
            );
            *self.tray.borrow_mut() = tray;
            self.setup_tray();
            window::on_open_link(|uri| match crate::notify::Target::parse(uri) {
                Some(target) => post(move |app| app.open_target(target)),
                None => eh_shared::diagnostics::warn("notify", "Ignored an unknown editorhelper: link"),
            });
        }
        self.register_notifications();
        // облегчённый вид только с EH_RENDERER=software
        if std::env::var("EH_RENDERER").is_ok_and(|r| r.eq_ignore_ascii_case("software")) {
            self.ui().global::<Theme>().set_lite(true);
        }
        let weak = Rc::downgrade(self);
        crate::perf::install(self.ui().window(), move |state, api| {
            if let Some(app) = weak.upgrade() {
                app.on_render(state, api);
            }
        });
        self.start_background();
    }

    /// Размеры окна у Windows и у интерфейса: расхождение — интерфейс рисуется и ловит
    /// клики не там, где окно.
    pub(crate) fn log_geometry(&self, when: &str) {
        let ui = self.ui();
        let size = ui.window().size();
        let scale = ui.window().scale_factor();
        let text = match window::geometry(self.hwnd.get()) {
            Some((outer, client, dpi, zoomed)) => {
                let mismatch = client != (size.width as i32, size.height as i32);
                format!(
                    "{when}: window {}x{}{}, client {}x{}, ui {}x{} scale {scale:.2}, dpi {dpi}{}",
                    outer.0,
                    outer.1,
                    if zoomed { " maximized" } else { "" },
                    client.0,
                    client.1,
                    size.width,
                    size.height,
                    if mismatch { " — MISMATCH" } else { "" }
                )
            }
            None => format!("{when}: ui {}x{} scale {scale:.2}", size.width, size.height),
        };
        eh_shared::diagnostics::info("window.geometry", &text);
    }

    // ------------------------------------------------------------------ фон и эффекты

    /// Фон на видеокарте: в BeforeRendering (кадр уже очищен, интерфейс ещё не нарисован).
    /// Здесь нельзя менять свойства окна — только читать; изменения — через post.
    fn on_render(self: &Rc<Self>, state: &slint::RenderingState, api: &slint::GraphicsAPI) {
        match state {
            // Контекст OpenGL уходит вместе с поверхностью: при новой — заново
            slint::RenderingState::RenderingTeardown => *self.gpu_bg.borrow_mut() = GpuBg::Unknown,
            slint::RenderingState::BeforeRendering => {
                let mut gpu = self.gpu_bg.borrow_mut();
                if matches!(*gpu, GpuBg::Unknown) {
                    *gpu = match api {
                        slint::GraphicsAPI::NativeOpenGL { get_proc_address } if gpu_background_allowed() => {
                            match crate::gpu_background::GpuBackground::new(*get_proc_address) {
                                Ok(g) => {
                                    eh_shared::diagnostics::info("background", "Live background is drawn by the GPU");
                                    // Картинки процессорного фона больше не нужны: освободить
                                    post(|app| {
                                        app.ui().set_stars(slint::Image::default());
                                        app.ui().set_nebula(slint::Image::default());
                                    });
                                    GpuBg::Active(Box::new(g))
                                }
                                Err(e) => {
                                    eh_shared::diagnostics::warn("background", &format!("GPU background unavailable, CPU fallback: {e}"));
                                    GpuBg::Unavailable
                                }
                            }
                        }
                        _ => GpuBg::Unavailable,
                    };
                }
                let GpuBg::Active(g) = &mut *gpu else { return };
                let ui = self.ui();
                let size = ui.window().size();
                let scale = ui.window().scale_factor();
                let inset = ui.get_frame_inset() * scale;
                let area = crate::gpu_background::Area { x: inset, y: inset, w: size.width as f32 - 2.0 * inset, h: size.height as f32 - 2.0 * inset };
                // Проявление при запуске — как у содержимого окна (420 мс, ease-out)
                let since = *self.gpu_since.get().get_or_insert_with(Instant::now);
                self.gpu_since.set(Some(since));
                let x = (since.elapsed().as_secs_f32() / 0.42).min(1.0);
                let fade = if self.effects_on() { 1.0 - (1.0 - x) * (1.0 - x) } else { 1.0 };
                let mut frame = self.gpu_frame.borrow_mut();
                self.bg.borrow().describe(&mut frame);
                if let Err(e) = g.draw(&frame, (size.width, size.height), area, fade) {
                    eh_shared::diagnostics::warn("background", &format!("GPU background failed, CPU fallback: {e}"));
                    *gpu = GpuBg::Unavailable;
                    post(|app| app.ui().window().request_redraw());
                }
            }
            _ => {}
        }
    }

    /// Метрики для hit-test безрамочного окна (физические пиксели).
    fn sync_hit_test(&self) {
        use std::sync::atomic::Ordering;
        let ui = self.ui();
        let scale = ui.window().scale_factor();
        window::TOPBAR_PX.store((ui.get_topbar_height() * scale) as i32, Ordering::Relaxed);
        window::CAPTION_AREA_PX.store((ui.get_caption_area_width() * scale) as i32, Ordering::Relaxed);
    }

    fn gpu_background_active(&self) -> bool {
        matches!(*self.gpu_bg.borrow(), GpuBg::Active(_))
    }

    /// Анимации и живой фон. Отдельной настройки больше нет (у приложения один фирменный
    /// вид); выключает их только системное «уменьшить движение» Windows.
    pub fn effects_on(&self) -> bool {
        !self.reduced_motion
    }

    /// Системные уведомления: регистрация в HKCU (в фоне). Изолированный профиль проверок
    /// (EDITORHELPER_USER_DATA) не перехватывает ссылки у установленной программы —
    /// только если явно попросить (EH_REGISTER_NOTIFICATIONS=1).
    fn register_notifications(self: &Rc<Self>) {
        let isolated = std::env::var_os("EDITORHELPER_USER_DATA").is_some();
        if isolated && std::env::var_os("EH_REGISTER_NOTIFICATIONS").is_none_or(|v| v != "1") {
            eh_shared::diagnostics::info("notify", "Isolated profile: Windows notifications are not registered, tray notifications are used");
            return;
        }
        self.rt.spawn_blocking(|| {
            let result = std::env::current_exe().map_err(|e| e.to_string()).and_then(|exe| crate::notify::register(&exe));
            match &result {
                Ok(()) => eh_shared::diagnostics::info("notify", "Windows notifications are registered"),
                Err(e) => eh_shared::diagnostics::warn("notify", &format!("Windows notifications are unavailable: {e}")),
            }
            let ok = result.is_ok();
            post(move |app| app.toasts_ready.set(ok));
        });
    }

    pub fn apply_effects(self: &Rc<Self>) {
        let on = self.effects_on();
        self.ui().global::<Theme>().set_motion(on);
        self.start_background();
    }

    /// Шаг таймера фона: кадр монитора, пока окно видно и анимации включены, иначе 100 мс
    /// (только служебные проверки — свёрнутое окно не рисуется).
    fn background_period(&self) -> Duration {
        let hidden = window::MINIMIZED.load(std::sync::atomic::Ordering::Relaxed) || !self.ui().window().is_visible();
        if hidden || !self.effects_on() {
            Duration::from_millis(100)
        } else {
            Duration::from_micros(16_667)
        }
    }

    fn start_background(self: &Rc<Self>) {
        let period = self.background_period();
        let weak = Rc::downgrade(self);
        self.bg_timer.start(slint::TimerMode::Repeated, period, move || {
            if let Some(app) = weak.upgrade() {
                app.background_tick();
                let wanted = app.background_period();
                if wanted != period {
                    app.start_background();
                }
            }
        });
    }

    /// Кадр фона. Частота одна и та же у активного окна и у окна без фокуса (его видно —
    /// значит, оно должно быть плавным); стоп, когда окно свёрнуто, спрятано в трей или
    /// у него тянут край; без эффектов — один статичный кадр.
    fn background_tick(&self) {
        use std::sync::atomic::Ordering;
        let ui = self.ui();
        let minimized = window::MINIMIZED.load(Ordering::Relaxed) || !ui.window().is_visible();
        let effects = self.effects_on();
        // Пока окно только двигают, фон живёт; когда тянут за край, размер меняется каждый кадр
        let sizing = window::RESIZING.load(Ordering::Relaxed);
        // Часы анимаций (кольца главной, индикаторы, живые обложки) идут, только пока окно
        // видно, и после паузы продолжают с того же места
        let clock = if !minimized && effects && !sizing {
            Some(self.anim.borrow_mut().tick(Instant::now()))
        } else {
            self.anim.borrow_mut().pause();
            None
        };
        if let Some(ms) = clock {
            // спокойная жизнь обложки; наведение идёт по кадрам окна
            let theme = ui.global::<Theme>();
            if ms - theme.get_ambient_clock() >= ambient_step_ms() {
                theme.set_ambient_clock(ms);
            }
        }
        self.sync_hit_test();
        let scale = ui.window().scale_factor();
        let max = window::MAXIMIZED.load(Ordering::Relaxed);
        if ui.get_win_maximized() != max {
            ui.set_win_maximized(max);
        }

        let size = ui.window().size();
        let (w, h) = (size.width as f64 / scale as f64, size.height as f64 / scale as f64);
        let mut bg = self.bg.borrow_mut();
        let resized = (w, h) != bg.logical_size() || bg.logical_size().0 <= 0.0;
        if w < 1.0 || h < 1.0 {
            return;
        }
        if resized {
            bg.resize(w, h, scale);
        } else if !effects || minimized || sizing {
            // Без анимации фон рисуется один раз и стоит
            bg.pause();
            if !effects && !resized && self.bg_last.get().is_some() {
                return;
            }
            if minimized || sizing {
                return;
            }
        }
        // Потолок 60 кадров/с: на мониторе 144 Гц фон с частотой монитора занимал ~77% ядра,
        // а движение считается по времени кадра — на 60 оно не замедляется
        let fps = self.hz.clamp(1, MAX_BACKGROUND_FPS);
        let interval = bg.interval(Duration::from_secs_f64(1.0 / fps as f64));
        let now = Instant::now();
        if let Some(last) = self.bg_last.get() {
            if !resized && now - last < interval.mul_f64(0.85) {
                return;
            }
            if effects {
                bg.govern(now - last, interval);
            }
        }
        self.bg_last.set(Some(now));
        if effects {
            bg.step();
            // Часы колец и индикаторов идут с той же частотой, что и фон
            if let Some(ms) = clock {
                ui.global::<Theme>().set_clock(ms);
            }
        }
        // Фон рисует видеокарта в начале каждого кадра: нужен только сам кадр
        if self.gpu_background_active() {
            ui.window().request_redraw();
            return;
        }
        // Диагностика стоимости кадра (EH_PERF_BG, только для замеров): «redraw-only» —
        // фон один раз, дальше только перерисовка окна; «raster-only» — растр без передачи
        let mode = perf_bg_mode();
        if mode == PerfBg::RedrawOnly && self.bg_last_image.get() {
            ui.window().request_redraw();
            return;
        }
        // Кадр рисуется сразу в новые (обнулённые) буферы картинок — без копии растра
        if let Some(((sw, sh), (nw, nh))) = bg.raster_sizes() {
            let mut stars = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(sw, sh);
            let mut nebula = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(nw, nh);
            if bg.render_into(stars.make_mut_bytes(), nebula.make_mut_bytes()) && (mode != PerfBg::RasterOnly || !self.bg_last_image.get()) {
                ui.set_stars(slint::Image::from_rgba8_premultiplied(stars));
                ui.set_nebula(slint::Image::from_rgba8_premultiplied(nebula));
                self.bg_last_image.set(true);
            }
        }
    }

    // ------------------------------------------------------------------ уведомления

    pub fn toast(self: &Rc<Self>, text: &str, accent: bool) {
        #[cfg(feature = "ui-script")]
        crate::uiscript::trace(&format!("toast: {text}"));
        let id = self.toast_id.get() + 1;
        self.toast_id.set(id);
        if self.ui().get_toasts().row_count() == 0 {
            self.ui().set_toasts(ModelRc::from(self.toasts.clone()));
        }
        self.toasts.push(Toast { id, text: text.into(), accent, leaving: false });
        // Не больше трёх одновременно: самое старое уходит
        let shown: Vec<i32> = self.toasts.iter().filter(|t| !t.leaving).map(|t| t.id).collect();
        if shown.len() > 3 {
            self.dismiss_toast(shown[0]);
        }
        let weak = Rc::downgrade(self);
        slint::Timer::single_shot(Duration::from_millis(3800), move || {
            if let Some(app) = weak.upgrade() {
                app.dismiss_toast(id);
            }
        });
    }

    /// Уход уведомления: сначала пометка (интерфейс проигрывает уход и схлопывает место),
    /// потом строка убирается из модели.
    fn dismiss_toast(self: &Rc<Self>, id: i32) {
        let Some(row) = self.toasts.iter().position(|t| t.id == id && !t.leaving) else { return };
        let mut t = self.toasts.row_data(row).unwrap();
        t.leaving = true;
        self.toasts.set_row_data(row, t);
        let weak = Rc::downgrade(self);
        slint::Timer::single_shot(Duration::from_millis(420), move || {
            if let Some(app) = weak.upgrade() {
                if let Some(row) = app.toasts.iter().position(|t| t.id == id) {
                    app.toasts.remove(row);
                }
            }
        });
    }

    pub fn set_status(&self, text: &str) {
        self.ui().set_status_text(text.into());
    }

    // ------------------------------------------------------------------ вопросы и меню

    #[allow(clippy::too_many_arguments)]
    pub fn ask(&self, title: &str, message: &str, ok: &str, cancel: &str, extra: &str, handler: impl FnOnce(&Rc<App>, &str) + 'static) {
        self.ask_with_icon("", title, message, ok, cancel, extra, handler);
    }

    /// Вопрос с монохромным знаком: missing (нет программы), version (не та версия),
    /// unknown (версию не определить). Пустая отмена — кнопки «Отмена» нет.
    #[allow(clippy::too_many_arguments)]
    pub fn ask_with_icon(&self, icon: &str, title: &str, message: &str, ok: &str, cancel: &str, extra: &str, handler: impl FnOnce(&Rc<App>, &str) + 'static) {
        let ui = self.ui();
        ui.set_confirm_icon(icon.into());
        ui.set_confirm_title(title.into());
        ui.set_confirm_message(message.into());
        ui.set_confirm_ok(ok.into());
        ui.set_confirm_cancel(cancel.into());
        ui.set_confirm_extra(extra.into());
        ui.set_confirm_items(ModelRc::default());
        // Новый вопрос заменяет прежний: кнопки старого уведомления о запуске больше не действуют
        self.pending_launch.borrow_mut().take();
        *self.confirm.borrow_mut() = Some(Box::new(handler));
        ui.set_confirm_open(true);
    }

    /// Вопрос с пунктами, которые можно снять: обработчик получает ответ и отметки.
    #[allow(clippy::too_many_arguments)]
    pub fn ask_items(
        &self,
        icon: &str,
        title: &str,
        message: &str,
        ok: &str,
        cancel: &str,
        extra: &str,
        items: Vec<crate::ConfirmItem>,
        handler: impl FnOnce(&Rc<App>, &str, Vec<bool>) + 'static,
    ) {
        self.ask_with_icon(icon, title, message, ok, cancel, extra, move |app, answer| {
            let checked = app.ui().get_confirm_items().iter().map(|i| i.checked).collect();
            handler(app, answer, checked);
        });
        self.ui().set_confirm_items(ModelRc::new(VecModel::from(items)));
    }

    fn confirm_item_toggled(&self, index: i32, value: bool) {
        let items = self.ui().get_confirm_items();
        if let Some(mut item) = usize::try_from(index).ok().and_then(|i| items.row_data(i)) {
            item.checked = value;
            items.set_row_data(index as usize, item);
        }
    }

    pub(crate) fn confirm_answer(self: &Rc<Self>, answer: &str) {
        self.ui().set_confirm_open(false);
        self.pending_launch.borrow_mut().take();
        // обработчик забирается отдельной строкой: временное заимствование в `if let` живёт
        // до конца блока, а обработчик может открыть следующий вопрос (ask_with_icon снова
        // берёт confirm) — так «Удалить вручную…» закрывало приложение паникой
        let handler = self.confirm.borrow_mut().take();
        if let Some(handler) = handler {
            handler(self, answer);
        }
    }

    pub fn show_menu(&self, header: &str, subheader: &str, items: Vec<MenuItem>, x: f32, y: f32, handler: impl Fn(&Rc<App>, &str) + 'static) {
        self.show_menu_at(header, subheader, items, x, y, y, handler);
    }

    /// Меню у кнопки: `top` — её верх, `below` — где начинается меню под ней. Не хватает
    /// места внизу — окно откроет меню над кнопкой.
    #[allow(clippy::too_many_arguments)]
    pub fn show_menu_at(&self, header: &str, subheader: &str, items: Vec<MenuItem>, x: f32, top: f32, below: f32, handler: impl Fn(&Rc<App>, &str) + 'static) {
        let ui = self.ui();
        ui.set_menu_header(header.into());
        ui.set_menu_subheader(subheader.into());
        ui.set_menu_subheader_icon(SharedString::new());
        ui.set_menu_telegram_id(SharedString::new());
        ui.set_menu_items(ModelRc::new(VecModel::from(items)));
        ui.set_menu_x(x);
        ui.set_menu_y(below);
        ui.set_menu_anchor_top(top);
        *self.menu.borrow_mut() = Some(Box::new(handler));
        ui.set_menu_open(true);
    }

    pub fn close_menu(&self) {
        self.ui().set_menu_open(false);
        self.menu.borrow_mut().take();
    }

    fn menu_chosen(self: &Rc<Self>, id: &str) {
        let handler = self.menu.borrow_mut().take();
        self.ui().set_menu_open(false);
        if let Some(h) = handler {
            h(self, id);
        }
    }

    pub fn open_url(&self, url: &str) {
        if eh_client::updates::is_safe_web_url(url) {
            eh_client::platform::process::shell_open(url);
        }
    }

    pub fn open_contact(self: &Rc<Self>, kind: &str) {
        let url = if kind == "support" { eh_shared::links::SUPPORT_URL.to_string() } else { self.settings.borrow().telegram_channel_url.clone() };
        if !eh_shared::links::is_telegram_url(&url) {
            self.toast(&crate::strings::t("Ссылка на Telegram-канал не настроена.", "The Telegram channel link is not set up."), true);
            return;
        }
        #[cfg(feature = "ui-script")]
        if let Some(path) = std::env::var_os("EH_CAPTURE_LINKS_FILE") {
            self.rt.spawn_blocking(move || {
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                    let _ = writeln!(f, "{url}");
                }
            });
            return;
        }
        self.rt.spawn_blocking(move || {
            if !eh_client::platform::process::shell_open(&url) {
                eh_shared::diagnostics::warn("links", "Не удалось открыть Telegram");
                post(|app| app.toast(&crate::strings::t("Не удалось открыть Telegram", "Could not open Telegram"), true));
            }
        });
    }

    // ------------------------------------------------------------------ установки в фоне

    fn on_job(self: &Rc<Self>, event: JobEvent, snap: JobSnapshot) {
        // задача закончилась: установленное могло измениться
        if !snap.running {
            cards::DETECT_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let serial = self.job_serial(&snap);
        self.update_background_indicators();
        self.detail_on_job(&snap);
        self.refresh_card_labels();
        self.installed_on_job(&snap);
        match event {
            JobEvent::Finished => self.on_job_finished(&snap, serial),
            // Вопрос о запуске установщика сам показывает уведомление с кнопками
            JobEvent::NeedsUser if snap.asking_launch => {}
            JobEvent::NeedsUser => {
                if self.user_away() {
                    use eh_client::install::installer::InstallStage;
                    // Установщик скачан и ждёт подтверждения запуска — «нажмите, чтобы установить»
                    let downloaded =
                        matches!(snap.status.stage, InstallStage::Launching | InstallStage::Waiting | InstallStage::Extracting | InstallStage::Verifying);
                    let (line, button) = if downloaded {
                        (
                            if crate::strings::is_russian() {
                                format!("«{}» скачан.", snap.title)
                            } else {
                                format!("“{}” is downloaded.", snap.title)
                            },
                            if crate::strings::is_russian() { "Нажмите, чтобы установить." } else { "Click to install." },
                        )
                    } else {
                        (
                            lf("{0}: installation needs your attention", &[&snap.title]),
                            if crate::strings::is_russian() { "Нажмите, чтобы ответить." } else { "Click to respond." },
                        )
                    };
                    self.notify_event(
                        &format!("needs:{}:{serial}", snap.resource_id),
                        "Editor Helper",
                        vec![line, button.to_string()],
                        Some(l("Open Editor Helper")),
                        crate::notify::Target::Resource(snap.resource_id.clone()),
                        tray::Kind::Warning,
                    );
                    window::flash(self.hwnd.get(), true);
                }
            }
            JobEvent::Changed => {}
        }
    }

    pub(crate) fn user_away(&self) -> bool {
        use std::sync::atomic::Ordering;
        window::MINIMIZED.load(Ordering::Relaxed) || !window::ACTIVE.load(Ordering::Relaxed) || !self.ui().window().is_visible()
    }

    /// Номер запуска задачи по ресурсу: ключ уведомления, чтобы одно завершение не
    /// давало повторов, а следующее скачивание того же ресурса — давало.
    fn job_serial(&self, job: &JobSnapshot) -> u64 {
        let mut serials = self.job_serials.borrow_mut();
        let entry = serials.entry(job.resource_id.clone()).or_insert((0, false));
        if job.running && !entry.1 {
            entry.0 += 1;
        }
        entry.1 = job.running;
        entry.0
    }

    fn on_job_finished(self: &Rc<Self>, job: &JobSnapshot, serial: u64) {
        use eh_client::install::installer::InstallStage;
        if job.status.stage == InstallStage::Cancelled {
            return;
        }
        let ok = job.outcome.as_ref().is_some_and(|o| o.installed);
        let reason = job.outcome.as_ref().map(|o| o.message.clone()).unwrap_or_else(|| job.status.text.clone());
        let (text, kind) = match (job.kind, ok) {
            (JobKind::Package, true) => (
                if crate::strings::is_russian() {
                    "Установка успешно завершена. Программа готова к использованию.".to_string()
                } else {
                    "Installation finished. The program is ready to use.".to_string()
                },
                tray::Kind::Info,
            ),
            (JobKind::Package, false) => {
                (format!("{}{reason}", if crate::strings::is_russian() { "Ошибка установки: " } else { "Installation failed: " }), tray::Kind::Error)
            }
            (JobKind::Uninstall, true) => (
                if crate::strings::is_russian() {
                    "Программа удалена с компьютера.".to_string()
                } else {
                    "The program was removed from this computer.".to_string()
                },
                tray::Kind::Info,
            ),
            (JobKind::Uninstall, false) => {
                (format!("{}{reason}", if crate::strings::is_russian() { "Не удалось удалить: " } else { "Could not uninstall: " }), tray::Kind::Error)
            }
            (_, true) => (
                if crate::strings::is_russian() {
                    "Скачивание завершено. Нажмите, чтобы установить.".to_string()
                } else {
                    "Download finished. Click to install.".to_string()
                },
                tray::Kind::Info,
            ),
            (_, false) => (format!("{}{reason}", if crate::strings::is_russian() { "Ошибка скачивания: " } else { "Download failed: " }), tray::Kind::Error),
        };
        let key = format!("done:{}:{serial}", job.resource_id);
        // Итог удаления — всегда уведомлением Windows (окно деинсталлятора могло закрыть собой приложение)
        if job.kind == JobKind::Uninstall {
            self.notify_event(&key, &job.title, vec![text], None, crate::notify::Target::Installed, kind);
            let target = self.uninstall_targets.borrow_mut().remove(&job.resource_id);
            if let (Some((card, variant, several)), Some(o)) = (target, job.outcome.as_ref().filter(|o| o.fallback)) {
                self.offer_manual_uninstall(card, variant, several, o.message.clone());
            }
            return;
        }
        if self.user_away() {
            // Скачан файл программы — «нажмите, чтобы установить»: откроется карточка с кнопкой
            let button = match (job.kind, ok) {
                (JobKind::Download, true) => Some(if crate::strings::is_russian() { "Перейти к установке" } else { "Go to installation" }.to_string()),
                _ => Some(l("Open Editor Helper")),
            };
            self.notify_event(&key, &job.title, vec![text], button, crate::notify::Target::Resource(job.resource_id.clone()), kind);
        } else if !self.detail_is_for(&job.resource_id) {
            self.toast(&format!("{}: {text}", job.title), kind != tray::Kind::Error);
        }
    }

    fn update_background_indicators(&self) {
        let active = self.installs.active_jobs();
        let tray_ref = self.tray.borrow();
        let Some(tray) = tray_ref.as_ref() else { return };
        tray.set_menu_entries(self.tray_menu());
        if active.is_empty() {
            tray.taskbar(tray::TaskbarState::None, 0.0);
            tray.set_tooltip("Editor Helper");
            return;
        }
        if active.iter().any(|j| j.waiting_for_user) {
            tray.taskbar(tray::TaskbarState::Paused, 0.5);
        } else if active.iter().any(|j| j.status.percent.is_none()) {
            tray.taskbar(tray::TaskbarState::Indeterminate, 0.0);
        } else {
            let avg = active.iter().map(|j| j.status.percent.unwrap_or(0.0)).sum::<f64>() / active.len() as f64;
            tray.taskbar(tray::TaskbarState::Normal, avg / 100.0);
        }
        let first = &active[0];
        tray.set_tooltip(&if active.len() == 1 {
            format!("{}: {}", first.title, first.status.text)
        } else if crate::strings::is_russian() {
            format!("Editor Helper: задач в работе — {}", active.len())
        } else {
            format!("Editor Helper: {} tasks running", active.len())
        });
    }

    /// Сколько скачиваний и установок запускалось (для сценарных проверок).
    #[cfg(feature = "ui-script")]
    pub(crate) fn job_count(&self) -> usize {
        self.installs.job_count()
    }

    pub fn bring_to_front(&self) {
        // Проверки (EH_NO_ACTIVATE): окно не перехватывает фокус ни при каких событиях
        if std::env::var_os("EH_NO_ACTIVATE").is_some() {
            return;
        }
        let ui = self.ui();
        let _ = ui.show();
        window::flash(self.hwnd.get(), false);
        window::bring_to_front(self.hwnd.get());
    }

    // ------------------------------------------------------------------ закрытие

    /// Крестик окна: при «Закрывать в трей» окно прячется (работа в фоне продолжается),
    /// иначе программа завершается — с вопросом, если идёт скачивание или установка.
    fn request_close(self: &Rc<Self>) {
        if self.close_confirmed.get() {
            self.quit();
            return;
        }
        if self.settings.borrow().close_to_tray() && self.tray.borrow().is_some() {
            self.hide_to_tray();
            return;
        }
        if !self.installs.has_active_jobs() {
            self.quit();
            return;
        }
        self.confirm_quit_with_jobs(true);
    }

    /// Вопрос перед выходом во время скачивания или установки. `from_close` — нажат
    /// крестик окна (третья кнопка — свернуть), иначе «Выход» из меню значка.
    fn confirm_quit_with_jobs(self: &Rc<Self>, from_close: bool) {
        let active = self.installs.active_jobs();
        let mut names = active.iter().take(3).map(|j| format!("«{}»", j.title)).collect::<Vec<_>>().join(", ");
        if active.len() > 3 {
            names.push_str(if crate::strings::is_russian() { " и другие" } else { " and others" });
        }
        self.ask(
            &l("Close Editor Helper while installing?"),
            &lf("{0} is still being installed. Closing will stop it; the queue and already downloaded parts are kept, and the installation continues the next time Editor Helper starts.", &[&names]),
            &l("Close anyway"),
            &l("Cancel"),
            &if from_close { l("Minimize") } else { String::new() },
            move |app, answer| match answer {
                "ok" => {
                    app.close_confirmed.set(true);
                    app.quit();
                }
                "extra" => app.ui().window().set_minimized(true),
                _ => {}
            },
        );
    }

    fn quit(&self) {
        // Выход: задачи останавливаются, очередь и скачанное остаются до следующего запуска
        self.installs.suspend_all(Duration::from_secs(2));
        self.tray.borrow_mut().take();
        let _ = slint::quit_event_loop();
    }
}

/// Шаг часов спокойной жизни обложки, мс (EH_PERF_AMBIENT_STEP — только для замеров).
fn ambient_step_ms() -> i64 {
    static STEP: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *STEP.get_or_init(|| std::env::var("EH_PERF_AMBIENT_STEP").ok().and_then(|v| v.parse().ok()).filter(|v| (1..=200).contains(v)).unwrap_or(50))
}

/// Часы анимаций интерфейса в миллисекундах. Идут по реальному времени, но стоят, пока
/// окно не видно: после восстановления анимации продолжаются с того же кадра, без скачка
/// на всё время, пока окно было свёрнуто. Один долгий кадр двигает их не больше чем на 100 мс.
#[derive(Default)]
struct AnimClock {
    last: Option<Instant>,
    ms: f64,
}

impl AnimClock {
    const MAX_STEP: f64 = 0.1;

    fn tick(&mut self, now: Instant) -> i64 {
        if let Some(last) = self.last {
            self.ms += now.saturating_duration_since(last).as_secs_f64().min(Self::MAX_STEP) * 1000.0;
        }
        self.last = Some(now);
        self.ms as i64
    }

    fn pause(&mut self) {
        self.last = None;
    }
}

/// Кто рисует живой фон.
enum GpuBg {
    /// Ещё не пробовали (до первого кадра или после смены поверхности окна)
    Unknown,
    Active(Box<crate::gpu_background::GpuBackground>),
    /// Нет OpenGL, ошибка шейдера или GL — рисует процессор
    Unavailable,
}

/// Фон на видеокарте разрешён: не выключен для диагностики (EH_BG=cpu) и не идут
/// замеры процессорного пути (EH_PERF_BG).
fn gpu_background_allowed() -> bool {
    perf_bg_mode() == PerfBg::Normal && !std::env::var("EH_BG").is_ok_and(|v| v.eq_ignore_ascii_case("cpu"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PerfBg {
    Normal,
    RedrawOnly,
    RasterOnly,
}

/// Режим фона для замеров стоимости кадра (EH_PERF_BG); у пользователя всегда обычный.
fn perf_bg_mode() -> PerfBg {
    static MODE: std::sync::OnceLock<PerfBg> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("EH_PERF_BG").as_deref() {
        Ok("redraw-only") => PerfBg::RedrawOnly,
        Ok("raster-only") => PerfBg::RasterOnly,
        _ => PerfBg::Normal,
    })
}

pub fn for_each_card(models: &[Rc<VecModel<crate::CardData>>], mut f: impl FnMut(&mut crate::CardData) -> bool) {
    for m in models {
        for i in 0..m.row_count() {
            if let Some(mut card) = m.row_data(i) {
                if f(&mut card) {
                    m.set_row_data(i, card);
                }
            }
        }
    }
}

pub fn download_folder(settings: &AppSettings) -> PathBuf {
    settings.download_folder.as_ref().filter(|f| !f.trim().is_empty()).map(PathBuf::from).unwrap_or_else(eh_client::file_download::default_folder)
}

trait SettingsExt {
    fn close_to_tray(&self) -> bool;
}

impl SettingsExt for AppSettings {
    /// Флаг хранится в settings.json под своим именем; C#-клиент его просто не читает.
    fn close_to_tray(&self) -> bool {
        crate::prefs::get_bool("CloseToTray", true)
    }
}

/// Система для сценарных проверок: всё настоящее, кроме установок редакторов — они ищутся
/// только в папке стенда (EH_FAKE_PROGRAM_FILES), чтобы плагин не попал в настоящий After Effects.
#[cfg(feature = "ui-script")]
struct FakeProgramFiles {
    real: Arc<dyn eh_client::install::detector::SystemProbe>,
    root: std::path::PathBuf,
}

#[cfg(feature = "ui-script")]
impl eh_client::install::detector::SystemProbe for FakeProgramFiles {
    fn uninstall_entries(&self) -> Vec<(String, Option<String>)> {
        self.real.uninstall_entries()
    }
    fn program_folders(&self) -> Vec<(String, std::path::PathBuf)> {
        self.real.program_folders()
    }
    fn folder_has_exe(&self, path: &std::path::Path) -> bool {
        self.real.folder_has_exe(path)
    }
    fn registry_exists(&self, key: &str, value: Option<&str>) -> bool {
        self.real.registry_exists(key, value)
    }
    fn file_exists(&self, path: &std::path::Path) -> bool {
        self.real.file_exists(path)
    }
    fn file_version(&self, path: &std::path::Path) -> Option<String> {
        self.real.file_version(path)
    }
    fn expand(&self, path: &str) -> Vec<std::path::PathBuf> {
        self.real.expand(path)
    }
    fn editor_installs(&self, app: &str) -> Vec<(String, std::path::PathBuf)> {
        eh_client::install::detector::scan_editor_installs(std::slice::from_ref(&self.root), app)
    }
    fn uninstall_details(&self) -> Vec<eh_client::platform::registry::UninstallEntry> {
        self.real.uninstall_details()
    }
    fn app_paths(&self, exe: &str) -> Vec<std::path::PathBuf> {
        self.real.app_paths(exe)
    }
    fn program_roots(&self) -> Vec<std::path::PathBuf> {
        self.real.program_roots()
    }
    fn subdirs(&self, dir: &std::path::Path) -> Vec<std::path::PathBuf> {
        self.real.subdirs(dir)
    }
}
