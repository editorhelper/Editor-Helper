//! Страницы каталога: главная, «Всё», разделы, библиотека, загрузки. Поиск по уже
//! загруженному списку с паузой 140 мс, карточки порциями по 30 («Показать ещё»).

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use slint::{ModelRc, SharedString, VecModel};

use eh_client::model::{Resource, ResourceType};
use eh_client::search;

use eh_client::server_status::ServerHealth;

use super::{post, App};
use crate::strings::{l, lf};
use crate::{CardData, CardRow, HomeItem, Page, Section};

pub const CHUNK: usize = 30;

/// Тип ресурса коротко (метка в строках главной).
fn type_label(r: &Resource) -> String {
    match r.resource_type() {
        ResourceType::Script => l("Script"),
        ResourceType::Plugin => l("Plugin"),
        ResourceType::Program => l("Program"),
        _ => String::new(),
    }
}

/// Когда: «сегодня в 14:32», «вчера в 09:10», иначе дата (местное время).
fn when(ts: i64) -> String {
    use chrono::{Local, TimeZone};
    let Some(t) = Local.timestamp_opt(ts, 0).single() else { return String::new() };
    let today = Local::now().date_naive();
    let day = t.date_naive();
    if day == today {
        lf("today at {0}", &[&t.format("%H:%M").to_string()])
    } else if today.pred_opt() == Some(day) {
        lf("yesterday at {0}", &[&t.format("%H:%M").to_string()])
    } else {
        t.format("%d.%m.%Y").to_string()
    }
}

/// Раздел списка: заголовок, ресурсы, порядок и пути к скачанным файлам.
#[derive(Clone)]
pub struct SectionSrc {
    pub header: String,
    pub items: Vec<Resource>,
    pub keep_order: bool,
    pub paths: HashMap<String, String>,
    pub shown: usize,
}

fn page_order(p: Page) -> i32 {
    match p {
        Page::Home => 0,
        Page::All => 1,
        Page::Scripts => 2,
        Page::Plugins => 3,
        Page::Programs => 4,
        Page::Library => 8,
        Page::Downloads => 9,
        Page::Admin => 11,
        Page::Settings => 12,
    }
}

impl App {
    pub fn load_page(self: &Rc<Self>, page: Page) {
        #[cfg(feature = "ui-script")]
        crate::uiscript::trace(&format!("load_page {page:?}"));
        let ui = self.ui();
        let _ = page_order(page);
        self.close_detail(false);
        self.close_editor(true);
        self.close_menu();
        self.page.set(page);
        self.content_version.set(self.content_version.get() + 1);
        self.page_serial.set(self.page_serial.get() + 1);
        self.sections.borrow_mut().clear();
        self.row_models.borrow_mut().clear();
        ui.set_page(page);
        ui.set_page_serial(self.page_serial.get());
        ui.invoke_scroll_to_top();
        ui.set_catalog_query(SharedString::new());
        ui.set_catalog_appear(true);

        match page {
            Page::Home => self.load_home(),
            Page::All | Page::Scripts | Page::Plugins | Page::Programs | Page::Library | Page::Downloads => self.load_catalog_page(page),
            Page::Settings => self.load_settings(),
            Page::Admin => self.load_admin(),
        }
    }

    fn reset_catalog_ui(&self, title: &str, subtitle: &str) {
        let ui = self.ui();
        ui.set_catalog_title(title.into());
        ui.set_catalog_subtitle(subtitle.into());
        ui.set_catalog_searchable(false);
        ui.set_catalog_count(SharedString::new());
        ui.set_catalog_sections(ModelRc::default());
        ui.set_catalog_loading(false);
        ui.set_catalog_error_title(SharedString::new());
        ui.set_catalog_error_message(SharedString::new());
        ui.set_catalog_error_hint(SharedString::new());
        ui.set_catalog_empty_title(SharedString::new());
        ui.set_catalog_empty_message(SharedString::new());
        ui.set_catalog_empty_action(SharedString::new());
        ui.set_catalog_empty_kind("empty".into());
        ui.set_catalog_filterable(false);
        ui.set_catalog_checking(false);
    }

