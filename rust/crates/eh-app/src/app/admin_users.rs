//! Админка: пользователь по Telegram ID и его компьютер. Сам пользователь устройство не
//! отвязывает: пишет в поддержку со своим Telegram ID, а владелец находит его здесь и
//! отвязывает. Роль Owner сервер проверяет на каждом запросе, панель — только удобство.

use std::rc::Rc;

use eh_client::admin::AdminUser;
use eh_client::model::parse_date;

use super::{post, App};
use crate::strings::{l, lf};
use crate::AdminUserCard;

fn when(value: &str) -> String {
    parse_date(value)
        .filter(|d| d.timestamp() > 0)
        .map(|d| d.with_timezone(&chrono::Local).format("%d.%m.%Y %H:%M").to_string())
        .unwrap_or_else(|| "—".into())
}

fn device_name(u: &AdminUser) -> String {
    u.device.as_ref().and_then(|d| d.label.clone()).filter(|x| !x.trim().is_empty()).unwrap_or_else(|| l("unnamed"))
}

pub(super) fn user_card(u: &AdminUser) -> AdminUserCard {
    let mut details = vec![format!("Telegram ID {}", u.telegram_id.map(|v| v.to_string()).unwrap_or_else(|| "—".into()))];
    details.push(if u.role.eq_ignore_ascii_case("Owner") { l("owner") } else { l("user") });
    if u.is_blocked {
        details.push(l("blocked"));
    }
    let dates = u.device.as_ref().map(|d| lf("Linked {0} · last sign-in {1}", &[&when(&d.bound_at), &when(&d.last_seen_at)])).unwrap_or_default();
    AdminUserCard {
        found: true,
        name: if u.display_name.trim().is_empty() { l("unnamed") } else { u.display_name.clone() }.into(),
        details: details.join(" · ").into(),
        has_device: u.device.is_some(),
        device: lf("Computer: {0}", &[&device_name(u)]).into(),
        device_dates: dates.into(),
    }
}

impl App {
    pub fn admin_user_find(self: &Rc<Self>) {
        self.admin_user_lookup(None);
    }

    /// Поиск; `done` — сообщение после отвязки, чтобы оно не стёрлось обновлённой карточкой.
    fn admin_user_lookup(self: &Rc<Self>, done: Option<String>) {
        let Some(svc) = self.admin_service() else { return };
        let ui = self.ui();
        let query = ui.get_admin_user_query().trim().to_string();
        let Some(telegram_id) = query.parse::<i64>().ok().filter(|v| *v > 0) else {
            ui.set_admin_user_message(l("Enter a numeric Telegram ID.").into());
            return;
        };
        self.admin_state.borrow_mut().user = None;
        ui.set_admin_user_card(AdminUserCard::default());
        ui.set_admin_user_busy(true);
        ui.set_admin_user_message(done.clone().unwrap_or_default().into());
        self.rt.spawn(async move {
            let result = svc.find_user(telegram_id).await;
            post(move |app| {
                let ui = app.ui();
                ui.set_admin_user_busy(false);
                // Пока шёл запрос, в поле могли ввести другой ID
                if ui.get_admin_user_query().trim() != telegram_id.to_string() {
                    return;
                }
                match result {
                    Ok(Some(u)) => {
                        ui.set_admin_user_card(user_card(&u));
                        app.admin_state.borrow_mut().user = Some(u);
                    }
                    Ok(None) => ui.set_admin_user_message(lf("No user with Telegram ID {0}. They need to sign in to Editor Helper at least once.", &[&telegram_id]).into()),
                    Err(e) => ui.set_admin_user_message(e.message.into()),
                }
            });
        });
    }

    pub fn admin_user_unbind(self: &Rc<Self>) {
        let Some(u) = self.admin_state.borrow().user.clone().filter(|u| u.device.is_some()) else { return };
        let name = if u.display_name.trim().is_empty() { l("unnamed") } else { u.display_name.clone() };
        self.ask(
            &l("Unlink the device?"),
            &lf(
                "{0} is signed out on “{1}”. The account, subscription and settings stay — after that they can sign in on a new computer.",
                &[&name, &device_name(&u)],
            ),
            &l("Unlink"),
            &l("Cancel"),
            "",
            move |app, answer| {
                if answer == "ok" {
                    app.admin_user_do_unbind(u.id);
                }
            },
        );
    }

    fn admin_user_do_unbind(self: &Rc<Self>, user_id: i64) {
        let Some(svc) = self.admin_service() else { return };
        let ui = self.ui();
        ui.set_admin_user_busy(true);
        ui.set_admin_user_message("".into());
        self.rt.spawn(async move {
            let result = svc.unbind_device(user_id).await;
            post(move |app| {
                let ui = app.ui();
                ui.set_admin_user_busy(false);
                match result {
                    Ok(()) => {
                        eh_shared::diagnostics::info("admin.device", &format!("Device unlinked for user {user_id}"));
                        let text = l("Device unlinked, the user's sessions are closed.");
                        app.set_status(&text);
                        app.admin_user_lookup(Some(text));
                    }
                    Err(e) if e.status == 401 => ui.set_admin_user_message(l("The session has expired — sign in again as the Owner.").into()),
                    Err(e) => ui.set_admin_user_message(e.message.into()),
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eh_client::admin::AdminUserDevice;

    #[test]
    fn card_shows_device_or_its_absence() {
        let mut u = AdminUser {
            id: 7,
            telegram_id: Some(555),
            display_name: "@ivan".into(),
            role: "User".into(),
            device: Some(AdminUserDevice { label: Some("Мой ПК".into()), bound_at: "2026-11-02T10:00:00Z".into(), last_seen_at: String::new() }),
            ..Default::default()
        };
        let c = user_card(&u);
        assert!(c.found && c.has_device);
        assert!(c.details.contains("555"));
        assert!(c.device.contains("Мой ПК"));
        assert!(c.device_dates.contains("—"), "нет даты последнего входа — прочерк");
        u.device = None;
        u.is_blocked = true;
        let c = user_card(&u);
        assert!(!c.has_device);
        assert_eq!(c.details.matches(" · ").count(), 2, "ID · роль · блокировка");
    }
}
