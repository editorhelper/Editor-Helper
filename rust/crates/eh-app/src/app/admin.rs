//! Админ-панель (перенос MainWindow.Admin.cs и Views/AdminEditorView). Список карточек
//! с поиском, фильтрами и страницами по 12; форма карточки с версиями из постов Telegram,
//! загрузкой файла и обложки, предпросмотром. Каждое действие проверяет сервер.

use std::rc::Rc;
use std::sync::Arc;

use slint::{Model, ModelRc, SharedString, VecModel};

use eh_client::admin::{AdminFileSource, AdminPackage, AdminResource, AdminService};
use eh_client::model::{parse_date, InstallDetection};

use super::{post, App};
use crate::strings::{is_russian, l};
use crate::{AdminRow, CardData, Choice, EditorData, PackageForm, Page};

const PAGE_SIZE: usize = 12;

fn t(ru: &str, en: &str) -> String {
    if is_russian() {
        ru.to_string()
    } else {
        en.to_string()
    }
}

#[derive(Default)]
pub struct AdminState {
    pub resources: Vec<AdminResource>,
    pub page: usize,
    pub busy: bool,
    pub reload_queued: bool,
    pub editing: Option<AdminResource>,
    pub pending_source: Option<AdminFileSource>,
    pub preview_cover: Option<slint::Image>,
    pub preview_generated: bool,
    /// Найденный по Telegram ID пользователь (блок «Устройство пользователя»)
    pub user: Option<eh_client::admin::AdminUser>,
}

fn choices(items: &[(&str, &str)]) -> ModelRc<Choice> {
    ModelRc::new(VecModel::from(items.iter().map(|(v, txt)| Choice { value: (*v).into(), text: (*txt).into() }).collect::<Vec<_>>()))
}

fn contains(value: &str, query: &str) -> bool {
    value.to_lowercase().contains(&query.to_lowercase())
}

fn date_text(value: &str) -> Option<String> {
    let d = parse_date(value)?;
    (d.timestamp() > 0).then(|| d.with_timezone(&chrono::Local).format("%d.%m.%Y").to_string())
}

fn describe_source(source: Option<&AdminFileSource>) -> String {
    match source.map(|s| s.kind.to_lowercase()) {
        Some(k) if k == "telegram" => "Telegram".into(),
        Some(k) if k == "http" => t("Внешняя ссылка", "External link"),
        Some(k) if k == "local" && source.and_then(|s| s.local_path.as_deref()).is_some_and(|p| !p.trim().is_empty()) => t("Файл на сервере", "File on server"),
        _ => t("Без файла", "No file"),
    }
}

fn status_text(r: &AdminResource) -> String {
    match r.status.as_str() {
        "published" => t("Опубликовано", "Published"),
        "private" => t("Только для меня", "Only me"),
        "scheduled" => match r.scheduled_at.as_deref().and_then(parse_date) {
            Some(at) => format!("{} {}", t("Запланировано на", "Scheduled for"), at.with_timezone(&chrono::Local).format("%d.%m %H:%M")),
            None => t("Запланировано", "Scheduled"),
        },
        "hidden" => t("Скрыт", "Hidden"),
        _ => t("Черновик", "Draft"),
    }
}

impl App {
    pub(super) fn admin_service(&self) -> Option<Arc<AdminService>> {
        self.admin.borrow().clone()
    }

    pub fn load_admin(self: &Rc<Self>) {
        let ui = self.ui();
        ui.set_admin_import_types(choices(&[
            ("auto", &t("Определить по посту", "Detect from the post")),
            ("Program", "Program"),
            ("Plugin", "Plugin"),
            ("Script", "Script"),
            ("Extension", "Extension"),
        ]));
        ui.set_admin_status_filters(choices(&[
            ("", &t("Все статусы", "All statuses")),
            ("published", &t("Опубликовано", "Published")),
            ("private", &t("Только для меня", "Only me")),
            ("draft", &t("Черновик", "Draft")),
            ("scheduled", &t("Запланировано", "Scheduled")),
        ]));
        ui.set_admin_type_filters(choices(&[
            ("", &t("Все типы", "All types")),
            ("Program", "Program"),
            ("Script", "Script"),
            ("Plugin", "Plugin"),
            ("Preset", "Preset"),
            ("Overlay", "Overlay"),
            ("Sound", "Sound"),
            ("Texture", "Texture"),
            ("Template", "Template"),
            ("Extension", "Extension"),
            ("Other", "Other"),
        ]));
        // Карточка найденного пользователя не переживает повторный вход в раздел
        ui.set_admin_user_visible(self.admin_service().is_some());
        ui.set_admin_user_card(crate::AdminUserCard::default());
        ui.set_admin_user_message(SharedString::new());
        self.admin_state.borrow_mut().user = None;
        if self.admin_service().is_none() {
            ui.set_admin_error(
                t(
                    "Админ-панель работает только при входе под ролью Owner и только с удалённым сервером.",
                    "The admin panel works only for the Owner role and only with the remote server.",
                )
                .into(),
            );
            return;
        }
        self.admin_reload();
        self.admin_auto_load();
    }

