//! Аккаунт: вход через Telegram (оверлей с этапами и опросом статуса раз в 2 секунды),
//! меню аккаунта, несколько аккаунтов у владельца, выход. Права админки зависят от роли.

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use slint::SharedString;

use eh_client::admin::AdminService;
use eh_client::favorites::Favorites;
use eh_client::session::{SessionError, SessionService, SessionUser};

use super::{post, App};
use crate::strings::{is_russian, l};
use crate::{AuthStage, MenuItem, Page};

fn t(ru: &str, en: &str) -> String {
    if is_russian() {
        ru.to_string()
    } else {
        en.to_string()
    }
}

#[derive(Default)]
pub struct AuthState {
    pub access_watch: Option<slint::Timer>,
    pub access_checking: bool,
    pub request_id: Option<String>,
    pub completing: bool,
    pub poll: Option<slint::Timer>,
    pub polling: bool,
}

pub fn start_access_watch(app: &Rc<App>) {
    let weak = Rc::downgrade(app);
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_secs(5), move || {
        let Some(app) = weak.upgrade() else { return };
        let Some(session) = app.session.borrow().clone() else { return };
        if session.token().is_none() && !session.is_restricted() {
            return;
        }
        if app.auth.borrow().access_checking {
            return;
        }
        app.auth.borrow_mut().access_checking = true;
        let previously_signed_in = session.is_authenticated();
        app.rt.spawn(async move {
            let _ = session.ensure_access().await;
            post(move |app| {
                app.auth.borrow_mut().access_checking = false;
                if !app.session.borrow().as_ref().is_some_and(|s| Arc::ptr_eq(s, &session)) {
                    return;
                }
                let restricted = session.is_restricted();
                let was_restricted = app.ui().get_account_restricted();
                app.ui().set_account_restricted(restricted);
                if restricted && !was_restricted {
                    let installs = app.installs.clone();
                    app.rt.spawn_blocking(move || installs.cancel_all(Duration::ZERO));
                }
                if previously_signed_in && !session.is_authenticated() {
                    app.on_account_changed(None, false);
                }
            });
        });
    });
    app.auth.borrow_mut().access_watch = Some(timer);
}

/// Роль для показа: вид монохромного знака (owner, beta, user, custom) и подпись. Кастомные
/// роли из бота — вместо системной (только отображение, права не меняются).
pub fn role_view(user: &SessionUser) -> (&'static str, String) {
    role_parts(&user.role, user.is_beta_tester, &user.custom_roles)
}

fn role_parts(role: &str, beta: bool, custom: &[String]) -> (&'static str, String) {
    let text = custom.iter().map(|r| strip_emoji(r)).filter(|r| !r.is_empty()).collect::<Vec<_>>().join(" · ");
    if !text.is_empty() {
        return ("custom", text);
    }
    role_kind(role, beta)
}

/// Подпись ролей без эмодзи — для меню и уведомлений.
pub fn roles_badge(user: &SessionUser) -> String {
    role_view(user).1
}

fn role_kind(role: &str, beta: bool) -> (&'static str, String) {
    if role.eq_ignore_ascii_case("Owner") {
        ("owner", "OWNER".into())
    } else if beta {
        ("beta", "BETA".into())
    } else {
        ("user", "USER".into())
    }
}

/// Без цветных эмодзи: знаки рядом с ролью — монохромные SVG, а не символы шрифта.
/// Убираются пиктограммы, флаги, вариационные селекторы и склейки эмодзи.
pub fn strip_emoji(text: &str) -> String {
    let emoji = |c: char| {
        matches!(c as u32,
            0x1F000..=0x1FAFF | 0x2600..=0x27BF | 0x2B00..=0x2BFF | 0x2300..=0x23FF | 0xFE00..=0xFE0F | 0x200D | 0x20E3 | 0xE0020..=0xE007F | 0x3030 | 0x303D | 0x3297 | 0x3299)
    };
    text.chars().filter(|c| !emoji(*c)).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}