    /// Каталог с индикатором загрузки; при ошибке — понятное сообщение. Ответ, пришедший
    /// после смены страницы, отбрасывается.
    pub fn with_catalog(self: &Rc<Self>, show_spinner: bool, then: impl Fn(&Rc<App>, Arc<Vec<Resource>>) + Send + Sync + 'static) {
        let version = self.content_version.get();
        let account = self.account_epoch.get();
        let catalog = self.catalog.borrow().clone();
        let then = Arc::new(then);
        // каталог уже в памяти: страница собирается сразу и один раз; сервер спрашиваем
        // в фоне, только когда копия устарела, и пересобираем, если она изменилась
        let known = self.resources.borrow().clone().filter(|_| catalog.is_cached());
        if let Some(list) = known.clone() {
            then(self, list);
            if catalog.is_fresh() {
                // переход по уведомлению ждал каталог
                post(|app| app.run_pending_target());
                return;
            }
        } else if show_spinner {
            self.ui().set_catalog_loading(true);
        }
        let preview_allowed = self
            .session
            .borrow()
            .as_ref()
            .is_none_or(|s| !s.is_restricted() && (s.is_authenticated() || (!self.settings.borrow().require_authentication && s.token().is_none())));
        self.rt.spawn(async move {
            let preview = if known.is_none() && preview_allowed { catalog.cached_preview().await.map(Arc::new) } else { None };
            if let Some(list) = preview.clone() {
                let then = then.clone();
                post(move |app| {
                    if app.content_version.get() != version {
                        return;
                    }
                    *app.resources.borrow_mut() = Some(list.clone());
                    app.ui().set_catalog_loading(false);
                    app.set_status(&l("offline copy"));
                    then(app, list);
                });
            }
            let result = catalog.all().await;
            // что уже показано: каталог из памяти или офлайн-копия
            let preview = known.or(preview);
            post(move |app| {
                if app.content_version.get() != version {
                    // страницу сменили: свежий каталог всё равно запоминаем — следующая
                    // страница соберётся из него сразу
                    if let Ok(list) = result {
                        if app.account_epoch.get() == account {
                            *app.resources.borrow_mut() = Some(Arc::new(list));
                        }
                    }
                    return;
                }
                let ui = app.ui();
                ui.set_catalog_loading(false);
                match result {
                    Ok(list) => {
                        let list = Arc::new(list);
                        *app.resources.borrow_mut() = Some(list.clone());
                        if app.catalog.borrow().is_offline_copy() {
                            app.set_status(&l("offline copy"));
                        } else {
                            app.set_status(&l("Ready"));
                        }
                        // API жив, но работы могут быть объявлены: проверка не чаще раза в 2 минуты
                        app.check_server_health(version, Duration::from_secs(120));
                        if preview.as_ref().is_none_or(|old| old.as_ref() != list.as_ref()) {
                            then(app, list);
                        }
                        // Переход по уведомлению ждал каталог
                        app.run_pending_target();
                    }
                    Err(e) => {
                        let unreachable = e.status.is_none() || e.status.is_some_and(|s| s >= 500);
                        if unreachable {
                            app.check_server_health(version, Duration::from_secs(15));
                        }
                        if preview.is_some() && unreachable {
                            app.set_status(&l("offline copy"));
                            eh_shared::diagnostics::warn("catalog", "Using cached public catalog while server is unavailable");
                            return;
                        }
                        if preview.is_some() {
                            app.resources.borrow_mut().take();
                            app.row_models.borrow_mut().clear();
                            app.sections.borrow_mut().clear();
                            ui.set_catalog_sections(ModelRc::default());
                            ui.set_home_recent(ModelRc::default());
                        }
                        ui.set_catalog_error_title(l("Cannot load the catalog").into());
                        ui.set_catalog_error_message(e.message.as_str().into());
                        ui.set_catalog_error_hint(SharedString::new());
                        app.set_status(&l("Catalog unavailable"));
                        ui.set_catalog_checking(false);
                        // Главная показывает ошибку на месте новинок, с повтором загрузки
                        if app.page.get() == Page::Home {
                            ui.set_home_state(2);
                            ui.set_home_error(e.message.as_str().into());
                        }
                    }
                }
            });
        });
    }