    pub fn admin_reload(self: &Rc<Self>) {
        let Some(svc) = self.admin_service() else { return };
        // Загрузка уже идёт — повторим после неё, а не бросим запрос
        if self.admin_state.borrow().busy {
            self.admin_state.borrow_mut().reload_queued = true;
            return;
        }
        self.admin_state.borrow_mut().busy = true;
        let ui = self.ui();
        ui.set_admin_loading(true);
        ui.set_admin_error(SharedString::new());
        ui.set_admin_summary(SharedString::new());
        let token = self.session.borrow().as_ref().and_then(|s| s.token());
        self.rt.spawn(async move {
            let result = svc.list().await;
            post(move |app| {
                if app.admin_service().is_none() || app.session.borrow().as_ref().and_then(|s| s.token()) != token {
                    return;
                }
                let ui = app.ui();
                app.admin_state.borrow_mut().busy = false;
                ui.set_admin_loading(false);
                match result {
                    Ok(list) => {
                        let count = list.len();
                        app.admin_state.borrow_mut().resources = list;
                        app.admin_render(false);
                        let text = if crate::strings::is_russian() {
                            format!("Админка: {}", crate::strings::plural_ru(count, "карточка", "карточки", "карточек"))
                        } else {
                            format!("Admin: {count} {}", if count == 1 { "card" } else { "cards" })
                        };
                        app.set_status(&text);
                    }
                    Err(e) => {
                        let hint = if e.status == 401 || e.status == 403 {
                            t(
                                " Сессия потеряла права владельца — войдите заново под аккаунтом Owner.",
                                " The session lost owner rights — sign in again as the Owner.",
                            )
                        } else {
                            String::new()
                        };
                        ui.set_admin_error(format!("{}{hint}", e.message).into());
                    }
                }
                let queued = std::mem::take(&mut app.admin_state.borrow_mut().reload_queued);
                if queued && app.page.get() == Page::Admin {
                    app.admin_reload();
                }
            });
        });
    }

    fn filtered_admin(&self) -> Vec<AdminResource> {
        let ui = self.ui();
        let query = ui.get_admin_query().trim().to_string();
        let kind = ui.get_admin_type_filter().to_string();
        let status = ui.get_admin_status_filter().to_string();
        let mut list: Vec<AdminResource> = self
            .admin_state
            .borrow()
            .resources
            .iter()
            .filter(|r| {
                query.is_empty()
                    || contains(&r.title, &query)
                    || contains(&r.description, &query)
                    || r.long_description.as_deref().is_some_and(|v| contains(v, &query))
                    || r.category.as_deref().is_some_and(|v| contains(v, &query))
                    || r.author.as_deref().is_some_and(|v| contains(v, &query))
                    || contains(&r.slug, &query)
                    || r.tags.iter().any(|tag| contains(tag, &query))
            })
            .filter(|r| kind.is_empty() || r.kind.eq_ignore_ascii_case(&kind))
            .filter(|r| status.is_empty() || r.status.eq_ignore_ascii_case(&status))
            .cloned()
            .collect();
        list.sort_by(|a, b| parse_date(&b.updated_at).cmp(&parse_date(&a.updated_at)));
        list
    }

