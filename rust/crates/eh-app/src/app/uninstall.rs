//! Удаление установленной версии — одна точка входа для страницы программы и быстрых
//! действий карточки. Порядок всегда один: найти способ (план строится в фоне — он читает
//! реестр), спросить пользователя с перечнем того, что будет удалено, и только после
//! «Удалить» отдать задачу менеджеру. Удалённой версия станет, когда это подтвердит
//! повторная проверка (см. `eh_client::install::uninstaller`).
//!
//! Нет деинсталлятора или он не справился — предлагается ручное удаление: отдельное
//! предупреждение, перечень пунктов с галочками и отчёт о том, что удалено, что нет и
//! что оставлено (`eh_client::install::manual_uninstall`). Резервных копий нет.

use std::rc::Rc;

use eh_client::install::manual_uninstall::{self, ManualPlan, Report, Selection};
use eh_client::install::uninstaller::{self, Method, UninstallPlan};
use eh_client::model::Resource;

use super::{post, App};
use crate::strings::is_russian;

fn t(ru: &str, en: &str) -> String {
    if is_russian() {
        ru.to_string()
    } else {
        en.to_string()
    }
}

impl App {
    /// Быстрое действие с карточки каталога. Ничего не начинает без нажатия и подтверждения:
    /// одна версия — сразу те же окна, что на странице программы; несколько — меню версий.
    pub fn card_quick(self: &Rc<Self>, id: &str, action: &str, x: f32, top: f32, below: f32) {
        let Some(card) = self.resources.borrow().as_ref().and_then(|all| all.iter().find(|r| r.id == id).cloned()) else { return };
        if self.card_busy(&card) {
            return;
        }
        let packages: Vec<_> = card.install_packages().into_iter().filter(|p| !p.files.is_empty()).collect();
        let labels = eh_client::card_versions::package_labels(&card);
        let all = card.install_packages();
        let label_of = |p: &eh_client::model::ResourcePackage| all.iter().position(|x| x.id == p.id).map(|i| labels[i].clone()).unwrap_or_default();
        let candidates: Vec<_> = match action {
            "install" => packages.iter().filter(|p| !self.is_installed(&card, p)).cloned().collect(),
            _ => packages.iter().filter(|p| self.is_installed(&card, p)).cloned().collect(),
        };
        let candidates = if candidates.is_empty() && action == "install" { packages.clone() } else { candidates };
        let run = move |app: &Rc<App>, card: eh_client::model::Resource, variant: eh_client::model::Resource, action: &str| {
            if action == "uninstall" {
                app.request_uninstall(card, variant);
            } else {
                app.request_install(card, variant);
            }
        };
        match candidates.len() {
            0 => {}
            1 => {
                let v = card.for_package(&candidates[0]);
                run(self, card, v, action);
            }
            _ => {
                let header = match action {
                    "install" => t("Какую версию установить?", "Which version to install?"),
                    "reinstall" => t("Какую версию переустановить?", "Which version to reinstall?"),
                    _ => t("Какую версию удалить?", "Which version to uninstall?"),
                };
                let icon = match action {
                    "install" => "\u{E896}",
                    "reinstall" => "\u{E72C}",
                    _ => "\u{E74D}",
                };
                let items: Vec<crate::MenuItem> = candidates
                    .iter()
                    .map(|p| {
                        let text = label_of(p);
                        // «2024 — RePack by X · установщик»: версия и сборка, хвост — подсказкой
                        let (main, hint) = match text.split_once(" · ") {
                            Some((a, b)) => (a.to_string(), b.to_string()),
                            None => (text, String::new()),
                        };
                        crate::MenuItem { id: p.id.clone().into(), icon: icon.into(), text: main.into(), hint: hint.into(), accent: false }
                    })
                    .collect();
                let action = action.to_string();
                let title = card.title.clone();
                self.show_menu_at(&header, &title, items, x, top, below, move |app, chosen| {
                    let Some(p) = card.install_packages().into_iter().find(|p| p.id == chosen) else { return };
                    let v = card.for_package(&p);
                    run(app, card.clone(), v, &action);
                });
            }
        }
    }