impl App {
    pub(crate) fn session_or_create(&self) -> Arc<SessionService> {
        if let Some(s) = self.session.borrow().clone() {
            return s;
        }
        let s = SessionService::system(&self.settings.borrow().api_base_url);
        *self.session.borrow_mut() = Some(s.clone());
        s
    }

    pub fn update_account_button(self: &Rc<Self>) {
        let user = self.session.borrow().as_ref().and_then(|s| s.current_user());
        let ui = self.ui();
        match &user {
            Some(u) => {
                let (kind, role) = role_view(u);
                ui.set_account_text(u.display_name.as_str().into());
                ui.set_account_role(role.into());
                ui.set_account_role_kind(kind.into());
                ui.set_signed_in(true);
            }
            None => {
                ui.set_account_text(l("Sign in").into());
                ui.set_account_role(SharedString::new());
                ui.set_signed_in(false);
            }
        }
        self.apply_admin_access(user.as_ref());
    }

    /// Раздел Admin виден только Owner и только с сервером. Это удобство навигации: каждое
    /// действие всё равно проверяет роль на сервере.
    fn apply_admin_access(self: &Rc<Self>, user: Option<&SessionUser>) {
        let owner = user.is_some_and(|u| u.is_owner());
        let remote = self.catalog.borrow().is_remote();
        let admin = match (owner && remote, self.session.borrow().clone()) {
            (true, Some(s)) => {
                let base = s.base_url().to_string();
                Some(Arc::new(AdminService::new(&base, s)))
            }
            _ => None,
        };
        let visible = admin.is_some();
        *self.admin.borrow_mut() = admin;
        self.ui().set_admin_visible(visible);
        if !visible && self.page.get() == Page::Admin {
            self.load_page(Page::Home);
        }
    }

    /// После входа, восстановления или переключения: права, избранное, страница, обновления.
    pub fn on_account_changed(self: &Rc<Self>, user: Option<SessionUser>, reload_page: bool) {
        self.close_menu();
        self.ui().set_account_restricted(self.session.borrow().as_ref().is_some_and(|s| s.is_restricted()));
        self.update_account_button();
        let session = self.session.borrow().clone();
        let favorites = Arc::new(match (&session, self.settings.borrow().is_remote()) {
            (Some(s), true) => {
                let base = s.base_url().to_string();
                Favorites::server(&base, s.clone())
            }
            _ => Favorites::local(eh_client::paths::favorites_file()),
        });
        *self.favorites.borrow_mut() = favorites.clone();
        if user.is_some() && favorites.is_server_backed() {
            self.rt.spawn(async move {
                let _ = favorites.load().await;
                post(|app| {
                    if matches!(app.page.get(), Page::Library | Page::Home) {
                        app.load_page(app.page.get());
                    }
                    app.render_detail();
                });
            });
        }
        if reload_page && (self.page.get() != Page::Admin || self.admin.borrow().is_some()) {
            self.load_page(self.page.get());
        }
        if user.is_some() {
            super::settings::check_updates(self, false);
        }
        if self.page.get() == Page::Settings {
            self.render_settings();
        }
    }

    pub fn account_clicked(self: &Rc<Self>) {
        let session = self.session_or_create();
        if self.ui().get_menu_open() {
            self.close_menu();
            return;
        }
        match session.current_user().filter(|_| session.is_authenticated()) {
            Some(user) => self.show_account_menu(&session, &user),
            None => self.open_auth(),
        }
    }

