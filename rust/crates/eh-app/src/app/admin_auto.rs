//! Раздел «Автоимпорт» админ-панели: что сервер нашёл в канале и что с этим стало.
//! Сервер сам проверяет канал по расписанию; здесь — счётчики, кнопка «Проверить новые
//! файлы», повторный разбор и полная проверка загрузки отдельного ресурса.

use std::rc::Rc;

use serde_json::Value;
use slint::{ModelRc, VecModel};

use super::{post, App};
use crate::strings::is_russian;
use crate::{AutoItem, AutoStat};

fn t(ru: &str, en: &str) -> String {
    if is_russian() {
        ru.to_string()
    } else {
        en.to_string()
    }
}

fn when(ts: Option<i64>) -> String {
    match ts.and_then(|t| chrono::DateTime::from_timestamp(t, 0)) {
        Some(d) => d.with_timezone(&chrono::Local).format("%d.%m %H:%M").to_string(),
        None => t("ещё не было", "never"),
    }
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

/// текст сервера на языке интерфейса
fn remote(text: &str) -> String {
    eh_client::remote_text::localize(text)
}

fn n(v: &Value, k: &str) -> i64 {
    v.get(k).and_then(Value::as_i64).unwrap_or(0)
}

fn size_text(bytes: i64) -> String {
    eh_client::format::file_size(bytes)
}

/// Строка ресурса: версия · сборка · способ установки · установщик.
fn item_row(i: &Value) -> AutoItem {
    let method =
        i.get("method").and_then(Value::as_str).and_then(eh_shared::install_recipe::InstallMethod::parse).map(|m| m.title().to_string()).unwrap_or_default();
    let mut parts: Vec<String> = vec![];
    for p in [s(i, "version"), remote(&s(i, "build")), method, s(i, "installer")] {
        if !p.is_empty() {
            parts.push(p);
        }
    }
    if n(i, "size") > 0 {
        parts.push(size_text(n(i, "size")));
    }
    let first = |k: &str| i.get(k).and_then(Value::as_array).and_then(|a| a.first()).and_then(Value::as_str).map(str::to_string);
    let review = i.get("review").and_then(Value::as_array).map(|a| a.len()).unwrap_or(0);
    let note = [
        s(i, "error"),
        s(i, "reason"),
        first("problems").unwrap_or_default(),
        first("review").map(|r| if review > 1 { format!("{r} (+{})", review - 1) } else { r }).unwrap_or_default(),
    ]
    .into_iter()
    .find(|x| !x.is_empty())
    .map(|x| remote(&x))
    .unwrap_or_default();
    let verify = i.get("verify").filter(|v| !v.is_null());
    let verify_text = match verify {
        Some(v) if v.get("ok").and_then(Value::as_bool) == Some(true) => {
            let mut text =
                format!("{} {} {}, SHA-256", t("Загрузка проверена: скачано", "Download checked:"), size_text(n(v, "bytes")), t("целиком", "in full"));
            if n(v, "crcChecked") > 0 {
                text.push_str(&format!(" · {} {}", t("контрольных сумм архива сошлось:", "archive checksums matched:"), n(v, "crcChecked")));
            }
            if n(v, "crcUnverifiable") > 0 {
                text.push_str(&format!(" · {} {}", t("без распаковки не проверить:", "not checkable without unpacking:"), n(v, "crcUnverifiable")));
            }
            text
        }
        Some(v) => {
            let mut text = format!("{} {}", t("Проверка загрузки не прошла:", "Download check failed:"), remote(&s(v, "error")));
            if v.get("retry").and_then(Value::as_bool) == Some(true) {
                text.push_str(&format!(" · {}", t("сервер повторит сам примерно через час", "the server will retry in about an hour")));
            }
            text
        }
        None if i.get("verifyRequested").and_then(Value::as_bool) == Some(true) => t("Проверка загрузки запрошена", "Download check requested"),
        None => String::new(),
    };
    let status = s(i, "status");
    AutoItem {
        key: s(i, "key").into(),
        title: s(i, "title").into(),
        status: status.clone().into(),
        status_text: remote(&s(i, "statusText")).into(),
        line: parts.join(" · ").into(),
        note: note.into(),
        card_id: s(i, "cardId").into(),
        can_verify: matches!(status.as_str(), "imported" | "linked") && n(i, "size") > 0,
        verify_text: verify_text.into(),
    }
}

impl App {
    /// Загрузить состояние автоимпорта (и повторить, пока идёт обход).
    pub fn admin_auto_load(self: &Rc<Self>) {
        let Some(svc) = self.admin.borrow().clone() else { return };
        self.rt.spawn(async move {
            let result = svc.autoimport().await;
            post(move |app| {
                let ui = app.ui();
                match result {
                    Ok(v) => {
                        let c = v.get("counts").cloned().unwrap_or(Value::Null);
                        let stat = |label: String, value: i64, alert: bool| AutoStat {
                            label: label.into(),
                            value: value.to_string().into(),
                            alert: alert && value > 0,
                        };
                        let stats = vec![
                            stat(t("Новых файлов", "New files"), n(&c, "newFiles"), false),
                            stat(t("Карточек создано", "Cards created"), n(&c, "cardsCreated"), false),
                            stat(t("Версий добавлено", "Versions added"), n(&c, "versions"), false),
                            stat(t("Репаков", "Repacks"), n(&c, "repacks"), false),
                            stat(t("На проверку", "To review"), n(&c, "review"), true),
                            stat(t("Ошибок", "Errors"), n(&c, "errors"), true),
                            stat(t("Не импортируется", "Not imported"), n(&c, "blocked"), false),
                            stat(t("Загрузок проверено", "Downloads checked"), n(&c, "verified"), false),
                        ];
                        ui.set_admin_auto_stats(ModelRc::new(VecModel::from(stats)));
                        let items: Vec<AutoItem> = v.get("items").and_then(Value::as_array).map(|a| a.iter().map(item_row).collect()).unwrap_or_default();
                        ui.set_admin_auto_items(ModelRc::new(VecModel::from(items)));
                        let running = v.get("running").and_then(Value::as_bool) == Some(true);
                        let verifying = v.get("verifying").and_then(Value::as_bool) == Some(true);
                        let mut summary = if v.get("enabled").and_then(Value::as_bool) == Some(true) {
                            format!(
                                "{} {} · {} {} · {} {} {}",
                                t("Канал", "Channel"),
                                s(&v, "channel"),
                                t("последняя успешная проверка:", "last successful check:"),
                                when(v.get("lastSuccessAt").and_then(Value::as_i64)),
                                t("каждые", "every"),
                                n(&v, "intervalMinutes"),
                                t("мин", "min")
                            )
                        } else {
                            t(
                                "Автоимпорт на сервере выключен или чтение постов не настроено.",
                                "Auto-import is off on the server or post reading is not configured.",
                            )
                        };
                        if running {
                            summary.push_str(&format!(" · {}", t("идёт проверка канала…", "checking the channel…")));
                        } else if verifying {
                            summary.push_str(&format!(" · {}", t("идёт проверка загрузок…", "checking downloads…")));
                        }
                        if let Some(e) = v.get("lastError").and_then(Value::as_str) {
                            summary.push_str(&format!(" · {} {e}", t("последняя ошибка:", "last error:")));
                        }
                        ui.set_admin_auto_summary(summary.into());
                        ui.set_admin_auto_busy(running);
                        ui.set_admin_auto_visible(true);
                        // Пока сервер работает — обновляем раз в несколько секунд
                        if running || verifying {
                            let weak = Rc::downgrade(app);
                            slint::Timer::single_shot(std::time::Duration::from_secs(4), move || {
                                if let Some(app) = weak.upgrade() {
                                    if app.page.get() == crate::Page::Admin {
                                        app.admin_auto_load();
                                    }
                                }
                            });
                        }
                    }
                    // Старый сервер без автоимпорта — раздел просто не показываем
                    Err(e) if e.status == 404 => ui.set_admin_auto_visible(false),
                    Err(e) => {
                        ui.set_admin_auto_visible(true);
                        ui.set_admin_auto_message(e.message.into());
                    }
                }
            });
        });
    }

    pub fn admin_auto_run(self: &Rc<Self>) {
        let Some(svc) = self.admin.borrow().clone() else { return };
        let ui = self.ui();
        ui.set_admin_auto_busy(true);
        ui.set_admin_auto_message(t("Проверяем канал…", "Checking the channel…").into());
        self.rt.spawn(async move {
            let result = svc.autoimport_run().await;
            post(move |app| {
                let ui = app.ui();
                match result {
                    Ok(v) => ui.set_admin_auto_message(remote(&s(&v, "message")).into()),
                    Err(e) => {
                        ui.set_admin_auto_busy(false);
                        ui.set_admin_auto_message(e.message.into());
                    }
                }
                app.admin_auto_load();
            });
        });
    }

    pub fn admin_auto_action(self: &Rc<Self>, key: &str, action: &str) {
        if action == "open" {
            let card = self.ui().get_admin_auto_items();
            let id = slint::Model::iter(&card).find(|i| i.key == key).map(|i| i.card_id.to_string()).unwrap_or_default();
            if !id.is_empty() {
                self.admin_open_editor(Some(id));
            }
            return;
        }
        let Some(svc) = self.admin.borrow().clone() else { return };
        let (key, action) = (key.to_string(), action.to_string());
        self.rt.spawn(async move {
            let result = svc.autoimport_item(&action, &key).await;
            post(move |app| {
                let ui = app.ui();
                match result {
                    Ok(v) => ui.set_admin_auto_message(remote(&s(&v, "message")).into()),
                    Err(e) => ui.set_admin_auto_message(e.message.into()),
                }
                app.admin_auto_load();
                if action == "reanalyze" {
                    // Разбор идёт на сервере: список карточек обновится после него
                    let weak = Rc::downgrade(app);
                    slint::Timer::single_shot(std::time::Duration::from_secs(6), move || {
                        if let Some(app) = weak.upgrade() {
                            app.admin_reload();
                        }
                    });
                }
            });
        });
    }
}
