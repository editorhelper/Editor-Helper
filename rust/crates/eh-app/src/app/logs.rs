//! UI получает снимки памяти. Экспорт/папка/clipboard выполняются вне UI-потока.
use super::{post, App};
use crate::strings::t;
use crate::LogRow;
use eh_shared::diagnostics::{self, Entry, Level};
use slint::{ModelRc, VecModel};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

pub struct ConsoleState {
    pub timer: slint::Timer,
    pub seen: Cell<u64>,
    pub cleared: Cell<u64>,
    pub health: RefCell<(u64, Option<String>)>,
    pub busy: Cell<bool>,
    pub generation: Cell<u64>,
    pub rows: Rc<VecModel<LogRow>>,
    pub ids: RefCell<Vec<u64>>,
}
impl Default for ConsoleState {
    fn default() -> Self {
        Self {
            timer: slint::Timer::default(),
            seen: Cell::new(u64::MAX),
            cleared: Cell::new(0),
            health: RefCell::new((0, None)),
            busy: Cell::new(false),
            generation: Cell::new(0),
            rows: Rc::new(VecModel::default()),
            ids: RefCell::new(Vec::new()),
        }
    }
}
pub fn install(app: &Rc<App>) {
    app.ui().set_logs_rows(ModelRc::from(app.console.rows.clone()));
    let weak = Rc::downgrade(app);
    app.console.timer.start(slint::TimerMode::Repeated, Duration::from_millis(200), move || {
        if let Some(app) = weak.upgrade() {
            if app.ui().get_logs_open() {
                refresh(&app, false);
            }
        }
    });
}
pub fn refresh(app: &Rc<App>, force: bool) {
    let Some(logger) = diagnostics::global().cloned() else { return };
    if force {
        app.console.generation.set(app.console.generation.get().wrapping_add(1));
    }
    let (seq, dropped, disk_error) = logger.revision();
    if !force && seq == app.console.seen.get() && *app.console.health.borrow() == (dropped, disk_error.clone()) {
        return;
    }
    if app.console.busy.replace(true) {
        return;
    }
    let generation = app.console.generation.get();
    let query = app.ui().get_logs_query().to_lowercase();
    let flags = [app.ui().get_logs_debug(), app.ui().get_logs_info(), app.ui().get_logs_warn(), app.ui().get_logs_error()];
    let cleared = app.console.cleared.get();
    app.rt.spawn(async move {
        let result = tokio::task::spawn_blocking(move || {
            let (seq, entries, dropped, error) = logger.snapshot();
            let entries: Vec<Entry> = entries
                .into_iter()
                .filter(|e| e.id > cleared)
                .filter(|e| {
                    flags[match e.level {
                        Level::Debug => 0,
                        Level::Info => 1,
                        Level::Warn => 2,
                        Level::Error => 3,
                    }]
                })
                .filter(|e| query.is_empty() || e.line().to_lowercase().contains(&query))
                .collect();
            (seq, entries, dropped, error)
        })
        .await;
        post(move |app| {
            app.console.busy.set(false);
            if generation != app.console.generation.get() {
                refresh(app, true);
                return;
            }
            let Ok((seq, entries, dropped, error)) = result else { return };
            let ids: Vec<u64> = entries.iter().map(|e| e.id).collect();
            let to_row = |e: Entry| LogRow {
                time: e.time.get(11..23).unwrap_or(&e.time).into(),
                level: e.level.label().into(),
                component: e.component.into(),
                message: e.message.into(),
            };
            let mut old = app.console.ids.borrow_mut();
            let offset = ids.first().and_then(|id| old.iter().position(|v| v == id));
            let overlap = offset.map(|n| old.len() - n).unwrap_or(0);
            if offset.is_some_and(|n| n <= 128 && overlap <= ids.len() && old[n..] == ids[..overlap]) {
                for _ in 0..offset.unwrap() {
                    app.console.rows.remove(0);
                }
                app.console.rows.extend(entries.into_iter().skip(overlap).map(to_row));
            } else if *old != ids {
                app.console.rows.set_vec(entries.into_iter().map(to_row).collect::<Vec<_>>());
            }
            let count = ids.len();
            *old = ids;
            app.console.seen.set(seq);
            *app.console.health.borrow_mut() = (dropped, error.clone());
            let status = match error {
                Some(e) => format!("{}: {e}", t("Ошибка записи на диск", "Disk write error")),
                None if dropped > 0 => {
                    format!("{}: {count} / 2000 · {}: {dropped}", t("Строк", "Lines"), t("Пропуски при перегрузке", "Dropped under load"))
                }
                None => format!(
                    "{}: {count} / 2000 · UTC · {}",
                    t("Строк", "Lines"),
                    t("Выделите текст или скопируйте отфильтрованные логи", "Select text or copy the filtered logs")
                ),
            };
            app.ui().set_logs_status(status.into());
            app.ui().set_logs_revision(app.ui().get_logs_revision().wrapping_add(1));
        });
    });
}
pub fn toggle(app: &Rc<App>) {
    let ui = app.ui();
    ui.set_logs_open(!ui.get_logs_open());
    if ui.get_logs_open() {
        refresh(app, true);
    }
}
pub fn action(app: &Rc<App>, action: &str) {
    let Some(logger) = diagnostics::global().cloned() else { return };
    match action {
        "clear" => {
            app.console.cleared.set(logger.revision().0);
            refresh(app, true);
        }
        "copy" => {
            let ui = app.ui();
            let query = ui.get_logs_query().to_lowercase();
            let flags = [ui.get_logs_debug(), ui.get_logs_info(), ui.get_logs_warn(), ui.get_logs_error()];
            let cleared = app.console.cleared.get();
            let hwnd = app.hwnd.get();
            app.rt.spawn(async move {
                let ok = tokio::task::spawn_blocking(move || {
                    let text = logger
                        .snapshot()
                        .1
                        .into_iter()
                        .filter(|e| e.id > cleared)
                        .filter(|e| {
                            flags[match e.level {
                                Level::Debug => 0,
                                Level::Info => 1,
                                Level::Warn => 2,
                                Level::Error => 3,
                            }]
                        })
                        .filter(|e| query.is_empty() || e.line().to_lowercase().contains(&query))
                        .map(|e| e.line())
                        .collect::<Vec<_>>()
                        .join("\r\n");
                    crate::platform::try_copy_text(&text, hwnd)
                })
                .await
                .unwrap_or(false);
                post(move |app| {
                    app.toast(
                        &if ok {
                            t("Логи скопированы", "Logs copied")
                        } else {
                            t("Буфер обмена недоступен", "The clipboard is unavailable")
                        },
                        !ok,
                    )
                });
            });
        }
        "folder" => {
            let path = logger.root().to_path_buf();
            app.rt.spawn_blocking(move || {
                let ok = std::fs::create_dir_all(&path).is_ok() && eh_client::platform::process::shell_open(&path.display().to_string());
                if !ok {
                    post(|app| app.toast(&t("Не удалось открыть папку логов", "Could not open the logs folder"), true));
                }
            });
        }
        "export" => {
            #[cfg(feature = "ui-script")]
            if let Some(path) = std::env::var_os("EH_LOG_EXPORT_FILE").map(std::path::PathBuf::from) {
                export_to(app, logger, path);
                return;
            }
            app.rt.spawn(async move {
                let file = rfd::AsyncFileDialog::new()
                    .set_title(t("Экспорт логов Editor Helper", "Export Editor Helper logs"))
                    .set_file_name("EditorHelper-diagnostics.log")
                    .add_filter("Logs", &["log", "txt"])
                    .save_file()
                    .await;
                let Some(file) = file else { return };
                let path = file.path().to_path_buf();
                post(move |app| export_to(app, logger, path));
            });
        }
        _ => {}
    }
}

fn export_to(app: &Rc<App>, logger: std::sync::Arc<diagnostics::Logger>, path: std::path::PathBuf) {
    app.rt.spawn(async move {
        let result = tokio::task::spawn_blocking(move || logger.export(&path)).await;
        post(move |app| match result {
            Ok(Ok(())) => app.toast(&t("Логи экспортированы", "Logs exported"), false),
            other => {
                diagnostics::warn("logs", &format!("Ошибка экспорта: {other:?}"));
                app.toast(&t("Не удалось экспортировать логи", "Could not export the logs"), true);
            }
        });
    });
}