    /// Почему сервер не ответил — в строке состояния и на месте ошибки каталога. Работы
    /// называются работами, только если о них сказал сервер или его статус-файл.
    fn check_server_health(self: &Rc<Self>, version: u64, max_age: Duration) {
        let catalog = self.catalog.borrow().clone();
        if !catalog.is_remote() {
            return;
        }
        self.rt.spawn(async move {
            let health = catalog.health(max_age).await;
            post(move |app| {
                let Some((title, message)) = health_text(&health) else {
                    app.ui().set_server_notice_title(SharedString::new());
                    app.ui().set_server_notice_text(SharedString::new());
                    return;
                };
                app.set_status(&title);
                // плашка над страницей держится, пока проблема есть (с офлайн-копией каталога тоже)
                app.ui().set_server_notice_title(title.clone().into());
                app.ui().set_server_notice_text(message.clone().into());
                let maintenance = matches!(health, ServerHealth::Maintenance { .. });
                if maintenance && !app.maintenance_noted.replace(true) {
                    app.toast(&format!("🔧 {title}"), true);
                }
                if app.content_version.get() != version {
                    return;
                }
                let ui = app.ui();
                if !ui.get_catalog_error_title().is_empty() {
                    ui.set_catalog_error_title(title.clone().into());
                    ui.set_catalog_error_message(message.clone().into());
                }
                if app.page.get() == Page::Home && ui.get_home_state() == 2 {
                    ui.set_home_error(format!("{title}. {message}").into());
                }
            });
        });
    }

    // ------------------------------------------------------------------ главная

    fn load_home(self: &Rc<Self>) {
        let ui = self.ui();
        ui.set_home_recent(ModelRc::default());
        ui.set_home_activity(ModelRc::default());
        self.refresh_home_updates();
        // Пока каталог не пришёл — заготовки вместо чисел, а не нули прошлой загрузки
        ui.set_home_state(0);
        ui.set_home_error(SharedString::new());
        self.with_catalog(false, move |app, resources| {
            let ui = app.ui();
            let count = |t: ResourceType| resources.iter().filter(|r| r.resource_type() == t).count() as i32;
            ui.set_home_scripts(count(ResourceType::Script));
            ui.set_home_plugins(count(ResourceType::Plugin));
            ui.set_home_programs(count(ResourceType::Program));
            ui.set_home_resources(resources.len() as i32);
            ui.set_home_state(1);
            app.refresh_home_activity(&resources);
            app.refresh_home_updates();
            let mut recent: Vec<Resource> = resources.to_vec();
            recent.sort_by(|a, b| b.published_at.cmp(&a.published_at));
            recent.truncate(3);
            let rows = app.rows_for(&recent, &HashMap::new());
            ui.set_home_recent(rows);
        });
    }

    /// Панель «Обновления»: найденная версия Editor Helper и обновления установленного,
    /// не больше трёх строк; в заголовке — когда проверяли последний раз.
    pub fn refresh_home_updates(&self) {
        if self.page.get() != Page::Home {
            return;
        }
        let mut items: Vec<HomeItem> = vec![];
        if let Some(release) = self.update.borrow().pending.clone() {
            items.push(HomeItem {
                id: "app-update".into(),
                title: "Editor Helper".into(),
                detail: lf("Installed version {0}", &[&eh_client::updates::UpdateService::current_version()]).into(),
                meta: format!("→ {}", release.version).into(),
            });
        }
        for u in self.package_updates.borrow().iter() {
            if items.len() >= 3 {
                break;
            }
            items.push(HomeItem {
                id: u.card_id.clone().into(),
                title: u.title.clone().into(),
                detail: lf("Installed version {0}", &[&u.installed]).into(),
                meta: format!("→ {}", u.available).into(),
            });
        }
        let note = crate::prefs::get_i64("LastUpdateCheck").map(|ts| lf("Checked {0}", &[&when(ts)])).unwrap_or_default();
        let ui = self.ui();
        ui.set_home_updates(ModelRc::new(VecModel::from(items)));
        ui.set_home_updates_note(note.into());
    }

