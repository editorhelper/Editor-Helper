//! Раздел «Установлено»: какие версии ресурсов каталога стоят на этом компьютере.
//! Проверка идёт в фоне по тем же правилам, что и метки «Установлено» на карточках
//! (признаки из админки, запомненное после установки, «Установленные приложения»), так
//! что сюда попадают и программы, поставленные вручную, если их надёжно узнаёт проверка.
//! Список обновляется после установки и удаления без перезапуска: новые строки
//! появляются, удалённые уходят анимацией.

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use slint::{Model, ModelRc, SharedString, VecModel};

use eh_client::card_versions;
use eh_client::install::detector::InstallState;
use eh_client::install::manager::{JobKind, JobSnapshot};
use eh_client::model::Resource;

use super::{post, App};
use crate::strings::{is_russian, lf};
use crate::{InstalledItem, Page};

fn t(ru: &str, en: &str) -> String {
    if is_russian() {
        ru.to_string()
    } else {
        en.to_string()
    }
}

/// Найденная установленная версия.
#[derive(Clone)]
pub struct Found {
    pub card: Resource,
    pub variant: Resource,
    pub index: usize,
    /// Поставлена через Editor Helper (есть запись в журнале установок)
    pub via_app: bool,
    /// Версия, которую сообщила сама программа
    pub detected_version: Option<String>,
}

#[derive(Default)]
pub struct InstalledState {
    pub found: Vec<Found>,
    pub model: Option<Rc<VecModel<InstalledItem>>>,
    pub serial: u64,
}

impl App {
    pub fn load_installed(self: &Rc<Self>) {
        let ui = self.ui();
        let model = Rc::new(VecModel::<InstalledItem>::default());
        {
            let mut st = self.installed.borrow_mut();
            st.found.clear();
            st.model = Some(model.clone());
        }
        ui.set_installed_query(SharedString::new());
        ui.set_installed_items(ModelRc::from(model));
        ui.set_installed_count(SharedString::new());
        ui.set_installed_empty_title(SharedString::new());
        ui.set_installed_empty_message(SharedString::new());
        ui.set_installed_loading(true);
        self.with_catalog(false, |app, resources| app.scan_installed(resources));
    }

    /// После установки или удаления (и по кнопке «Проверить снова»).
    pub fn refresh_installed(self: &Rc<Self>) {
        if self.page.get() != Page::Installed {
            return;
        }
        match self.resources.borrow().clone() {
            Some(r) => self.scan_installed(r),
            None => self.load_installed(),
        }
    }

    fn scan_installed(self: &Rc<Self>, resources: Arc<Vec<Resource>>) {
        let serial = {
            let mut st = self.installed.borrow_mut();
            st.serial += 1;
            st.serial
        };
        self.ui().set_installed_loading(self.installed.borrow().found.is_empty());
        let ctx = self.installs.context().clone();
        self.rt.spawn_blocking(move || {
            (ctx.invalidate)();
            let mut found = vec![];
            for card in resources.iter() {
                let packages = card.install_packages();
                let several = packages.len() > 1;
                for (index, p) in packages.iter().enumerate() {
                    let variant = card.for_package(p);
                    let result = ctx.detection.detect(&variant, several, ctx.system.as_ref());
                    if result.state == InstallState::Installed {
                        let via_app = ctx.ledger.get(&variant.id).is_some();
                        found.push(Found { card: card.clone(), variant, index, via_app, detected_version: result.version });
                    }
                }
            }
            found.sort_by_key(|f| (f.card.title.to_lowercase(), f.index));
            post(move |app| app.installed_scanned(serial, found));
        });
    }

    fn installed_scanned(self: &Rc<Self>, serial: u64, found: Vec<Found>) {
        if self.page.get() != Page::Installed || self.installed.borrow().serial != serial {
            return;
        }
        self.installed.borrow_mut().found = found;
        self.ui().set_installed_loading(false);
        self.sync_installed_rows(true);
    }

    pub fn installed_search(self: &Rc<Self>, _query: String) {
        // Поиск — полная пересборка: без ухода строк, только мягкое появление
        if let Some(model) = self.installed.borrow().model.clone() {
            model.set_vec(vec![]);
        }
        self.sync_installed_rows(false);
    }

