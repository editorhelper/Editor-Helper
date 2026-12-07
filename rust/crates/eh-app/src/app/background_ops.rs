//! Работа в фоне: значок в трее с меню, системные уведомления и переходы по ним.
//!
//! • Значок виден, пока приложение работает. Закрытое крестиком окно (если включено
//!   «Закрывать в трей») прячется: проверки обновлений и скачивания продолжаются, а
//!   «Выход» в меню значка действительно завершает программу.
//! • Уведомление о событии показывается один раз (ключ события), без повторов на каждый
//!   процент или проверку. Сначала — системное уведомление Windows, если его нет —
//!   уведомление значка, если и его нет — сообщение в окне.
//! • Нажатие на уведомление открывает окно и нужный раздел; установку или обновление
//!   оно не начинает — только показывает кнопку.

use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::ComponentHandle;

use super::{post, App};
use crate::notify::{Target, Toast};
use crate::tray::{self, MenuEntry};
use crate::Page;

fn t(ru: &str, en: &str) -> String {
    if crate::strings::is_russian() {
        ru.to_string()
    } else {
        en.to_string()
    }
}

/// Сколько помнить показанное уведомление: тот же ключ за это время не повторяется.
const DEDUP: Duration = Duration::from_secs(12 * 60 * 60);

impl App {
    /// Системное уведомление о событии `key`. Возвращает false, если такое уже было
    /// показано (повтор того же события) — ничего не делает.
    pub fn notify_event(self: &Rc<Self>, key: &str, title: &str, lines: Vec<String>, button: Option<String>, target: Target, kind: tray::Kind) -> bool {
        self.show_notification(key, Toast { tag: key.to_string(), title: title.to_string(), lines, button, target, actions: vec![] }, kind)
    }

    /// Уведомление с несколькими кнопками (например, «Установить» и «Позже»).
    pub fn notify_with_actions(self: &Rc<Self>, key: &str, title: &str, lines: Vec<String>, target: Target, actions: Vec<(String, Target)>, kind: tray::Kind) -> bool {
        self.show_notification(key, Toast { tag: key.to_string(), title: title.to_string(), lines, button: None, target, actions }, kind)
    }

    fn show_notification(self: &Rc<Self>, key: &str, toast: Toast, kind: tray::Kind) -> bool {
        {
            let mut seen = self.notified.borrow_mut();
            seen.retain(|_, at| at.elapsed() < DEDUP);
            if seen.contains_key(key) {
                eh_shared::diagnostics::debug("notify", &format!("Skipped repeated notification {key}"));
                return false;
            }
            seen.insert(key.to_string(), Instant::now());
        }
        let key = key.to_string();
        let use_toast = self.toasts_ready.get();
        self.rt.spawn_blocking(move || {
            let result = if use_toast { crate::notify::show(&toast) } else { Err(crate::notify::Failure::Error("notifications are not registered".into())) };
            match &result {
                Ok(()) => eh_shared::diagnostics::info("notify", &format!("Windows notification shown: {key}")),
                Err(e) => eh_shared::diagnostics::warn("notify", &format!("Windows notification {key} not shown: {e}; tray fallback")),
            }
            if result.is_err() {
                post(move |app| app.notify_fallback(&toast, kind));
            }
        });
        true
    }

    /// Отметить событие как объявленное (сообщением в окне). false — уже было.
    pub fn mark_announced(&self, key: &str) -> bool {
        let mut seen = self.notified.borrow_mut();
        seen.retain(|_, at| at.elapsed() < DEDUP);
        seen.insert(key.to_string(), Instant::now()).is_none()
    }

    /// Запасной путь: уведомление значка в трее, иначе сообщение в окне и мигание кнопки.
    fn notify_fallback(self: &Rc<Self>, toast: &Toast, kind: tray::Kind) {
        let text = toast.lines.join("\n");
        let target = toast.target.clone();
        let shown = self.tray.borrow().as_ref().is_some_and(|tr| {
            tr.notify(
                &toast.title,
                &text,
                kind,
                Some(Box::new(move || {
                    let target = target.clone();
                    post(move |app| app.open_target(target));
                })),
            )
        });
        if !shown {
            self.toast(&format!("{}: {text}", toast.title), kind != tray::Kind::Error);
            crate::window::flash(self.hwnd.get(), true);
        }
    }

    /// Переход по уведомлению (или по ссылке `editorhelper:`): окно на передний план и
    /// нужный раздел. Каталог ещё не загружен — переход выполнится после загрузки.
    pub fn open_target(self: &Rc<Self>, target: Target) {
        if let Target::Launch { token, install } = target {
            self.answer_launch_from_notification(&token, install);
            return;
        }
        eh_shared::diagnostics::info("notify", &format!("Opened from notification: {}", target.to_uri()));
        self.bring_to_front();
        match target {
            Target::Home => {}
            Target::Updates => {
                self.load_page(Page::Settings);
                // Найденное обновление — сразу окно с версией и кнопкой «Обновить»
                if !super::settings::reopen_update_offer(self) {
                    super::settings::check_updates(self, true);
                }
            }
            // раздела «Установлено» больше нет: весь каталог с флажком «Установленные»
            Target::Installed => {
                self.installed.borrow_mut().only = true;
                self.ui().set_catalog_installed_only(true);
                self.load_page(Page::All);
            }
            Target::Resource(id) => {
                if self.resources.borrow().as_ref().is_some_and(|rs| rs.iter().any(|r| r.id == id)) {
                    self.open_resource(&id);
                } else {
                    // Каталог ещё грузится (запуск по нажатию на уведомление)
                    *self.pending_target.borrow_mut() = Some(Target::Resource(id));
                }
            }
            Target::Launch { .. } => {}
        }
    }