    fn show_account_menu(self: &Rc<Self>, session: &Arc<SessionService>, user: &SessionUser) {
        let mut items = vec![];
        // Другие аккаунты этого компьютера: переключение без нового входа
        for other in session.other_accounts() {
            let badge = role_parts(&other.role, other.is_beta_tester, &other.custom_roles).1;
            items.push(MenuItem {
                id: format!("switch:{}", other.user_id).into(),
                icon: "\u{E748}".into(),
                text: format!("{} · {badge}", other.display_name).into(),
                hint: SharedString::new(),
                accent: false,
            });
        }
        // Только у владельца: проверка приложения под разными аккаунтами
        if session.can_use_several_accounts() {
            items.push(MenuItem { id: "add".into(), icon: "\u{E8FA}".into(), text: l("Add account").into(), hint: SharedString::new(), accent: false });
        }
        items.push(MenuItem {
            id: "logout".into(),
            icon: "\u{F3B1}".into(),
            text: t("Выйти из аккаунта", "Sign out").into(),
            hint: SharedString::new(),
            accent: false,
        });
        // Меню — под кнопкой аккаунта (правый край Slint сам прижмёт к окну)
        let ui = self.ui();
        let (x, y) = (ui.get_account_x(), ui.get_account_bottom() + 6.0);
        let (kind, role) = role_view(user);
        self.show_menu(&user.display_name, &format!("{} {role}", t("Роль:", "Role:")), items, x, y, |app, id| {
            if id == "add" {
                // Текущий аккаунт остаётся: новый вход добавит ещё один
                app.open_auth();
            } else if id == "logout" {
                app.logout();
            } else if let Some(uid) = id.strip_prefix("switch:").and_then(|v| v.parse::<i64>().ok()) {
                app.switch_account(uid);
            }
        });
        // Знак роли в подзаголовке — тот же, что у кнопки аккаунта
        ui.set_menu_subheader_icon(kind.into());
        ui.set_menu_telegram_id(user.telegram_id_text().unwrap_or_default().into());
    }

    pub fn copy_profile_telegram_id(self: &Rc<Self>) {
        let session = self.session.borrow().clone();
        let id = session.as_ref().filter(|s| s.is_authenticated()).and_then(|s| s.current_user()).and_then(|u| u.telegram_id_text());
        let Some(id) = id.filter(|id| self.ui().get_menu_open() && self.ui().get_menu_telegram_id().as_str() == id) else { return };
        let copied = crate::platform::try_copy_text(&id, self.hwnd.get());
        self.toast(&if copied { l("Copied") } else { t("Буфер обмена недоступен", "Clipboard unavailable") }, !copied);
    }

    fn switch_account(self: &Rc<Self>, user_id: i64) {
        let Some(session) = self.session.borrow().clone() else { return };
        self.rt.spawn(async move {
            let user = session.switch_to(user_id).await;
            post(move |app| match user {
                Some(u) => {
                    app.toast(&format!("{}: {} ({})", t("Аккаунт", "Account"), u.display_name, roles_badge(&u)), true);
                    app.on_account_changed(Some(u), true);
                }
                None => {
                    app.toast(
                        &t(
                            "Не удалось войти в этот аккаунт: сессия истекла или сервер недоступен. Войдите заново.",
                            "Could not switch: the session expired or the server is unavailable. Sign in again.",
                        ),
                        false,
                    );
                    app.update_account_button();
                }
            });
        });
    }

    fn logout(self: &Rc<Self>) {
        let Some(session) = self.session.borrow().clone() else { return };
        self.rt.spawn(async move {
            let _ = session.logout_to_saved_owner().await;
            post(move |app| {
                if !app.session.borrow().as_ref().is_some_and(|active| Arc::ptr_eq(active, &session)) {
                    return;
                }
                let next = session.current_user();
                app.toast(&l("Signed out"), false);
                // Есть другие сохранённые аккаунты — переходим на следующий
                if let Some(next) = next {
                    app.on_account_changed(Some(next), true);
                    return;
                }
                app.on_account_changed(None, true);
                app.open_auth();
            });
        });
    }

    // ------------------------------------------------------------------ оверлей входа

    pub fn open_auth(self: &Rc<Self>) {
        let ui = self.ui();
        if ui.get_auth_open() {
            return;
        }
        self.session_or_create();
        self.set_auth(AuthStage::Idle, &l("Waiting for sign-in"), &l("Press the button to start signing in with Telegram."));
        ui.set_auth_button(l("Continue with Telegram").into());
        ui.set_auth_number(SharedString::new());
        ui.set_auth_can_cancel(false);
        ui.set_auth_completing(false);
        ui.set_auth_open(true);
    }