    /// Идёт ли что-то по карточке (любая её версия): установка, скачивание, удаление.
    pub fn card_busy(&self, card: &Resource) -> bool {
        self.installs.find(&card.id).is_some_and(|j| j.running)
            || card.install_packages().iter().any(|p| self.installs.find(&card.for_package(p).id).is_some_and(|j| j.running))
    }

    /// «Удалить»: план → подтверждение → задача. `variant` — версия карточки (for_package).
    pub fn request_uninstall(self: &Rc<Self>, card: Resource, variant: Resource) {
        if self.card_busy(&card) {
            self.toast(&t("Дождитесь окончания текущей операции с этой программой.", "Wait for the current operation on this program to finish."), false);
            return;
        }
        let several = card.install_packages().len() > 1;
        let ctx = self.installs.context().clone();
        self.rt.spawn_blocking(move || {
            (ctx.invalidate)();
            let plan = uninstaller::plan(&ctx, &variant, several);
            // Штатного способа нет — можно ли удалить вручную (для окна «недоступно»)
            let manual = if plan.available() {
                None
            } else {
                manual_uninstall::plan_for(&ctx, &variant, several)
                    .map_err(|why| eh_shared::diagnostics::info("uninstall.manual", &format!("{}: manual removal is not offered: {why}", variant.title)))
                    .ok()
            };
            post(move |app| app.uninstall_planned(card, variant, several, plan, manual));
        });
    }

    fn uninstall_planned(self: &Rc<Self>, card: Resource, variant: Resource, several: bool, plan: UninstallPlan, manual: Option<ManualPlan>) {
        if let (false, Some(mp)) = (plan.available(), manual) {
            let reason = unavailable_reason(&plan);
            self.ask_with_icon(
                "blocked",
                &t("Стандартный деинсталлятор не найден", "The standard uninstaller was not found"),
                &format!(
                    "{reason}\n\n{}",
                    t(
                        "Editor Helper может удалить программу вручную: сначала покажет, что именно удалит.",
                        "Editor Helper can remove the program manually: it will first show exactly what it will remove."
                    )
                ),
                &t("Удалить вручную…", "Remove manually…"),
                &t("Закрыть", "Close"),
                &t("Параметры Windows", "Windows Settings"),
                move |app, answer| match answer {
                    "ok" => app.confirm_manual_uninstall(card, variant, several, mp),
                    "extra" => {
                        eh_client::platform::process::shell_open("ms-settings:appsfeatures");
                    }
                    _ => {}
                },
            );
            return;
        }
        if !plan.available() {
            let folder = match &plan.method {
                Method::Unavailable { folder, .. } => folder.clone().filter(|f| f.is_dir()),
                _ => None,
            };
            let extra = if folder.is_some() { t("Открыть папку", "Open folder") } else { String::new() };
            self.ask_with_icon(
                "blocked",
                &t("Автоматическое удаление недоступно", "Automatic removal is not available"),
                &unavailable_reason(&plan),
                &t("Открыть параметры Windows", "Open Windows Settings"),
                &t("Закрыть", "Close"),
                &extra,
                move |_, answer| match answer {
                    "ok" => {
                        eh_client::platform::process::shell_open("ms-settings:appsfeatures");
                    }
                    "extra" => {
                        if let Some(f) = &folder {
                            eh_client::platform::process::shell_open(&f.display().to_string());
                        }
                    }
                    _ => {}
                },
            );
            return;
        }
        let name = match variant.package.as_ref().and_then(|p| p.version.clone()).filter(|v| !v.trim().is_empty() && !card.title.contains(v.as_str())) {
            Some(v) if several => format!("{} {v}", card.title),
            _ => card.title.clone(),
        };
        self.ask_with_icon(
            "remove",
            &if is_russian() { format!("Удалить «{name}»?") } else { format!("Uninstall “{name}”?") },
            &plan.describe(),
            &t("Удалить", "Uninstall"),
            &t("Отмена", "Cancel"),
            "",
            move |app, answer| {
                if answer != "ok" {
                    return;
                }
                // Пока окно было открыто, могла начаться другая операция
                if app.card_busy(&card) {
                    app.toast(&t("Дождитесь окончания текущей операции с этой программой.", "Wait for the current operation on this program to finish."), false);
                    return;
                }
                // Деинсталлятор программы может не справиться — тогда предложим ручное удаление
                if matches!(plan.method, Method::Windows { .. }) {
                    app.uninstall_targets.borrow_mut().insert(variant.id.clone(), (card.clone(), variant.clone(), several));
                }
                app.installs.start_uninstall(variant, several, plan);
                app.render_detail();
                app.refresh_card_labels();
            },
        );
    }