    /// «Установить» / «Позже» в уведомлении о скачанном установщике. Ключ должен совпасть с
    /// открытым сейчас вопросом: чужая или устаревшая ссылка только показывает окно.
    fn answer_launch_from_notification(self: &Rc<Self>, token: &str, install: bool) {
        let pending = self.pending_launch.borrow().as_deref() == Some(token);
        if !pending {
            eh_shared::diagnostics::warn("notify", "Launch answer from a notification does not match an open question; ignored");
            if install {
                self.bring_to_front();
            }
            return;
        }
        eh_shared::diagnostics::info("notify", if install { "Installer launch confirmed from the notification" } else { "Installer launch postponed from the notification" });
        if install {
            self.bring_to_front();
        }
        self.confirm_answer(if install { "ok" } else { "cancel" });
    }

    /// Каталог загрузился: выполнить отложенный переход по уведомлению.
    pub fn run_pending_target(self: &Rc<Self>) {
        let Some(target) = self.pending_target.borrow_mut().take() else { return };
        if let Target::Resource(id) = &target {
            if self.resources.borrow().as_ref().is_some_and(|rs| rs.iter().any(|r| &r.id == id)) {
                self.open_resource(id);
            } else {
                eh_shared::diagnostics::warn("notify", "Resource from the notification is no longer in the catalog");
            }
        }
    }

    // ------------------------------------------------------------------ значок в трее

    /// Значок и его меню: после появления окна (нужен HWND для прогресса на панели задач).
    pub fn setup_tray(self: &Rc<Self>) {
        let tray_ref = self.tray.borrow();
        let Some(tray) = tray_ref.as_ref() else { return };
        tray.show();
        tray.set_menu(
            self.tray_menu(),
            Box::new(|id| {
                let id = id.to_string();
                post(move |app| app.tray_command(&id));
            }),
        );
    }

    /// Пункты меню: открыть, что происходит сейчас (неактивная строка), проверить
    /// обновления, выход.
    pub fn tray_menu(&self) -> Vec<MenuEntry> {
        let entry = |id: &str, text: String, enabled: bool| MenuEntry { id: id.into(), text, enabled };
        let active = self.installs.active_jobs();
        let status = match active.len() {
            0 => t("Фоновых задач нет", "No background tasks"),
            1 => {
                let j = &active[0];
                match j.status.percent {
                    Some(p) => format!("{} — {}%", j.title, p.round() as i64),
                    None => format!("{} — {}", j.title, j.status.text),
                }
            }
            n => t(&format!("Задач в работе: {n}"), &format!("Tasks running: {n}")),
        };
        let mut status = status;
        if status.chars().count() > 60 {
            status = status.chars().take(59).collect::<String>() + "…";
        }
        vec![
            entry("open", t("Открыть Editor Helper", "Open Editor Helper"), true),
            entry("", String::new(), false),
            entry("status", status, false),
            entry("updates", t("Проверить обновления", "Check for updates"), true),
            entry("", String::new(), false),
            entry("exit", t("Выход", "Exit"), true),
        ]
    }

    fn tray_command(self: &Rc<Self>, id: &str) {
        eh_shared::diagnostics::info("tray", &format!("Tray menu: {id}"));
        match id {
            "open" => self.bring_to_front(),
            "updates" => self.open_target(Target::Updates),
            "exit" => self.request_exit(),
            _ => {}
        }
    }

    /// «Выход» из меню значка: программа завершается. Идёт скачивание или установка —
    /// сначала вопрос в окне (отмена прервёт их; скачанное сохранится).
    pub fn request_exit(self: &Rc<Self>) {
        if !self.installs.has_active_jobs() {
            eh_shared::diagnostics::info("shutdown", "Exit from the tray menu");
            self.quit();
            return;
        }
        self.bring_to_front();
        self.confirm_quit_with_jobs(false);
    }

    /// Окно закрыто крестиком при «Закрывать в трей»: окно прячется, работа продолжается.
    pub fn hide_to_tray(self: &Rc<Self>) {
        let _ = self.ui().hide();
        eh_shared::diagnostics::info("tray", "Window hidden to the tray; background work continues");
        if !crate::prefs::get_bool("TrayHintShown", false) {
            crate::prefs::set_bool("TrayHintShown", true);
            self.notify_event(
                "tray-hint",
                "Editor Helper",
                vec![
                    t("Editor Helper продолжает работать в фоне.", "Editor Helper keeps running in the background."),
                    t("Открыть или выйти — через значок в трее.", "Open it or exit from the tray icon."),
                ],
                None,
                Target::Home,
                tray::Kind::Info,
            );
        }
    }
}