    /// Панель «Последние действия»: недавно установленное через Editor Helper (с датой),
    /// затем скачанное — не больше трёх строк, без выдуманных событий.
    fn refresh_home_activity(&self, resources: &[Resource]) {
        let card_of = |key: &str| {
            let card_id = key.split('@').next().unwrap_or(key);
            resources.iter().find(|r| r.id.eq_ignore_ascii_case(card_id))
        };
        let mut items: Vec<HomeItem> = vec![];
        let mut installed = self.installs.context().ledger.all();
        installed.sort_by(|a, b| b.1.installed_at.cmp(&a.1.installed_at));
        for (key, record) in installed {
            if items.len() >= 3 {
                break;
            }
            let Some(card) = card_of(&key) else { continue };
            if items.iter().any(|i| i.id.as_str() == card.id) {
                continue;
            }
            let title = match record.version.as_deref().map(str::trim).filter(|v| !v.is_empty() && !card.title.contains(*v)) {
                Some(v) => format!("{} {v}", card.title),
                None => card.title.clone(),
            };
            items.push(HomeItem {
                id: card.id.clone().into(),
                title: title.into(),
                detail: if record.installed_at > 0 { lf("Installed {0}", &[&when(record.installed_at)]) } else { l("Installed") }.into(),
                meta: type_label(card).into(),
            });
        }
        for (id, _) in self.downloads.all().into_iter().rev() {
            if items.len() >= 3 {
                break;
            }
            let Some(card) = resources.iter().find(|r| r.id == id) else { continue };
            if items.iter().any(|i| i.id.as_str() == card.id) {
                continue;
            }
            items.push(HomeItem {
                id: card.id.clone().into(),
                title: card.title.clone().into(),
                detail: l("Downloaded").into(),
                meta: type_label(card).into(),
            });
        }
        self.ui().set_home_activity(ModelRc::new(VecModel::from(items)));
    }

    /// Строка панели «Обновления»: Editor Helper — окно обновления, остальное — карточка.
    pub fn open_home_update(self: &Rc<Self>, id: &str) {
        if id == "app-update" {
            self.open_target(crate::notify::Target::Updates);
        } else {
            self.open_resource(id);
        }
    }

    pub fn resume_last(self: &Rc<Self>) {
        let Some(resources) = self.resources.borrow().clone() else { return };
        if let Some(r) = self.downloads.all().into_iter().filter_map(|(id, _)| resources.iter().find(|r| r.id == id).cloned()).next_back() {
            self.open_resource(&r.id);
        }
    }

    // ------------------------------------------------------------------ каталог