    /// Привести строки к найденному: новые вставить на своё место, исчезнувшие — увести.
    fn sync_installed_rows(self: &Rc<Self>, animate_leave: bool) {
        let ui = self.ui();
        let query = ui.get_installed_query().trim().to_lowercase();
        let Some(model) = self.installed.borrow().model.clone() else { return };
        let found = self.installed.borrow().found.clone();
        let total = found.len();
        let visible: Vec<&Found> = found
            .iter()
            .filter(|f| query.is_empty() || f.card.title.to_lowercase().contains(&query) || eh_client::search::matches(&f.card, &query))
            .collect();
        let wanted: Vec<InstalledItem> = visible.iter().map(|f| self.installed_item(f)).collect();
        // Ушедшие строки
        let mut leaving = false;
        for i in 0..model.row_count() {
            let Some(mut row) = model.row_data(i) else { continue };
            if !row.leaving && !wanted.iter().any(|w| w.id == row.id) {
                if animate_leave {
                    row.leaving = true;
                    model.set_row_data(i, row);
                    leaving = true;
                } else {
                    model.remove(i);
                    return self.sync_installed_rows(animate_leave);
                }
            }
        }
        // Новые и изменившиеся — по порядку списка
        for (pos, item) in wanted.iter().enumerate() {
            let existing = (0..model.row_count()).find(|&i| model.row_data(i).is_some_and(|r| r.id == item.id && !r.leaving));
            match existing {
                Some(i) => {
                    if model.row_data(i).is_some_and(|r| r != *item) {
                        model.set_row_data(i, item.clone());
                    }
                }
                None => {
                    // Место: после строк, которые в новом списке идут раньше
                    let before: Vec<&SharedString> = wanted[..pos].iter().map(|w| &w.id).collect();
                    let mut at = 0;
                    for i in 0..model.row_count() {
                        if model.row_data(i).is_some_and(|r| before.contains(&&r.id) || r.leaving) {
                            at = i + 1;
                        }
                    }
                    model.insert(at.min(model.row_count()), item.clone());
                }
            }
        }
        if leaving {
            let weak = Rc::downgrade(self);
            slint::Timer::single_shot(Duration::from_millis(340), move || {
                if let Some(app) = weak.upgrade() {
                    if let Some(model) = app.installed.borrow().model.clone() {
                        let mut i = 0;
                        while i < model.row_count() {
                            if model.row_data(i).is_some_and(|r| r.leaving) {
                                model.remove(i);
                            } else {
                                i += 1;
                            }
                        }
                    }
                }
            });
        }
        ui.set_installed_count(
            if query.is_empty() { lf("Installed: {0}", &[&total]) } else { lf("Found: {0} of {1}", &[&visible.len(), &total]) }.into(),
        );
        if visible.is_empty() {
            if query.is_empty() {
                ui.set_installed_empty_title(t("Пока ничего не установлено", "Nothing installed yet").into());
                ui.set_installed_empty_message(
                    t(
                        "Здесь появятся программы, плагины и скрипты из каталога, которые стоят на этом компьютере",
                        "Programs, plugins and scripts from the catalog that are on this computer will appear here",
                    )
                    .into(),
                );
            } else {
                ui.set_installed_empty_title(t("Ничего не найдено", "Nothing found").into());
                ui.set_installed_empty_message(lf("Nothing matches “{0}”", &[&ui.get_installed_query().trim()]).into());
            }
        }
    }

    fn installed_item(self: &Rc<Self>, f: &Found) -> InstalledItem {
        let package = f.variant.package.as_ref();
        let version = package
            .and_then(|p| p.version.clone())
            .filter(|v| !v.trim().is_empty())
            .or_else(|| f.detected_version.clone().map(|v| v.split('+').next().unwrap_or_default().trim().to_string()))
            .filter(|v| !v.is_empty());
        let mut subtitle = match version {
            Some(v) => format!("{} {v}", t("Версия", "Version")),
            None => t("Версия не указана", "Version not specified"),
        };
        if let Some(b) = package.and_then(|p| p.build.as_ref()).filter(|b| b.kind != eh_shared::build_info::BuildKind::Unknown) {
            subtitle.push_str(&format!(" · {}", b.info().label()));
        }
        let app_name = card_versions::shown_application(&f.card);
        if !app_name.is_empty() && f.card.resource_type() != eh_client::model::ResourceType::Program {
            subtitle.push_str(&format!(" · {app_name}"));
        }
        let (cover, has_cover, _) = self.cover_for(&f.card.title, f.card.thumbnail.as_deref());
        let mut item = InstalledItem {
            id: f.variant.id.clone().into(),
            card_id: f.card.id.clone().into(),
            title: f.card.title.clone().into(),
            subtitle: subtitle.into(),
            kind: card_versions::type_name(f.card.resource_type()).into(),
            source: if f.via_app { t("Установлено через Editor Helper", "Installed with Editor Helper") } else { t("Найдено на компьютере", "Found on this computer") }
                .into(),
            cover,
            has_cover,
            ..Default::default()
        };
        if let Some(job) = self.installs.find(&f.variant.id) {
            apply_job(&mut item, &job);
        }
        item
    }

    /// Ход задачи — прямо в строке, без пересборки списка.
    pub fn installed_on_job(self: &Rc<Self>, snap: &JobSnapshot) {
        if self.page.get() != Page::Installed {
            return;
        }
        let Some(model) = self.installed.borrow().model.clone() else { return };
        for i in 0..model.row_count() {
            let Some(mut row) = model.row_data(i) else { continue };
            if row.id.as_str().eq_ignore_ascii_case(&snap.resource_id) && !row.leaving {
                let before = row.clone();
                apply_job(&mut row, snap);
                if row != before {
                    model.set_row_data(i, row);
                }
            }
        }
        if !snap.running && snap.outcome.is_some() {
            self.refresh_installed();
        }
    }

    pub fn installed_action(self: &Rc<Self>, id: &str, uninstall: bool) {
        let Some(f) = self.installed.borrow().found.iter().find(|f| f.variant.id.eq_ignore_ascii_case(id)).cloned() else { return };
        if uninstall {
            self.request_uninstall(f.card, f.variant);
        } else {
            self.request_install(f.card, f.variant);
        }
    }
}

fn apply_job(item: &mut InstalledItem, job: &JobSnapshot) {
    item.busy = job.running;
    item.error = SharedString::new();
    if job.running {
        item.status = if job.waiting_for_user {
            t("Ждём вашего решения в окне подтверждения", "Waiting for your decision in the confirmation window")
        } else {
            job.status.text.clone()
        }
        .into();
        item.indeterminate = job.status.percent.is_none();
        item.progress = (job.status.percent.unwrap_or(0.0) / 100.0) as f32;
    } else {
        item.status = SharedString::new();
        let ok = job.outcome.as_ref().is_some_and(|o| o.installed);
        let cancelled = job.status.stage == eh_client::install::installer::InstallStage::Cancelled;
        if !ok && !cancelled && matches!(job.kind, JobKind::Uninstall | JobKind::Package) {
            item.error = job.outcome.as_ref().map(|o| o.message.clone()).unwrap_or_default().into();
        }
    }
}