    /// Деинсталлятор закрылся, а программа осталась (или он не запустился): предложить
    /// ручное удаление, если оно для этой программы возможно.
    pub(super) fn offer_manual_uninstall(self: &Rc<Self>, card: Resource, variant: Resource, several: bool, reason: String) {
        let ctx = self.installs.context().clone();
        self.rt.spawn_blocking(move || {
            (ctx.invalidate)();
            let manual = manual_uninstall::plan_for(&ctx, &variant, several);
            post(move |app| match manual {
                Ok(mp) => app.ask_with_icon(
                    "blocked",
                    &t("Деинсталлятор не справился", "The uninstaller did not finish the job"),
                    &format!(
                        "{reason}\n\n{}",
                        if is_russian() {
                            format!("Можно удалить «{}» вручную: Editor Helper сначала покажет, что именно удалит.", card.title)
                        } else {
                            format!("You can remove “{}” manually: Editor Helper will first show exactly what it will remove.", card.title)
                        }
                    ),
                    &t("Удалить вручную…", "Remove manually…"),
                    &t("Не нужно", "Not now"),
                    "",
                    move |app, answer| {
                        if answer == "ok" {
                            app.confirm_manual_uninstall(card, variant, several, mp);
                        }
                    },
                ),
                Err(why) => eh_shared::diagnostics::info("uninstall.manual", &format!("{}: manual removal is not offered: {why}", variant.title)),
            });
        });
    }