    pub fn close_auth(self: &Rc<Self>) {
        if self.auth.borrow().completing {
            return;
        }
        let request = self.auth.borrow_mut().request_id.take();
        self.stop_polling();
        if let (Some(id), Some(s)) = (request, self.session.borrow().clone()) {
            self.rt.spawn(async move {
                let _ = s.cancel_telegram_login(&id).await;
            });
        }
        self.ui().set_auth_open(false);
    }

    fn set_auth(&self, stage: AuthStage, title: &str, hint: &str) {
        let ui = self.ui();
        ui.set_auth_stage(stage);
        ui.set_auth_title(title.into());
        ui.set_auth_hint(hint.into());
    }

    pub fn auth_start(self: &Rc<Self>) {
        if self.auth.borrow().completing || self.auth.borrow().request_id.is_some() {
            return;
        }
        let session = self.session_or_create();
        let ui = self.ui();
        ui.set_auth_button(l("Opening Telegram…").into());
        ui.set_auth_number(SharedString::new());
        self.set_auth(
            AuthStage::Starting,
            &t("Открываем Telegram", "Opening Telegram"),
            &t("Создаём запрос входа на сервере…", "Creating a sign-in request on the server…"),
        );
        self.rt.spawn(async move {
            let result = session.start_telegram_login().await;
            post(move |app| {
                let ui = app.ui();
                ui.set_auth_button(l("Continue with Telegram").into());
                match result {
                    Ok(challenge) => {
                        // Имя бота приходит с сервера и попадает в ссылку t.me: только допустимое
                        // имя Telegram (5–32 символа, буквы, цифры, «_»), иначе ссылка могла бы
                        // увести на чужой сайт (например, «x@evil.example»)
                        let Some(bot) = challenge
                            .bot_username
                            .clone()
                            .map(|b| b.trim().trim_start_matches('@').to_string())
                            .filter(|b| eh_client::session::is_telegram_username(b))
                        else {
                            app.set_auth(
                                AuthStage::Error,
                                &l("Sign-in failed"),
                                &t(
                                    "Сервер не настроен для входа через Telegram. Попробуйте позже.",
                                    "The server is not set up for Telegram sign-in. Try again later.",
                                ),
                            );
                            return;
                        };
                        app.auth.borrow_mut().request_id = Some(challenge.request_id.clone());
                        app.set_auth(
                            AuthStage::Waiting,
                            &t("Откройте Telegram", "Open Telegram"),
                            &format!(
                                "{} @{bot} {}",
                                t("В чате", "In the chat with"),
                                t(
                                    "нажмите Start, затем «Да, войти». Приложение продолжит само.",
                                    "press Start, then “Yes, sign in”. The app continues by itself."
                                )
                            ),
                        );
                        ui.set_auth_can_cancel(true);
                        let link = format!("https://t.me/{bot}?start={}", challenge.request_id);
                        if !eh_client::platform::process::shell_open(&link) {
                            app.set_auth(
                                AuthStage::Waiting,
                                &t("Откройте Telegram", "Open Telegram"),
                                &format!(
                                    "{} t.me/{bot}, {}",
                                    t("Telegram не открылся сам. Откройте", "Telegram did not open. Open"),
                                    t("нажмите Start, затем «Да, войти».", "press Start, then “Yes, sign in”.")
                                ),
                            );
                        }
                        app.start_polling();
                    }
                    Err(e) => app.set_auth(AuthStage::Error, &l("Sign-in failed"), &e.to_string()),
                }
            });
        });
    }

    fn start_polling(self: &Rc<Self>) {
        let timer = slint::Timer::default();
        let weak = Rc::downgrade(self);
        timer.start(slint::TimerMode::Repeated, Duration::from_secs(2), move || {
            if let Some(app) = weak.upgrade() {
                app.poll_auth();
            }
        });
        self.auth.borrow_mut().poll = Some(timer);
        self.poll_auth();
    }

