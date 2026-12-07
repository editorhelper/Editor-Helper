//! Самоснимок окна для визуальных проверок: при `EH_SNAPSHOT_DIR` приложение само
//! проходит по страницам из `EH_SNAPSHOT_PAGES` (home,all,settings,…), сохраняет PNG
//! собственного окна (`Window::take_snapshot`, без захвата экрана) и закрывается.

use std::rc::Rc;
use std::time::Duration;

use slint::ComponentHandle;

use crate::app::App;
use crate::Page;

pub fn maybe_start(app: &Rc<App>) {
    let Some(dir) = std::env::var_os("EH_SNAPSHOT_DIR").map(std::path::PathBuf::from) else { return };
    let pages: Vec<String> =
        std::env::var("EH_SNAPSHOT_PAGES").unwrap_or_else(|_| "home".into()).split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    let delay = std::env::var("EH_SNAPSHOT_DELAY_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(2500u64);
    let _ = std::fs::create_dir_all(&dir);
    // Размер из EH_WINDOW_SIZE при создании окна перекрывается предпочтительным размером
    // окна Slint — для проверок вёрстки задаём его ещё раз, уже показанному окну
    if let Some((w, h)) = std::env::var("EH_WINDOW_SIZE").ok().and_then(|v| {
        let (w, h) = v.split_once(',')?;
        Some((w.trim().parse::<f32>().ok()?, h.trim().parse::<f32>().ok()?))
    }) {
        app.ui().window().set_size(slint::LogicalSize::new(w, h));
    }
    #[cfg(feature = "ui-script")]
    if crate::uiscript::maybe_start(app, dir.clone()) {
        return;
    }
    step(Rc::downgrade(app), dir, pages, 0, delay);
}

fn step(weak: std::rc::Weak<App>, dir: std::path::PathBuf, pages: Vec<String>, index: usize, delay: u64) {
    let Some(app) = weak.upgrade() else { return };
    if index >= pages.len() {
        let _ = slint::quit_event_loop();
        return;
    }
    let name = pages[index].clone();
    navigate(&app, &name);
    slint::Timer::single_shot(Duration::from_millis(delay), move || {
        if let Some(app) = weak.upgrade() {
            let file = dir.join(format!("{:02}-{}.png", index, name.replace([':', '/', '\\'], "_")));
            match app.ui().window().take_snapshot() {
                Ok(buf) => {
                    let _ = image::save_buffer(&file, buf.as_bytes(), buf.width(), buf.height(), image::ColorType::Rgba8);
                }
                Err(e) => eh_client::crash_log::write("snapshot", &e.to_string()),
            }
            step(weak, dir, pages, index + 1, delay);
        }
    });
}

/// home, all, scripts, plugins, programs, library, downloads, admin, settings, auth,
/// detail:<id>, first-detail, menu, update-dialog
pub(crate) fn navigate(app: &Rc<App>, name: &str) {
    let page = match name {
        "home" => Some(Page::Home),
        "all" => Some(Page::All),
        "scripts" => Some(Page::Scripts),
        "plugins" => Some(Page::Plugins),
        "programs" => Some(Page::Programs),
        "library" => Some(Page::Library),
        "downloads" => Some(Page::Downloads),
        "admin" => Some(Page::Admin),
        "settings" => Some(Page::Settings),
        _ => None,
    };
    if let Some(p) = page {
        app.ui().set_auth_open(false);
        app.load_page(p);
        return;
    }
    match name {
        "auth" => app.open_auth(),
        "first-detail" => {
            let first = app.resources.borrow().as_ref().and_then(|r| r.first().map(|r| r.id.clone()));
            if let Some(id) = first {
                app.open_resource(&id);
            }
        }
        "new-card" => app.admin_open_editor(None),
        // Блок «Устройство пользователя» с выдуманной карточкой: проверка вёрстки без сервера
        "admin-device" => {
            app.load_page(Page::Admin);
            let ui = app.ui();
            ui.set_admin_user_visible(true);
            ui.set_admin_user_query("123456789".into());
            ui.set_admin_user_card(crate::AdminUserCard {
                found: true,
                name: "@layout_check".into(),
                details: "Telegram ID 123456789 · пользователь".into(),
                has_device: true,
                device: "Компьютер: DESKTOP-LAYOUT".into(),
                device_dates: "Привязан 02.11.2026 10:00 · последний вход 29.11.2026 09:00".into(),
            });
        }
        // Окно ручного удаления с выдуманным планом: только вёрстка, кнопка «Удалить» не
        // нажимается (снимок делается до ответа, задание не создаётся)
        "manual-uninstall" => {
            use eh_client::install::manual_uninstall::{FolderInfo, ManualPlan, ProductKey};
            let card = eh_client::model::Resource { id: "layout-check".into(), title: "Adobe After Effects 2099".into(), ..Default::default() };
            // Как у After Effects без записи в «Установленных приложениях»
            let root = r"C:\Program Files\Adobe\Adobe After Effects 2099";
            let plan = ManualPlan {
                program: card.title.clone(),
                entry: None,
                product_keys: vec![ProductKey { path: r"SOFTWARE\Adobe\After Effects\99.0".into() }],
                folder: Some(FolderInfo { path: root.into(), files: 3834, bytes: 4_742_000_000 }),
                folder_note: None,
                shortcuts: vec![r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Adobe After Effects 2099.lnk".into()],
                user_content: vec![format!(r"{root}\Support Files\Plug-ins").into(), format!(r"{root}\Support Files\Scripts").into(), format!(r"{root}\Support Files\Presets").into()],
                kept: vec![],
                related: {
                    use eh_client::install::related_data::{Item, Kind};
                    let folder = |kind, path: &str, bytes| Item { kind, path: Some(path.into()), key: None, bytes };
                    vec![
                        folder(Kind::Settings, r"C:\Users\user\AppData\Roaming\Adobe\After Effects\99.0", 48_000_000),
                        Item { kind: Kind::Settings, path: None, key: Some(r"Software\Adobe\After Effects\99.0".into()), bytes: 0 },
                        folder(Kind::Settings, r"C:\Users\Public\Documents\Adobe\After Effects 2099", 1_200_000),
                        folder(Kind::UserFiles, r"C:\Users\user\Documents\Adobe\After Effects 2099", 310_000_000),
                        folder(Kind::Shared, r"C:\Users\user\AppData\Roaming\Adobe\Common", 0),
                    ]
                },
                title: card.title.clone(),
            };
            app.confirm_manual_uninstall(card.clone(), card, false, plan);
        }
        // Вопрос о запуске скачанного установщика (выдуманный файл, ничего не запускается):
        // обычный случай и случай с недействительной подписью
        "launch-ready" | "launch-risky" => {
            use eh_client::install::installer::LaunchRequest;
            use eh_client::platform::signature::SignatureState;
            let risky = name == "launch-risky";
            let request = LaunchRequest {
                display_name: "AE_2099_Setup.exe".into(),
                title: "Adobe After Effects 2099".into(),
                signature: if risky { SignatureState::Invalid } else { SignatureState::Trusted },
                size: 3_400_000_000,
                build: Some("RePack by Layout".into()),
                verified: true,
                ..Default::default()
            };
            let (title, text, ok, cancel) = crate::app::detail::launch_dialog(&request);
            app.ask(&title, &text, &ok, &cancel, "", |_, _| {});
        }
        // Отчёт ручного удаления с частичной неудачей (выдуманный, только вёрстка)
        "manual-report" => app.show_manual_report(eh_client::install::manual_uninstall::Report {
            removed: vec![
                eh_client::tf!("Папка {}", "Folder {}", r"C:\Program Files (x86)\Layout Check\Layout Check Tool 2.4"),
                eh_client::tf!("Ярлык {}", "Shortcut {}", r"C:\Users\Public\Desktop\Layout Check Tool.lnk"),
            ],
            failed: vec![eh_client::tf!(
                "Ярлык {}: файлы заняты другой программой",
                "Shortcut {}: the files are in use by another program",
                r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Layout Check\Layout Check Tool.lnk"
            )],
            skipped: vec![],
            kept: vec![r"C:\Users\user\AppData\Roaming\Layout Check Tool 2.4".into()],
            reboot: true,
            still_detected: false,
        }),
        other => {
            if let Some(id) = other.strip_prefix("detail:") {
                app.open_resource(id);
            }
        }
    }
}