    pub fn admin_render(self: &Rc<Self>, reset_page: bool) {
        if reset_page {
            self.admin_state.borrow_mut().page = 0;
        }
        let ui = self.ui();
        let filtered = self.filtered_admin();
        let pages = filtered.len().div_ceil(PAGE_SIZE).max(1);
        let page = self.admin_state.borrow().page.min(pages - 1);
        self.admin_state.borrow_mut().page = page;
        let all = self.admin_state.borrow().resources.clone();
        let published = all.iter().filter(|r| r.status == "published").count();
        let private = all.iter().filter(|r| r.status == "private").count();
        let draft = all.iter().filter(|r| r.status == "draft").count();
        let scheduled = all.iter().filter(|r| r.status == "scheduled").count();
        ui.set_admin_summary(
            if all.is_empty() {
                t("В каталоге пока нет карточек — создайте первую.", "There are no cards yet — create the first one.")
            } else if is_russian() {
                format!(
                    "Всего {} · опубликовано {published} · только для меня {private} · черновиков {draft} · запланировано {scheduled}{}",
                    all.len(),
                    if filtered.len() != all.len() { format!(" · в выборке {}", filtered.len()) } else { String::new() }
                )
            } else {
                format!(
                    "Total {} · published {published} · only me {private} · drafts {draft} · scheduled {scheduled}{}",
                    all.len(),
                    if filtered.len() != all.len() { format!(" · shown {}", filtered.len()) } else { String::new() }
                )
            }
            .into(),
        );
        let rows: Vec<AdminRow> = filtered
            .iter()
            .skip(page * PAGE_SIZE)
            .take(PAGE_SIZE)
            .map(|r| {
                let mut badges: Vec<SharedString> = vec![r.kind.clone().into(), r.application.clone().into()];
                if let Some(v) = r.version.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
                    badges.push(format!("v{v}").into());
                }
                // список — на языке интерфейса; без перевода остаётся русский текст
                let english = r.en.as_ref().filter(|_| eh_client::lang::english());
                let category = english.map(|e| e.category.as_str()).filter(|c| !c.trim().is_empty()).or(r.category.as_deref());
                if let Some(c) = category.filter(|c| !c.trim().is_empty()) {
                    badges.push(c.into());
                }
                let description = english.map(|e| e.description.as_str()).filter(|d| !d.trim().is_empty()).unwrap_or(&r.description);
                badges.push(describe_source(r.source.as_ref()).into());
                if !r.l10n.missing.is_empty() {
                    badges.push(t("EN: нет перевода", "EN: not translated").into());
                } else if !r.l10n.stale.is_empty() {
                    badges.push(t("EN: перевод устарел", "EN: translation outdated").into());
                }
                let mut dates = format!("{} {}", t("Изменено", "Changed"), date_text(&r.updated_at).unwrap_or_else(|| "—".into()));
                if let Some(p) = date_text(&r.published_at) {
                    dates.push_str(&format!(" · {} {p}", t("опубликовано", "published")));
                }
                let problem = r.schedule_error.clone().or_else(|| r.all_packages().iter().find_map(|p| p.last_error.clone())).unwrap_or_default();
                let problem = eh_client::remote_text::localize(&problem);
                AdminRow {
                    id: r.id.clone().into(),
                    title: if r.title.trim().is_empty() { t("(без названия)", "(untitled)") } else { r.title.clone() }.into(),
                    subtitle: if description.trim().is_empty() { t("Без описания", "No description") } else { description.to_string() }.into(),
                    status: r.status.clone().into(),
                    status_text: status_text(r).into(),
                    badges: ModelRc::new(VecModel::from(badges)),
                    featured: r.is_featured,
                    dates: dates.into(),
                    problem: problem.into(),
                }
            })
            .collect();
        ui.set_admin_rows(ModelRc::new(VecModel::from(rows)));
        ui.set_admin_page_index(page as i32);
        ui.set_admin_page_count(pages as i32);
    }

    pub fn admin_go_page(self: &Rc<Self>, page: i32) {
        self.admin_state.borrow_mut().page = page.max(0) as usize;
        self.admin_render(false);
        self.ui().invoke_scroll_to_top();
    }

    pub fn admin_action(self: &Rc<Self>, id: &str, action: &str) {
        let Some(svc) = self.admin_service() else { return };
        let id = id.to_string();
        if action == "delete" {
            let title = self.admin_state.borrow().resources.iter().find(|r| r.id == id).map(|r| r.title.clone()).unwrap_or_default();
            self.ask(
                &l("Delete the card?"),
                &crate::strings::lf("“{0}” goes to the server trash; it can be restored from the web admin panel.", &[&title]),
                &l("Delete"),
                &l("Cancel"),
                "",
                move |app, answer| {
                    if answer == "ok" {
                        app.run_admin(move |svc| Box::pin(async move { svc.delete(&id).await }), l("Card deleted"));
                    }
                },
            );
            return;
        }
        let _ = svc;
        let message = match action {
            "publish" => l("Card published"),
            "publish-private" => t("Карточка опубликована только для тебя", "Card published only for you"),
            "unpublish" => l("Card unpublished"),
            _ => l("Copy created"),
        };
        let action = action.to_string();
        self.run_admin(
            move |svc| {
                Box::pin(async move {
                    match action.as_str() {
                        "duplicate" => svc.duplicate(&id).await.map(|_| ()),
                        a => svc.set_status(&id, a).await.map(|_| ()),
                    }
                })
            },
            message,
        );
    }

    fn run_admin(
        self: &Rc<Self>,
        f: impl FnOnce(Arc<AdminService>) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), eh_client::admin::AdminError>> + Send>> + Send + 'static,
        success: String,
    ) {
        let Some(svc) = self.admin_service() else { return };
        self.rt.spawn(async move {
            let result = f(svc).await;
            post(move |app| {
                match result {
                    Ok(()) => app.toast(&success, true),
                    Err(e) => app.toast(&e.message, false),
                }
                // Публичный каталог тоже изменился
                app.catalog.borrow().clear_cache();
                app.admin_reload();
            });
        });
    }

    // ------------------------------------------------------------------ форма карточки

    pub fn admin_open_editor(self: &Rc<Self>, id: Option<String>) {
        let resource = match &id {
            Some(id) => self.admin_state.borrow().resources.iter().find(|r| &r.id == id).cloned(),
            None => None,
        };
        let ui = self.ui();
        ui.set_editor_types(choices(&[
            ("Program", "Program"),
            ("Script", "Script"),
            ("Plugin", "Plugin"),
            ("Preset", "Preset"),
            ("Overlay", "Overlay"),
            ("Sound", "Sound"),
            ("Texture", "Texture"),
            ("Template", "Template"),
            ("Extension", "Extension"),
            ("Other", "Other"),
        ]));
        // Программы ресурса; для плагина и скрипта — ещё и нужная программа (проверяется клиентом)
        let apps: Vec<(&str, &str)> = eh_client::requirements::EDITORS.iter().map(|e| (e.name, e.name)).collect();
        ui.set_editor_apps(choices(&apps));
        let mut hosts: Vec<(&str, String)> = vec![("", t("Как у карточки", "Same as the card")), ("none", t("Не нужна", "Not required"))];
        hosts.extend(eh_client::requirements::EDITORS.iter().map(|e| (e.name, e.name.to_string())));
        let hosts: Vec<(&str, &str)> = hosts.iter().map(|(k, v)| (*k, v.as_str())).collect();
        ui.set_editor_hosts(choices(&hosts));
        ui.set_editor_install_types(choices(&[
            ("Installer", &t("Установщик", "Installer")),
            ("Manual", &t("Вручную", "Manual")),
            ("CopyToFolder", &t("Копирование в папку", "Copy to folder")),
            ("Script", &t("Скрипт", "Script")),
            ("Extension", &t("Расширение", "Extension")),
        ]));
        ui.set_editor_statuses(choices(&[
            ("draft", &t("Черновик", "Draft")),
            ("published", &t("Опубликовано для всех", "Published for everyone")),
            ("private", &t("Только для меня", "Only me")),
            ("scheduled", &t("Запланировано", "Scheduled")),
        ]));
        ui.set_editor_modes(choices(&[
            ("auto", &t("Определить само", "Automatic")),
            ("exe", &t("Установщик EXE", "EXE installer")),
            ("rar", "RAR"),
            ("zip", "ZIP"),
            ("7z", "7z"),
        ]));
        ui.set_editor_build_kinds(choices(&[
            ("", &t("Не определена", "Not detected")),
            ("official", &t("Официальная", "Official")),
            ("repack", "RePack"),
            ("portable", "Portable"),
            ("modified", &t("Модифицированная", "Modified")),
            ("unknown", &t("Неизвестного происхождения", "Unknown origin")),
        ]));
        ui.set_editor_methods(choices(&[
            ("", &t("Определить само", "Automatic")),
            ("installer", &t("Установщик", "Installer")),
            ("portable", &t("Portable: распаковка в папку", "Portable: unpack to a folder")),
            ("copy", &t("Копирование в папку редактора", "Copy to the editor folder")),
            ("manual", &t("Ручная установка", "Manual installation")),
        ]));
        ui.set_editor_targets(choices(&[
            ("aeScriptUiPanels", "After Effects → ScriptUI Panels"),
            ("aeScripts", "After Effects → Scripts"),
            ("aePlugins", "After Effects → Plug-ins"),
            ("aePresets", "After Effects → User Presets"),
            ("psScripts", "Photoshop → Presets\\Scripts"),
            ("psPlugins", "Photoshop → Plug-ins"),
            ("cepExtension", &t("CEP-расширение", "CEP extension")),
        ]));

        let r = resource.clone().unwrap_or_else(|| AdminResource { kind: "Program".into(), installation_type: "Installer".into(), ..Default::default() });
        let external = r.source.as_ref().filter(|s| s.kind.eq_ignore_ascii_case("http")).and_then(|s| s.external_url.clone()).unwrap_or_default();
        let en = r.en.clone().unwrap_or_default();
        let data = EditorData {
            id: r.id.clone().into(),
            is_new: resource.is_none(),
            title: r.title.clone().into(),
            slug: r.slug.clone().into(),
            description: r.description.clone().into(),
            long_description: r.long_description.clone().unwrap_or_default().into(),
            kind: r.kind.clone().into(),
            application: r.application.clone().into(),
            category: r.category.clone().unwrap_or_default().into(),
            version: r.version.clone().unwrap_or_default().into(),
            author: r.author.clone().unwrap_or_default().into(),
            tags: r.tags.join(", ").into(),
            en_description: en.description.clone().into(),
            en_long_description: en.long_description.clone().unwrap_or_default().into(),
            en_category: en.category.clone().into(),
            en_author: en.author.clone().unwrap_or_default().into(),
            en_tags: en.tags.join(", ").into(),
            en_note: l10n_note(&r.l10n).into(),
            supported_versions: r.supported_versions.join(", ").into(),
            installation_type: r.installation_type.clone().into(),
            status: if r.status == "hidden" { "draft".into() } else { r.status.clone().into() },
            scheduled_at: r
                .scheduled_at
                .as_deref()
                .and_then(parse_date)
                .map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string())
                .unwrap_or_default()
                .into(),
            note: r.note.clone().unwrap_or_default().into(),
            documentation_url: r.documentation_url.clone().unwrap_or_default().into(),
            is_featured: r.is_featured,
            is_free: r.is_free,
            external_url: external.into(),
            source_text: source_text(r.source.as_ref()).into(),
            banner_text: if resource.is_none() {
                t("Обложку можно загрузить после первого сохранения", "The cover can be uploaded after the first save")
            } else if r.banner.is_some() {
                t("Обложка загружена", "Cover uploaded")
            } else {
                t("Обложки нет", "No cover")
            }
            .into(),
            error: SharedString::new(),
        };
        let packages: Vec<PackageForm> = r.all_packages().iter().map(package_form).collect();
        ui.set_editor_packages(ModelRc::new(VecModel::from(packages)));
        ui.set_editor(data);
        ui.set_editor_busy(false);
        {
            let mut s = self.admin_state.borrow_mut();
            s.editing = Some(r);
            s.pending_source = None;
            s.preview_cover = None;
            s.preview_generated = false;
        }
        self.update_editor_preview();
        if resource.as_ref().is_some_and(|r| r.banner.is_some()) {
            if let Some(svc) = self.admin_service() {
                let id = resource.as_ref().unwrap().id.clone();
                self.rt.spawn(async move {
                    let bytes = svc.fetch_banner(&id).await;
                    let generated = bytes.as_ref().is_some_and(|b| eh_cover::looks_generated(b));
                    let pixels = match bytes {
                        Some(bytes) => super::cards::decode_cover_worker(bytes).await,
                        None => None,
                    };
                    post(move |app| {
                        if app.ui().get_editor().id.as_str() != id || !app.ui().get_editor_open() {
                            return;
                        }
                        let mut state = app.admin_state.borrow_mut();
                        state.preview_cover = pixels.map(slint::Image::from_rgba8);
                        state.preview_generated = generated;
                        drop(state);
                        app.update_editor_preview();
                    });
                });
            }
        }
        ui.set_editor_open(true);
        // Предпросмотр следит за формой
        let weak = Rc::downgrade(self);
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(400), move || {
            if let Some(app) = weak.upgrade() {
                if app.ui().get_editor_open() {
                    app.update_editor_preview();
                }
            }
        });
        std::mem::forget(timer);
    }

    pub(super) fn update_editor_preview(self: &Rc<Self>) {
        let ui = self.ui();
        let e = ui.get_editor();
        let (cover, generated) = {
            let state = self.admin_state.borrow();
            (state.preview_cover.clone(), state.preview_generated)
        };
        let art = if generated && self.effects_on() { self.art_for(e.title.as_str()).flatten() } else { None };
        let preview = CardData {
            id: e.id.clone(),
            title: if e.title.is_empty() { t("Название карточки", "Card title").into() } else { e.title.clone() },
            description: if e.description.is_empty() {
                t("Краткое описание появится здесь", "The short description appears here").into()
            } else {
                e.description.clone()
            },
            kind: e.kind.clone(),
            owner_only: e.status == "private",
            application: e.application.clone(),
            has_cover: cover.is_some() || art.is_some(),
            cover: art.as_ref().map(|a| a.flat.clone()).or(cover).unwrap_or_default(),
            art: art.unwrap_or_default(),
            footer: if e.version.trim().is_empty() { t("версия не указана", "version not specified") } else { format!("v{}", e.version.trim()) }.into(),
            ..Default::default()
        };
        if ui.get_editor_preview() != preview {
            ui.set_editor_preview(preview);
        }
    }

    pub fn close_editor(self: &Rc<Self>, silent: bool) {
        let ui = self.ui();
        if !ui.get_editor_open() {
            return;
        }
        ui.set_editor_open(false);
        self.admin_state.borrow_mut().editing = None;
        if !silent {
            self.admin_render(false);
        }
    }

    fn editor_packages(&self) -> Vec<PackageForm> {
        let model = self.ui().get_editor_packages();
        (0..model.row_count()).filter_map(|i| model.row_data(i)).collect()
    }

    pub fn editor_add_package(&self) {
        let mut list = self.editor_packages();
        list.push(PackageForm { mode: "auto".into(), verified: true, target_kind: "aeScriptUiPanels".into(), ..Default::default() });
        self.ui().set_editor_packages(ModelRc::new(VecModel::from(list)));
    }

    pub fn editor_remove_package(&self, index: usize) {
        let mut list = self.editor_packages();
        if index < list.len() {
            list.remove(index);
        }
        self.ui().set_editor_packages(ModelRc::new(VecModel::from(list)));
    }

    pub fn editor_check_package(self: &Rc<Self>, index: usize) {
        let Some(svc) = self.admin_service() else { return };
        let Some(p) = self.editor_packages().get(index).cloned() else { return };
        if p.post_url.trim().is_empty() {
            self.set_package_feedback(index, String::new(), t("Укажите ссылку на пост.", "Enter the post link."));
            return;
        }
        self.set_package_feedback(index, t("Проверяем пост…", "Checking the post…"), String::new());
        let url = p.post_url.to_string();
        let e = self.ui().get_editor();
        let (kind, app_name) = (e.kind.to_string(), e.application.to_string());
        self.rt.spawn(async move {
            let result = svc.analyze_post(&url, Some(&kind), Some(&app_name)).await;
            post(move |app| match result {
                Ok(v) => {
                    let files = v["files"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .map(|f| {
                                    format!("{} ({})", f["name"].as_str().unwrap_or(""), eh_client::format::file_size(f["sizeBytes"].as_i64().unwrap_or(0)))
                                })
                                .collect::<Vec<_>>()
                                .join(", ")
                        })
                        .unwrap_or_default();
                    let mut text = format!("{} {files}", t("Файлы:", "Files:"));
                    if let Some(b) = v["buildLabel"].as_str() {
                        text.push_str(&format!(" · {b}"));
                    }
                    if let Some(m) = v["recipe"]["method"].as_str().and_then(eh_shared::install_recipe::InstallMethod::parse) {
                        text.push_str(&format!(" · {}", m.title()));
                    }
                    if let Some(i) = v["recipe"]["installer"].as_str() {
                        text.push_str(&format!(" · {} {i}", t("установщик", "installer")));
                    }
                    let review: Vec<String> = v["recipe"]["review"]
                        .as_array()
                        .map(|a| a.iter().filter_map(|r| r["reason"].as_str()).map(eh_client::remote_text::localize).collect())
                        .unwrap_or_default();
                    let problem = v["problem"].as_str().map(eh_client::remote_text::localize).unwrap_or_default();
                    let mut issues = if review.is_empty() {
                        String::new()
                    } else {
                        format!("{} {}", t("Требует проверки:", "Needs review:"), review.join(" "))
                    };
                    if !problem.is_empty() && !issues.contains(&problem) {
                        issues = format!("{problem} {issues}").trim().to_string();
                    }
                    app.set_package_feedback(index, text, issues);
                }
                Err(e) => app.set_package_feedback(index, String::new(), e.message),
            });
        });
    }

    fn set_package_feedback(&self, index: usize, files: String, error: String) {
        let model = self.ui().get_editor_packages();
        if let Some(mut p) = model.row_data(index) {
            p.files_text = files.into();
            p.error = error.into();
            model.set_row_data(index, p);
        }
    }

    pub fn editor_pick_file(self: &Rc<Self>) {
        let Some(svc) = self.admin_service() else { return };
        let dialog = rfd::AsyncFileDialog::new().set_title(t("Файл ресурса", "Resource file"));
        let dialog = match crate::platform::DialogParent::of(self.hwnd.get()) {
            Some(p) => dialog.set_parent(&p),
            None => dialog,
        };
        self.ui().set_editor_busy(true);
        self.rt.spawn(async move {
            let Some(file) = dialog.pick_file().await else {
                post(|app| app.ui().set_editor_busy(false));
                return;
            };
            let name = file.file_name();
            let bytes = file.read().await;
            let result = svc.upload_file(&name, bytes).await;
            post(move |app| {
                let ui = app.ui();
                ui.set_editor_busy(false);
                let mut e = ui.get_editor();
                match result {
                    Ok(source) => {
                        e.source_text = source_text(Some(&source)).into();
                        e.external_url = SharedString::new();
                        app.admin_state.borrow_mut().pending_source = Some(source);
                    }
                    Err(err) => e.error = err.message.into(),
                }
                ui.set_editor(e);
            });
        });
    }

    pub fn editor_pick_banner(self: &Rc<Self>) {
        let Some(svc) = self.admin_service() else { return };
        let id = self.ui().get_editor().id.to_string();
        if id.is_empty() {
            return;
        }
        let dialog = rfd::AsyncFileDialog::new().set_title(t("Обложка карточки", "Card cover")).add_filter("Images", &["png", "jpg", "jpeg", "webp"]);
        let dialog = match crate::platform::DialogParent::of(self.hwnd.get()) {
            Some(p) => dialog.set_parent(&p),
            None => dialog,
        };
        self.ui().set_editor_busy(true);
        self.rt.spawn(async move {
            let Some(file) = dialog.pick_file().await else {
                post(|app| app.ui().set_editor_busy(false));
                return;
            };
            let name = file.file_name();
            let bytes = file.read().await;
            let result = svc.upload_banner(&id, &name, bytes).await;
            post(move |app| {
                let ui = app.ui();
                ui.set_editor_busy(false);
                let mut e = ui.get_editor();
                match result {
                    Ok(()) => {
                        e.banner_text = t("Обложка загружена", "Cover uploaded").into();
                        app.catalog.borrow().clear_cache();
                    }
                    Err(err) => e.error = err.message.into(),
                }
                ui.set_editor(e);
            });
        });
    }

    /// Обложка в едином стиле каталога. Своя загруженная обложка заменяется только после вопроса.
    pub fn editor_generate_cover(self: &Rc<Self>) {
        let Some(svc) = self.admin_service() else { return };
        let id = self.ui().get_editor().id.to_string();
        if id.is_empty() {
            return;
        }
        let has_own = self.admin_state.borrow().editing.as_ref().is_some_and(|r| r.banner.is_some());
        let run = move |app: &Rc<App>, force: bool| {
            let svc = svc.clone();
            let id = id.clone();
            app.ui().set_editor_busy(true);
            app.rt.spawn(async move {
                let result = svc.generate_cover(&id, force).await;
                post(move |app| {
                    let ui = app.ui();
                    ui.set_editor_busy(false);
                    let mut e = ui.get_editor();
                    match result {
                        Ok(()) => {
                            e.banner_text = t("Обложка создана в стиле каталога", "Cover created in the catalog style").into();
                            app.catalog.borrow().clear_cache();
                        }
                        Err(err) => e.error = err.message.into(),
                    }
                    ui.set_editor(e);
                });
            });
        };
        if has_own {
            self.ask(
                &t("Заменить обложку?", "Replace the cover?"),
                &t(
                    "У карточки уже есть обложка. Заменить её новой в стиле каталога?",
                    "The card already has a cover. Replace it with a new one in the catalog style?",
                ),
                &t("Заменить", "Replace"),
                &l("Cancel"),
                "",
                move |app, answer| {
                    if answer == "ok" {
                        run(app, true);
                    }
                },
            );
        } else {
            run(self, false);
        }
    }

    pub fn editor_save(self: &Rc<Self>) {
        let Some(svc) = self.admin_service() else { return };
        let ui = self.ui();
        // Повторное нажатие во время сохранения создало бы вторую карточку
        if ui.get_editor_busy() {
            return;
        }
        let e = ui.get_editor();
        let mut problems = vec![];
        if e.title.trim().is_empty() {
            problems.push(t("укажите название", "enter a title"));
        }
        if e.description.trim().is_empty() {
            problems.push(t("укажите краткое описание", "enter a short description"));
        }
        let packages = self.editor_packages();
        if packages.iter().any(|p| p.post_url.trim().is_empty()) {
            problems.push(t("у каждой версии нужна ссылка на пост", "every version needs a post link"));
        }
        let scheduled_at = if e.status == "scheduled" {
            match chrono::NaiveDateTime::parse_from_str(e.scheduled_at.trim(), "%Y-%m-%d %H:%M") {
                Ok(local) => {
                    local.and_local_timezone(chrono::Local).single().map(|d| d.with_timezone(&chrono::Utc).to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
                }
                Err(_) => {
                    problems.push(t("дата публикации в формате ГГГГ-ММ-ДД ЧЧ:ММ", "publish date as YYYY-MM-DD HH:MM"));
                    None
                }
            }
        } else {
            None
        };
        if !problems.is_empty() {
            let mut e2 = e.clone();
            e2.error = format!("{} {}.", t("Проверьте форму:", "Check the form:"), problems.join(", ")).into();
            ui.set_editor(e2);
            return;
        }

        let base = self.admin_state.borrow().editing.clone().unwrap_or_default();
        let old_packages = base.all_packages();
        let split = |s: &str| s.split(',').map(str::trim).filter(|x| !x.is_empty()).map(str::to_string).collect::<Vec<_>>();
        let opt = |s: &SharedString| Some(s.trim().to_string()).filter(|x| !x.is_empty());
        let mut input = AdminResource {
            id: base.id.clone(),
            slug: e.slug.trim().to_string(),
            title: e.title.trim().to_string(),
            description: e.description.trim().to_string(),
            long_description: opt(&e.long_description),
            kind: e.kind.to_string(),
            application: e.application.to_string(),
            category: opt(&e.category),
            version: opt(&e.version),
            author: opt(&e.author),
            tags: split(&e.tags),
            en: Some(eh_client::model::ResourceTexts {
                description: e.en_description.trim().to_string(),
                long_description: opt(&e.en_long_description),
                category: e.en_category.trim().to_string(),
                author: opt(&e.en_author),
                tags: split(&e.en_tags),
            }),
            supported_versions: split(&e.supported_versions),
            installation_type: e.installation_type.to_string(),
            status: e.status.to_string(),
            scheduled_at,
            note: opt(&e.note),
            documentation_url: opt(&e.documentation_url),
            is_featured: e.is_featured,
            is_free: e.is_free,
            links: base.links.clone(),
            file_name: base.file_name.clone(),
            file_size: base.file_size,
            checksum: base.checksum.clone(),
            ..Default::default()
        };
        // Источник: загруженный файл, внешняя ссылка или «не менять»
        input.source = if let Some(s) = self.admin_state.borrow().pending_source.clone() {
            Some(s)
        } else if !e.external_url.trim().is_empty() {
            Some(AdminFileSource { kind: "http".into(), external_url: Some(e.external_url.trim().to_string()), ..Default::default() })
        } else {
            None
        };
        input.packages = Some(
            packages
                .iter()
                .map(|p| {
                    let old =
                        old_packages.iter().find(|o| if p.id.is_empty() { o.post_url == p.post_url.as_str() } else { o.id.as_deref() == Some(p.id.as_str()) });
                    let method = opt(&p.method);
                    // Тип и автор сборки отправляются, только если их есть с чем сравнить
                    // или владелец их задал: неизменённое сервер не зафиксирует как ручное
                    let has_build = old.is_some_and(|o| o.build.is_some()) || !p.build_kind.is_empty() || !p.build_author.trim().is_empty();
                    AdminPackage {
                        id: old.and_then(|o| o.id.clone()),
                        version: opt(&p.version),
                        post_url: p.post_url.trim().to_string(),
                        mode: p.mode.to_string(),
                        installer_path: opt(&p.installer_path),
                        detection: InstallDetection {
                            uninstall_name: opt(&p.detect_name),
                            exe_path: opt(&p.detect_exe),
                            registry_key: opt(&p.detect_registry),
                            ..old.map(|o| o.detection.clone()).unwrap_or_default()
                        },
                        files: old.map(|o| o.files.clone()).unwrap_or_default(),
                        portable_exe: (method.as_deref() == Some("portable")).then(|| p.portable_exe.trim().to_string()),
                        installer_args: matches!(method.as_deref(), Some("installer") | None).then(|| p.installer_args.trim().to_string()),
                        target: (method.as_deref() == Some("copy") && !p.target_kind.is_empty())
                            .then(|| eh_client::admin::AdminTarget { kind: p.target_kind.to_string(), versions: split(&p.target_versions) }),
                        build_kind: (has_build && !p.build_kind.is_empty()).then(|| p.build_kind.to_string()),
                        build_author: has_build.then(|| p.build_author.trim().to_string()),
                        method,
                        pending: !p.verified,
                        host: Some(p.host.trim().to_string()),
                        ..Default::default()
                    }
                })
                .collect(),
        );

        let is_new = e.is_new;
        let id = base.id.clone();
        ui.set_editor_busy(true);
        self.rt.spawn(async move {
            let result = if is_new { svc.create(&input).await } else { svc.update(&id, &input).await };
            post(move |app| {
                let ui = app.ui();
                ui.set_editor_busy(false);
                match result {
                    Ok(saved) => {
                        let done = if is_new { l("Card created") } else { l("Card saved") };
                        // пропуск в английской версии виден сразу, а не только в списке
                        match l10n_note(&saved.l10n) {
                            note if note.is_empty() => app.toast(&done, true),
                            note => app.toast(&format!("{done}. {note}"), false),
                        }
                        app.catalog.borrow().clear_cache();
                        app.close_editor(true);
                        app.admin_reload();
                    }
                    Err(err) => {
                        let mut e = ui.get_editor();
                        e.error = err.message.into();
                        ui.set_editor(e);
                    }
                }
            });
        });
    }
}