    fn stop_polling(&self) {
        if let Some(t) = self.auth.borrow_mut().poll.take() {
            t.stop();
        }
    }

    fn poll_auth(self: &Rc<Self>) {
        let (request, completing, polling) = {
            let a = self.auth.borrow();
            (a.request_id.clone(), a.completing, a.polling)
        };
        let (Some(request), false, false) = (request, completing, polling) else { return };
        let Some(session) = self.session.borrow().clone() else { return };
        self.auth.borrow_mut().polling = true;
        self.rt.spawn(async move {
            let status = session.login_status(&request).await;
            post(move |app| {
                app.auth.borrow_mut().polling = false;
                // Пока шёл запрос, вход могли отменить
                if app.auth.borrow().request_id.as_deref() != Some(request.as_str()) {
                    return;
                }
                // Фоновый опрос: единичный сбой сети не пугает пользователя
                let Ok(status) = status else { return };
                let ui = app.ui();
                match status.status.as_str() {
                    "confirm" => app.set_auth(
                        AuthStage::Waiting,
                        &l("Confirm in Telegram"),
                        &t(
                            "В чате с ботом нажмите «Да, войти». Приложение продолжит само.",
                            "In the bot chat press “Yes, sign in”. The app continues by itself.",
                        ),
                    ),
                    "number" => {
                        // Первый вход на устройстве: число нажимают в боте, видно оно только здесь
                        let n = status.number.map(|n| n.to_string()).unwrap_or_default();
                        ui.set_auth_number(n.clone().into());
                        app.set_auth(
                            AuthStage::Waiting,
                            &format!("{} {n}", t("Нажмите в Telegram число", "Press the number in Telegram:")),
                            &t(
                                "Первый вход на этом устройстве: для защиты выберите в боте число, которое написано здесь.",
                                "First sign-in on this device: for protection, pick the number shown here in the bot.",
                            ),
                        );
                    }
                    "expired" => app.finish_auth(
                        &t("Время вышло", "Time is up"),
                        &t(
                            "Запрос входа истёк. Нажмите «Продолжить через Telegram», чтобы повторить.",
                            "The sign-in request expired. Press “Continue with Telegram” to retry.",
                        ),
                    ),
                    "declined" => {
                        let (title, message) = declined(status.reason.as_deref());
                        app.finish_auth(&title, &message);
                    }
                    "confirmed" => app.complete_auth(),
                    _ => {}
                }
            });
        });
    }

    /// Любой конец входа без сессии: причина видна, кнопка остаётся для повтора.
    fn finish_auth(&self, title: &str, message: &str) {
        self.stop_polling();
        {
            let mut a = self.auth.borrow_mut();
            a.request_id = None;
            a.completing = false;
        }
        let ui = self.ui();
        ui.set_auth_number(SharedString::new());
        ui.set_auth_can_cancel(false);
        ui.set_auth_completing(false);
        self.set_auth(AuthStage::Error, title, message);
    }