    fn load_catalog_page(self: &Rc<Self>, page: Page) {
        let (title, subtitle) = match page {
            Page::All => (l("All"), l("Every resource in the catalog")),
            Page::Scripts => (l("Scripts"), l("Browse scripts")),
            Page::Plugins => (l("Plugins"), l("Browse plugins")),
            Page::Programs => (l("Programs"), l("Browse programs")),
            Page::Library => (l("My Library"), l("Everything you saved and downloaded")),
            _ => (l("Downloads"), l("Resources you have downloaded")),
        };
        self.reset_catalog_ui(&title, &subtitle);

        // Пустые библиотека и загрузки показываются без запроса каталога
        let downloaded = self.downloads.all();
        let saved_ids = self.favorites.borrow().all();
        let ui = self.ui();
        if page == Page::Downloads && downloaded.is_empty() {
            ui.set_catalog_empty_kind("downloads".into());
            ui.set_catalog_empty_title(l("No downloads yet").into());
            ui.set_catalog_empty_message(l("Downloaded resources will appear here").into());
            return;
        }
        if page == Page::Library && downloaded.is_empty() && saved_ids.is_empty() {
            ui.set_catalog_empty_kind("library".into());
            ui.set_catalog_empty_title(l("Your library is empty").into());
            ui.set_catalog_empty_message(l("Save resources with the heart button or download them — they will collect here").into());
            ui.set_catalog_empty_action(l("Browse catalog").into());
            return;
        }

        self.with_catalog(true, move |app, resources| {
            let ui = app.ui();
            let paths: HashMap<String, String> = app.downloads.all().into_iter().collect();
            let sections: Vec<SectionSrc> = match page {
                Page::Library => {
                    let saved: HashSet<String> = app.favorites.borrow().all().into_iter().collect();
                    let mut list = vec![];
                    let saved_items: Vec<Resource> = resources.iter().filter(|r| saved.contains(&r.id)).cloned().collect();
                    if !saved_items.is_empty() {
                        list.push(SectionSrc { header: l("Saved"), items: saved_items, keep_order: true, paths: paths.clone(), shown: 0 });
                    }
                    let owned: Vec<Resource> = app.downloads.all().into_iter().filter_map(|(id, _)| resources.iter().find(|r| r.id == id).cloned()).collect();
                    if !owned.is_empty() {
                        list.push(SectionSrc { header: l("Downloaded"), items: owned, keep_order: true, paths: paths.clone(), shown: 0 });
                    }
                    list
                }
                Page::Downloads => {
                    let owned: Vec<Resource> = app.downloads.all().into_iter().filter_map(|(id, _)| resources.iter().find(|r| r.id == id).cloned()).collect();
                    vec![SectionSrc { header: String::new(), items: owned, keep_order: true, paths, shown: 0 }]
                }
                _ => {
                    let items: Vec<Resource> = match page {
                        Page::Scripts => resources.iter().filter(|r| r.resource_type() == ResourceType::Script).cloned().collect(),
                        Page::Plugins => resources.iter().filter(|r| r.resource_type() == ResourceType::Plugin).cloned().collect(),
                        Page::Programs => resources.iter().filter(|r| r.resource_type() == ResourceType::Program).cloned().collect(),
                        _ => resources.to_vec(),
                    };
                    if items.is_empty() {
                        let (t, m) = match page {
                            Page::All => (l("The catalog is empty"), l("This section fills up as resources are added to the catalog")),
                            Page::Scripts => (l("No scripts yet"), l("This section fills up as resources are added to the catalog")),
                            Page::Programs => (l("No programs yet"), l("This section fills up as resources are added to the catalog")),
                            _ => (l("No plugins yet"), l("This section fills up as resources are added to the catalog")),
                        };
                        ui.set_catalog_empty_title(t.into());
                        ui.set_catalog_empty_message(m.into());
                        return;
                    }
                    vec![SectionSrc { header: String::new(), items, keep_order: false, paths, shown: 0 }]
                }
            };
            if sections.iter().all(|s| s.items.is_empty()) {
                ui.set_catalog_empty_kind("downloads".into());
                ui.set_catalog_empty_title(l("No downloads yet").into());
                ui.set_catalog_empty_message(l("Downloaded resources will appear here").into());
                return;
            }
            ui.set_catalog_searchable(true);
            ui.set_catalog_filterable(super::installed::filterable(page));
            *app.sections.borrow_mut() = sections;
            // найденное раньше показывается сразу, свежая проверка — в фоне
            if app.installed_filter_on() {
                app.rescan_installed();
            }
            app.apply_search(true);
        });
    }