/// «Нет английского текста: краткое описание, теги» — пусто, когда перевод полный.
fn l10n_note(state: &eh_client::admin::AdminL10n) -> String {
    let name = |field: &String| match field.as_str() {
        "description" => t("краткое описание", "short description"),
        "longDescription" => t("полное описание", "full description"),
        "category" => t("категория", "category"),
        "author" => t("автор", "author"),
        "tags" => t("теги", "tags"),
        "links" => t("подписи ссылок", "link labels"),
        other => other.to_string(),
    };
    let list = |fields: &[String]| fields.iter().map(name).collect::<Vec<_>>().join(", ");
    let mut parts = vec![];
    if !state.missing.is_empty() {
        parts.push(format!("{} {}", t("Нет английского текста:", "No English text for:"), list(&state.missing)));
    }
    if !state.stale.is_empty() {
        parts.push(format!("{} {}", t("Русский текст изменился после перевода:", "The Russian text changed after the translation:"), list(&state.stale)));
    }
    parts.join(". ")
}

fn package_form(p: &AdminPackage) -> PackageForm {
    PackageForm {
        id: p.id.clone().unwrap_or_default().into(),
        version: p.version.clone().unwrap_or_default().into(),
        post_url: p.post_url.clone().into(),
        mode: if p.mode.is_empty() { "auto".into() } else { p.mode.clone().into() },
        installer_path: p.installer_path.clone().unwrap_or_default().into(),
        detect_name: p.detection.uninstall_name.clone().unwrap_or_default().into(),
        detect_exe: p.detection.exe_path.clone().unwrap_or_default().into(),
        detect_registry: p.detection.registry_key.clone().unwrap_or_default().into(),
        files_text: if p.files.is_empty() {
            SharedString::new()
        } else {
            format!(
                "{} {}",
                t("Файлы:", "Files:"),
                p.files.iter().map(|f| format!("{} ({})", f.name, eh_client::format::file_size(f.size_bytes))).collect::<Vec<_>>().join(", ")
            )
            .into()
        },
        error: p.last_error.clone().unwrap_or_default().into(),
        build_kind: p.build.as_ref().map(|b| b.kind.as_str()).unwrap_or("").into(),
        build_author: p.build.as_ref().and_then(|b| b.author.clone()).unwrap_or_default().into(),
        method: p.method.clone().unwrap_or_default().into(),
        portable_exe: p.portable_exe.clone().unwrap_or_default().into(),
        installer_args: p.installer_args.clone().unwrap_or_default().into(),
        target_kind: p.target.as_ref().map(|t| t.kind.clone()).unwrap_or_else(|| "aeScriptUiPanels".into()).into(),
        target_versions: p.target.as_ref().map(|t| t.versions.join(", ")).unwrap_or_default().into(),
        host: p.host.clone().unwrap_or_default().into(),
        verified: !p.pending,
        info_text: package_info(p).into(),
        review_text: if p.review.is_empty() {
            SharedString::new()
        } else {
            format!(
                "{} {}",
                t("Требует проверки:", "Needs review:"),
                p.review.iter().map(|r| eh_client::remote_text::localize(&r.reason)).collect::<Vec<_>>().join(" ")
            )
            .into()
        },
    }
}