    fn complete_auth(self: &Rc<Self>) {
        let Some(request) = self.auth.borrow().request_id.clone() else { return };
        if self.auth.borrow().completing {
            return;
        }
        self.auth.borrow_mut().completing = true;
        self.stop_polling();
        let ui = self.ui();
        ui.set_auth_completing(true);
        ui.set_auth_can_cancel(false);
        ui.set_auth_button(l("Checking sign-in…").into());
        self.set_auth(
            AuthStage::Confirming,
            &t("Проверка авторизации", "Checking sign-in"),
            &t("Получаем сессию с сервера…", "Getting the session from the server…"),
        );
        let Some(session) = self.session.borrow().clone() else { return };
        self.rt.spawn(async move {
            let result = session.complete_telegram_login(&request).await;
            post(move |app| {
                let ui = app.ui();
                ui.set_auth_button(l("Continue with Telegram").into());
                match result {
                    Ok(user) => {
                        {
                            let mut a = app.auth.borrow_mut();
                            a.request_id = None;
                            a.completing = false;
                        }
                        ui.set_auth_completing(false);
                        ui.set_auth_number(SharedString::new());
                        app.set_auth(
                            AuthStage::Done,
                            &t("Вы успешно вошли в аккаунт", "You are signed in"),
                            &format!("{} · {} · {}", t("Устройство привязано", "Device linked"), user.display_name, roles_badge(&user)),
                        );
                        let name = user.display_name.clone();
                        let badge = roles_badge(&user);
                        app.on_account_changed(Some(user), true);
                        let weak = Rc::downgrade(app);
                        slint::Timer::single_shot(Duration::from_millis(700), move || {
                            if let Some(app) = weak.upgrade() {
                                app.ui().set_auth_open(false);
                                app.toast(&format!("{} {name} ({badge})", t("Вход выполнен:", "Signed in as")), true);
                            }
                        });
                    }
                    // Свой текст, а не ответ сервера: прежний сервер советовал отвязать устройство в
                    // боте, а теперь это делает только владелец по обращению в поддержку
                    Err(SessionError::DeviceConflict(_)) => {
                        let (title, text) = declined(Some("device_mismatch"));
                        app.finish_auth(&title, &text)
                    }
                    Err(e) => app.finish_auth(&l("Sign-in failed"), &e.to_string()),
                }
            });
        });
    }

    pub fn auth_cancel(self: &Rc<Self>) {
        if self.auth.borrow().completing {
            return;
        }
        let request = self.auth.borrow_mut().request_id.take();
        self.stop_polling();
        if let (Some(id), Some(s)) = (request, self.session.borrow().clone()) {
            self.rt.spawn(async move {
                let _ = s.cancel_telegram_login(&id).await;
            });
        }
        let ui = self.ui();
        ui.set_auth_can_cancel(false);
        ui.set_auth_number(SharedString::new());
        self.set_auth(
            AuthStage::Idle,
            &l("Waiting for sign-in"),
            &t("Вход отменён. Нажмите кнопку, чтобы начать заново.", "Sign-in canceled. Press the button to start again."),
        );
    }
}

fn declined(reason: Option<&str>) -> (String, String) {
    match reason {
        Some("device_mismatch") => (
            t("Другое устройство", "Another device"),
            t("Ваш аккаунт привязан к другому устройству. Если вы сменили компьютер, напишите в поддержку @editorhelper_support и укажите свой Telegram ID — устройство отвяжут, после этого войдите снова.", "Your account is linked to another device. If you changed computers, write to support @editorhelper_support with your Telegram ID — the device will be unlinked, then sign in again."),
        ),
        Some("wrong_number") => (t("Неверное число", "Wrong number"), t("В боте выбрано не то число, вход отменён. Нажмите «Продолжить через Telegram» и попробуйте ещё раз.", "The wrong number was picked in the bot, sign-in canceled. Press “Continue with Telegram” and try again.")),
        Some("blocked") => (t("Аккаунт заблокирован", "Account blocked"), t("Доступ к этому аккаунту закрыт администратором.", "Access to this account was closed by the administrator.")),
        _ => (l("Sign-in canceled"), t("Вход отменён в Telegram. Нажмите «Продолжить через Telegram», если хотите войти.", "Sign-in was canceled in Telegram. Press “Continue with Telegram” to sign in.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_have_monochrome_kinds_and_no_emoji() {
        assert_eq!(role_parts("Owner", false, &[]), ("owner", "OWNER".to_string()));
        assert_eq!(role_parts("User", true, &[]), ("beta", "BETA".to_string()));
        assert_eq!(role_parts("User", false, &[]), ("user", "USER".to_string()));
        // Роли из бота: эмодзи вырезаются, текст остаётся
        assert_eq!(role_parts("User", false, &["🎬 Монтажёр".into(), "⭐️ VIP".into()]), ("custom", "Монтажёр · VIP".to_string()));
        // Роль из одного эмодзи — как системная
        assert_eq!(role_parts("User", true, &["🧪".into()]), ("beta", "BETA".to_string()));
        assert_eq!(strip_emoji("👨‍💻 Dev 🇷🇺"), "Dev");
    }
}