    /// Пересобирает секции под текущий запрос и флажок «Установленные». Один раздел —
    /// порядок каталога (версии одной программы рядом); у разделов библиотеки свой порядок.
    pub fn apply_search(self: &Rc<Self>, animate: bool) {
        #[cfg(feature = "ui-script")]
        let started = std::time::Instant::now();
        let ui = self.ui();
        let query = ui.get_catalog_query().trim().to_string();
        let filter = self.installed_filter_on();
        let installed = if filter { self.installed_cards() } else { None };
        // первая проверка ещё идёт: вместо карточек — ожидание, а не «ничего не установлено»
        let checking = filter && installed.is_none();
        let mut sections = self.sections.borrow_mut();
        let pool: Vec<Vec<Resource>> = sections
            .iter()
            .map(|s| match (&installed, filter) {
                (Some(set), true) => s.items.iter().filter(|r| set.contains(&r.id)).cloned().collect(),
                (None, true) => vec![],
                _ => s.items.clone(),
            })
            .collect();
        let total: HashSet<&str> = pool.iter().flat_map(|items| items.iter().map(|r| r.id.as_str())).collect();
        let total = total.len();
        let catalog_order = sections.len() == 1 && !sections[0].keep_order;
        let mut found: HashSet<String> = HashSet::new();
        let mut out: Vec<Section> = vec![];
        let mut models = vec![];
        for (s, items) in sections.iter_mut().zip(&pool) {
            let matches: Vec<Resource> = if catalog_order {
                search::filter(items, &query)
            } else if query.is_empty() {
                items.clone()
            } else {
                items.iter().filter(|r| search::matches(r, &query)).cloned().collect()
            };
            if matches.is_empty() {
                continue;
            }
            found.extend(matches.iter().map(|r| r.id.clone()));
            if s.shown == 0 || !query.is_empty() {
                s.shown = CHUNK.min(matches.len());
            }
            let visible = &matches[..s.shown.min(matches.len())];
            let (rows, row_models) = self.build_rows(visible, &s.paths);
            models.extend(row_models);
            out.push(Section { header: s.header.clone().into(), rows, has_more: s.shown < matches.len() });
        }
        drop(sections);
        *self.row_models.borrow_mut() = models;
        ui.set_catalog_checking(checking);
        ui.set_catalog_count(if checking {
            SharedString::new()
        } else if !query.is_empty() {
            lf("Found: {0} of {1}", &[&found.len(), &total]).into()
        } else if filter {
            lf("Installed: {0}", &[&total]).into()
        } else {
            lf("Resources: {0}", &[&total]).into()
        });
        ui.set_catalog_appear(animate);
        ui.set_catalog_empty_action(SharedString::new());
        if !found.is_empty() || checking {
            ui.set_catalog_empty_title(SharedString::new());
        } else if !query.is_empty() {
            ui.set_catalog_empty_kind("search".into());
            ui.set_catalog_empty_title(if filter { l("Nothing found among installed") } else { l("No resources found") }.into());
            ui.set_catalog_empty_message(lf("Nothing matches “{0}”", &[&query]).into());
        } else if filter {
            let title = match self.page.get() {
                Page::Programs => l("No installed programs"),
                Page::Plugins => l("No installed plugins"),
                Page::Scripts => l("No installed scripts"),
                _ => l("Nothing from the catalog is installed yet"),
            };
            ui.set_catalog_empty_kind("installed".into());
            ui.set_catalog_empty_title(title.into());
            ui.set_catalog_empty_message(l("What you install from this section will appear here. Turn off the filter to see everything.").into());
            ui.set_catalog_empty_action(l("Show all").into());
        }
        ui.set_catalog_sections(ModelRc::new(VecModel::from(out)));
        #[cfg(feature = "ui-script")]
        crate::uiscript::trace(&format!("сборка карточек {:.1} мс", started.elapsed().as_secs_f64() * 1000.0));
    }

    /// Кнопка пустого состояния: снять фильтр или перейти в каталог из пустой библиотеки.
    pub fn empty_action(self: &Rc<Self>) {
        if self.installed_filter_on() {
            self.set_installed_only(false);
        } else {
            self.load_page(Page::Scripts);
        }
    }