/// Что определено автоматически и что исправлено вручную — одной строкой.
fn package_info(p: &AdminPackage) -> String {
    let mut parts: Vec<String> = vec![];
    if let Some(b) = &p.build {
        let mut label = b.label();
        if let Some(arch) = &b.arch {
            label.push_str(&format!(", {arch}"));
        }
        parts.push(label);
    }
    if let Some(m) = p.method.as_deref().and_then(eh_shared::install_recipe::InstallMethod::parse) {
        parts.push(m.title().to_string());
    }
    if let Some(s) = &p.detection_strategy {
        parts.push(format!("{} {}", t("проверка:", "detection:"), eh_shared::install_recipe::detection_title(s).to_lowercase()));
    }
    if !p.locked.is_empty() {
        parts.push(format!("{} {}", t("исправлено вручную:", "edited manually:"), p.locked.join(", ")));
    }
    if p.pending {
        parts.push(t("не проверена — в каталоге не видна", "not checked — hidden from the catalog"));
    }
    if let Some(e) =
        p.build.as_ref().map(|b| b.evidence.iter().map(|e| eh_client::remote_text::localize(e)).collect::<Vec<_>>().join("; ")).filter(|e| !e.is_empty())
    {
        parts.push(format!("{} {e}", t("основания:", "evidence:")));
    }
    parts.join(" · ")
}