    /// Предупреждение и перечень: что удалится (галочки можно снять), что останется.
    /// Пользовательские файлы внутри папки программы по умолчанию не отмечены.
    pub(crate) fn confirm_manual_uninstall(self: &Rc<Self>, card: Resource, variant: Resource, several: bool, mp: ManualPlan) {
        #[derive(Clone, Copy)]
        enum Part {
            Folder,
            Registry,
            Shortcuts,
            UserContent,
            Settings,
            UserFiles,
        }
        let mut parts = vec![];
        let mut items = vec![];
        let mut item = |part: Part, text: String, hint: String, checked: bool| {
            parts.push(part);
            items.push(crate::ConfirmItem { text: text.into(), hint: hint.into(), checked });
        };
        if let Some(f) = &mp.folder {
            let files = if is_russian() { format!("файлов: {}", f.files) } else { format!("{} files", f.files) };
            item(Part::Folder, t("Папка программы", "Program folder"), format!("{}\n{files}, {}", f.path.display(), eh_client::format::file_size(f.bytes as i64)), true);
        }
        // Запись и собственные ключи программы — одним пунктом «записи реестра»
        let mut keys: Vec<String> = mp.entry.iter().map(|e| e.display()).collect();
        if mp.folder.is_some() {
            keys.extend(mp.product_keys.iter().map(|k| k.display()));
        }
        if !keys.is_empty() {
            let text = if mp.entry.is_some() && keys.len() == 1 {
                t("Запись в «Установленных приложениях»", "Entry in “Installed apps”")
            } else if is_russian() {
                format!("Записи реестра программы ({})", keys.len())
            } else {
                format!("The program's registry keys ({})", keys.len())
            };
            item(Part::Registry, text, keys.join("\n"), true);
        }
        if !mp.shortcuts.is_empty() {
            // У ярлыков обычно одно имя — различаются местом: «… — рабочий стол», «… — меню «Пуск»»
            use eh_client::platform::known_folders as kf;
            let desktops: Vec<std::path::PathBuf> = [kf::desktop(), kf::public_desktop()].into_iter().flatten().collect();
            let names: Vec<String> = mp
                .shortcuts
                .iter()
                .map(|s| {
                    let name = s.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let on_desktop = desktops.iter().any(|d| s.starts_with(d)) || s.parent().is_some_and(|p| p.ends_with("Desktop"));
                    let place = if on_desktop { t("рабочий стол", "desktop") } else { t("меню «Пуск»", "Start menu") };
                    format!("{name} — {place}")
                })
                .collect();
            let text = if is_russian() { format!("Ярлыки ({})", names.len()) } else { format!("Shortcuts ({})", names.len()) };
            item(Part::Shortcuts, text, names.join("\n"), true);
        }
        if let (Some(f), false) = (&mp.folder, mp.user_content.is_empty()) {
            let rel: Vec<String> = mp.user_content.iter().map(|p| p.strip_prefix(&f.path).unwrap_or(p).display().to_string()).collect();
            let mut hint = rel.iter().take(4).cloned().collect::<Vec<_>>().join("\n");
            if rel.len() > 4 {
                hint += &if is_russian() { format!("\nи ещё {}", rel.len() - 4) } else { format!("\nand {} more", rel.len() - 4) };
            }
            item(
                Part::UserContent,
                t("Удалить и плагины, скрипты, пресеты и проекты в папке программы", "Also remove plugins, scripts, presets and projects in the program folder"),
                hint,
                false,
            );
        }
        // Полное удаление: данные версии вне папки программы — отдельными галочками, по
        // умолчанию выключены; общее с другими версиями только перечисляется
        {
            use eh_client::install::related_data::Kind;
            let list = |kind: Kind| -> (Vec<String>, u64) {
                let found: Vec<_> = mp.related.iter().filter(|i| i.kind == kind).collect();
                (found.iter().map(|i| i.display()).collect(), found.iter().map(|i| i.bytes).sum())
            };
            let hint = |paths: &[String], bytes: u64| {
                let mut hint = paths.iter().take(5).cloned().collect::<Vec<_>>().join("\n");
                if paths.len() > 5 {
                    hint += &if is_russian() { format!("\nи ещё {}", paths.len() - 5) } else { format!("\nand {} more", paths.len() - 5) };
                }
                if bytes > 0 {
                    hint += &format!("\n{}", eh_client::format::file_size(bytes as i64));
                }
                hint
            };
            let (settings, bytes) = list(Kind::Settings);
            if !settings.is_empty() {
                item(Part::Settings, t("Полное удаление: настройки и кэш этой версии", "Full removal: this version's settings and cache"), hint(&settings, bytes), false);
            }
            let (files, bytes) = list(Kind::UserFiles);
            if !files.is_empty() {
                item(Part::UserFiles, t("Полное удаление: пресеты и файлы пользователя этой версии", "Full removal: this version's presets and user files"), hint(&files, bytes), false);
            }
        }
        let shared: Vec<String> = mp.related.iter().filter(|i| i.kind == eh_client::install::related_data::Kind::Shared).map(|i| i.display()).collect();
        // Текст предупреждения согласован с владельцем: не сокращать и не смягчать
        let mut message = t(
            "Стандартный деинсталлятор не найден. Editor Helper может попытаться удалить файлы программы вручную. Перед продолжением рекомендуем сохранить важные проекты, плагины, пресеты и настройки. Некоторые пользовательские данные могут быть затронуты, а полное удаление не гарантируется.",
            "The standard uninstaller was not found. Editor Helper can try to remove the program's files manually. Before you continue, we recommend saving important projects, plugins, presets and settings. Some user data may be affected, and complete removal is not guaranteed.",
        );
        message += &t(
            "\n\nОтмеченное удаляется сразу, без резервной копии. Службы, драйверы и общие библиотеки остаются.",
            "\n\nEverything checked is deleted right away, without a backup. Services, drivers and shared libraries stay.",
        );
        if let Some(note) = &mp.folder_note {
            message += "\n\n";
            message += note;
        }
        // что остаётся в любом случае: общее с другими версиями и программами
        let stays: Vec<String> =
            shared.into_iter().chain(mp.kept.iter().filter(|k| !mp.related.iter().any(|i| i.path.as_deref() == Some(k.as_path()))).map(|k| k.display().to_string())).collect();
        if !stays.is_empty() {
            message += "\n\n";
            message += &t("Общие данные остаются на месте:", "Shared data stays in place:");
            // Не больше двух строк: окно должно помещаться и в самом маленьком окне приложения
            for k in stays.iter().take(2) {
                message += &format!("\n• {k}");
            }
            if stays.len() > 2 {
                message += &if is_russian() { format!("\n• и ещё {}", stays.len() - 2) } else { format!("\n• and {} more", stays.len() - 2) };
            }
        }
        let title = if is_russian() { format!("Удалить «{}» вручную?", card.title) } else { format!("Remove “{}” manually?", card.title) };
        let folder = mp.folder.as_ref().map(|f| f.path.clone());
        let extra = if folder.is_some() { t("Открыть папку", "Open folder") } else { String::new() };
        self.ask_items("remove", &title, &message, &t("Удалить", "Remove"), &t("Отмена", "Cancel"), &extra, items, move |app, answer, checked| {
            if answer == "extra" {
                // Посмотреть файлы в Проводнике и вернуться к тому же перечню
                if let Some(f) = &folder {
                    eh_client::platform::process::shell_open(&f.display().to_string());
                }
                app.confirm_manual_uninstall(card, variant, several, mp);
                return;
            }
            if answer != "ok" {
                return;
            }
            let on = |want: fn(&Part) -> bool| parts.iter().zip(&checked).any(|(p, c)| *c && want(p));
            let sel = Selection {
                folder: on(|p| matches!(p, Part::Folder)),
                registry: on(|p| matches!(p, Part::Registry)),
                shortcuts: on(|p| matches!(p, Part::Shortcuts)),
                user_content: on(|p| matches!(p, Part::UserContent)),
                settings: on(|p| matches!(p, Part::Settings)),
                user_files: on(|p| matches!(p, Part::UserFiles)),
            };
            let Some(job) = mp.job(sel) else {
                app.toast(&t("Ничего не отмечено — удалять нечего.", "Nothing is checked, nothing to remove."), false);
                return;
            };
            if app.card_busy(&card) {
                app.toast(&t("Дождитесь окончания текущей операции с этой программой.", "Wait for the current operation on this program to finish."), false);
                return;
            }
            eh_shared::diagnostics::info(
                "uninstall.manual",
                &format!(
                    "{}: started (folder {}, registry {}, program keys {}, shortcuts {}, kept inside {})",
                    variant.title,
                    job.folder.is_some(),
                    job.registry,
                    job.product_keys.len(),
                    job.shortcuts.len(),
                    job.keep_inside.len()
                ),
            );
            app.installs.start_manual_uninstall(variant, several, job, Box::new(|report| post(move |app| app.show_manual_report(report))));
            app.render_detail();
            app.refresh_card_labels();
        });
    }

    /// Честный итог: удалено, не удалось, не тронуто, оставлено.
    pub(crate) fn show_manual_report(self: &Rc<Self>, report: Report) {
        let title = if report.ok() { t("Ручное удаление завершено", "Manual removal finished") } else { t("Удалено не всё", "Not everything was removed") };
        self.ask_with_icon(if report.ok() { "remove" } else { "blocked" }, &title, &report.text(), &t("Готово", "Done"), "", "", |_, _| {});
    }
}

/// Заголовок окна уже говорит «недоступно» — в тексте только причина и что делать.
fn unavailable_reason(plan: &UninstallPlan) -> String {
    let d = plan.describe();
    ["Автоматическое удаление недоступно: ", "Automatic removal is not available: "]
        .iter()
        .find_map(|p| d.strip_prefix(p))
        .map(capitalize)
        .unwrap_or(d)
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}