    pub fn on_search(self: &Rc<Self>, _query: String) {
        let weak = Rc::downgrade(self);
        let version = self.content_version.get();
        // Поиск по мере ввода с короткой паузой: сетка не перестраивается на каждую букву
        self.search_timer.start(slint::TimerMode::SingleShot, Duration::from_millis(140), move || {
            if let Some(app) = weak.upgrade() {
                if app.content_version.get() == version {
                    for s in app.sections.borrow_mut().iter_mut() {
                        s.shown = 0;
                    }
                    app.apply_search(false);
                }
            }
        });
    }

    pub fn clear_search(self: &Rc<Self>) {
        self.ui().set_catalog_query(SharedString::new());
        for s in self.sections.borrow_mut().iter_mut() {
            s.shown = 0;
        }
        self.apply_search(false);
    }

    pub fn show_more(self: &Rc<Self>, index: usize) {
        {
            let mut sections = self.sections.borrow_mut();
            // Индекс среди показанных секций (без пустых под запросом)
            let query = self.ui().get_catalog_query().trim().to_string();
            let installed = if self.installed_filter_on() { Some(self.installed_cards().unwrap_or_default()) } else { None };
            let shown = |r: &Resource| installed.as_ref().is_none_or(|set| set.contains(&r.id)) && (query.is_empty() || search::matches(r, &query));
            let mut visible = sections.iter_mut().filter(|s| s.items.iter().any(shown));
            if let Some(s) = visible.nth(index) {
                s.shown += CHUNK;
            }
        }
        self.apply_search(false);
    }

    /// Ряды по три карточки; модели рядов запоминаются для точечных обновлений.
    fn build_rows(self: &Rc<Self>, items: &[Resource], paths: &HashMap<String, String>) -> (ModelRc<CardRow>, Vec<Rc<VecModel<CardData>>>) {
        let mut rows = vec![];
        let mut models = vec![];
        for chunk in items.chunks(3) {
            let cards: Vec<CardData> = chunk.iter().map(|r| self.card_data(r, paths.get(&r.id).map(String::as_str))).collect();
            let model = Rc::new(VecModel::from(cards));
            models.push(model.clone());
            rows.push(CardRow { cards: ModelRc::from(model) });
        }
        (ModelRc::new(VecModel::from(rows)), models)
    }

    pub fn rows_for(self: &Rc<Self>, items: &[Resource], paths: &HashMap<String, String>) -> ModelRc<CardRow> {
        let (rows, models) = self.build_rows(items, paths);
        self.row_models.borrow_mut().extend(models);
        rows
    }
}

/// Заголовок и текст для состояния сервера; None — сказать нечего (сервер отвечает).
pub fn health_text(health: &ServerHealth) -> Option<(String, String)> {
    let ru = crate::strings::is_russian();
    let t = |r: &str, e: &str| if ru { r.to_string() } else { e.to_string() };
    Some(match health {
        ServerHealth::Online => return None,
        ServerHealth::Maintenance { message } => {
            let mut text = t(
                "Серверы Editor Helper временно недоступны из-за технического обслуживания. Некоторые функции могут быть недоступны.",
                "Editor Helper servers are temporarily unavailable due to maintenance. Some features may be unavailable.",
            );
            if let Some(m) = message.as_deref().filter(|m| !m.contains("временно недоступен из-за технического обслуживания"))
            {
                text.push_str("\n\n");
                text.push_str(&eh_client::remote_text::localize(m));
            }
            (t("Технические работы", "Maintenance"), text)
        }
        ServerHealth::NoInternet => (
            t("Нет подключения к интернету", "No internet connection"),
            t(
                "Не удалось установить соединение. Проверьте подключение и повторите попытку.",
                "Could not establish a connection. Check your connection and try again.",
            ),
        ),
        ServerHealth::ServerDown => (
            t("Не удалось подключиться к серверу", "Could not connect to the server"),
            t("Сервис временно недоступен. Повторите попытку позже.", "The service is temporarily unavailable. Try again later."),
        ),
    })
}