impl App {
    /// Импорт постов из канала: результат по каждому посту.
    pub fn admin_run_import(self: &Rc<Self>) {
        let Some(svc) = self.admin_service() else { return };
        let ui = self.ui();
        if ui.get_admin_import_busy() {
            return;
        }
        let posts: Vec<String> = ui.get_admin_import_text().lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect();
        if posts.is_empty() {
            ui.set_admin_import_result(t("Вставьте ссылки на посты — по одной в строке.", "Paste post links — one per line.").into());
            return;
        }
        let kind = Some(ui.get_admin_import_type().to_string()).filter(|k| !k.is_empty() && k != "auto");
        ui.set_admin_import_busy(true);
        ui.set_admin_import_result(t("Читаем посты…", "Reading the posts…").into());
        self.rt.spawn(async move {
            let result = svc.import_posts(&posts, kind.as_deref()).await;
            post(move |app| {
                let ui = app.ui();
                ui.set_admin_import_busy(false);
                match result {
                    Ok(report) => {
                        let mut lines = vec![format!(
                            "{} {}, {} {}, {} {}.",
                            t("Новых версий:", "New versions:"),
                            report.created,
                            t("обновлено:", "updated:"),
                            report.updated,
                            t("ошибок:", "failed:"),
                            report.failed
                        )];
                        for r in &report.results {
                            lines.push(if r.ok {
                                let review = r.review.len().saturating_sub(1);
                                format!(
                                    "• {} {} — {} · {}{}",
                                    r.card_title.clone().unwrap_or_default(),
                                    r.version.clone().unwrap_or_default(),
                                    eh_client::remote_text::localize(r.build.as_deref().unwrap_or_default()),
                                    r.method.as_deref().and_then(eh_shared::install_recipe::InstallMethod::parse).map(|m| m.title()).unwrap_or(""),
                                    if review > 0 { format!(" · {} {review}", t("требует проверки:", "needs review:")) } else { String::new() }
                                )
                            } else {
                                format!("• {}: {}", r.post_url, eh_client::remote_text::localize(r.error.as_deref().unwrap_or_default()))
                            });
                        }
                        ui.set_admin_import_result(lines.join("\n").into());
                        app.admin_reload();
                    }
                    Err(e) => ui.set_admin_import_result(e.message.into()),
                }
            });
        });
    }
}

fn source_text(s: Option<&AdminFileSource>) -> String {
    match s {
        Some(s) if s.kind.eq_ignore_ascii_case("http") => format!("{}: {}", t("Внешняя ссылка", "External link"), s.external_url.clone().unwrap_or_default()),
        Some(s) if s.kind.eq_ignore_ascii_case("telegram") => format!("Telegram: {}", s.file_name.clone().unwrap_or_default()),
        Some(s) if s.local_path.as_deref().is_some_and(|p| !p.is_empty()) || s.file_name.is_some() => {
            format!("{}: {} ({})", t("Файл на сервере", "File on server"), s.file_name.clone().unwrap_or_default(), eh_client::format::file_size(s.size_bytes))
        }
        _ => t("Файла нет", "No file"),
    }
}
