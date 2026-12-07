//! Флажок «Установленные» в разделах каталога («Всё», «Скрипты», «Плагины», «Программы»):
//! показывает только карточки, у которых на этом компьютере стоит хоть одна версия.
//! Проверка идёт в фоне по тем же правилам, что и метки «Установлено» на карточках
//! (признаки из админки, запомненное после установки, «Установленные приложения»), так
//! что учитываются и программы, поставленные вручную. Карточка с несколькими
//! установленными версиями показывается один раз — версии перечислены в её метке.
//!
//! Флажок общий для всех разделов и живёт до закрытия приложения. Найденное хранится
//! в памяти: переключение флажка и разделов мгновенное, а свежая проверка идёт в фоне при
//! каждом показе раздела и после каждой установки или удаления.

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use eh_client::install::detector::InstallState;
use eh_client::install::manager::JobSnapshot;
use eh_client::model::Resource;

use super::{post, App};
use crate::Page;

#[derive(Default)]
pub struct InstalledFilter {
    /// Флажок включён
    pub only: bool,
    /// Id карточек, у которых стоит хоть одна версия; None — ещё не проверяли
    pub cards: Option<HashSet<String>>,
    pub serial: u64,
}

/// Разделы, где есть флажок.
pub fn filterable(page: Page) -> bool {
    matches!(page, Page::All | Page::Scripts | Page::Plugins | Page::Programs)
}

/// Карточки каталога, у которых стоит хоть одна версия (проверка в фоне, с диска и реестра).
fn scan(ctx: &eh_client::install::installer::InstallContext, resources: &[Resource]) -> HashSet<String> {
    (ctx.invalidate)();
    let mut found = HashSet::new();
    for card in resources {
        let packages = card.install_packages();
        let several = packages.len() > 1;
        let installed = packages.iter().any(|p| ctx.detection.detect(&card.for_package(p), several, ctx.system.as_ref()).state == InstallState::Installed);
        if installed {
            found.insert(card.id.clone());
        }
    }
    found
}

impl App {
    /// Фильтр действует на текущей странице.
    pub fn installed_filter_on(&self) -> bool {
        filterable(self.page.get()) && self.installed.borrow().only
    }

    /// Найденные установленные карточки (None — проверка ещё не закончилась).
    pub fn installed_cards(&self) -> Option<HashSet<String>> {
        self.installed.borrow().cards.clone()
    }

    pub fn set_installed_only(self: &Rc<Self>, on: bool) {
        if self.installed.borrow().only == on {
            return;
        }
        self.installed.borrow_mut().only = on;
        self.ui().set_catalog_installed_only(on);
        if !filterable(self.page.get()) {
            return;
        }
        // прежний результат показывается сразу, свежий придёт из фона
        if on {
            self.rescan_installed();
        }
        for s in self.sections.borrow_mut().iter_mut() {
            s.shown = 0;
        }
        self.apply_search(true);
    }

    /// Свежая проверка в фоне; результат сразу применяется к открытому разделу.
    pub fn rescan_installed(self: &Rc<Self>) {
        let Some(resources) = self.resources.borrow().clone() else { return };
        self.scan_installed(resources);
    }

    fn scan_installed(self: &Rc<Self>, resources: Arc<Vec<Resource>>) {
        let serial = {
            let mut st = self.installed.borrow_mut();
            st.serial += 1;
            st.serial
        };
        let ctx = self.installs.context().clone();
        self.rt.spawn_blocking(move || {
            let found = scan(&ctx, &resources);
            post(move |app| app.installed_scanned(serial, found));
        });
    }

    fn installed_scanned(self: &Rc<Self>, serial: u64, found: HashSet<String>) {
        let changed = {
            let mut st = self.installed.borrow_mut();
            if st.serial != serial {
                return;
            }
            let changed = st.cards.as_ref() != Some(&found);
            st.cards = Some(found);
            changed
        };
        #[cfg(feature = "ui-script")]
        crate::uiscript::trace(&format!("установленные: {} карточек", self.installed.borrow().cards.as_ref().map_or(0, |c| c.len())));
        // ушло из списка или появилось — раздел перестраивается; иначе ничего не мигает
        if self.installed_filter_on() && (changed || self.ui().get_catalog_checking()) {
            self.apply_search(false);
        }
    }

    /// Задача закончилась: установленное могло измениться.
    pub fn installed_on_job(self: &Rc<Self>, snap: &JobSnapshot) {
        if snap.running || snap.outcome.is_none() {
            return;
        }
        if self.installed.borrow().cards.is_some() || self.installed_filter_on() {
            self.rescan_installed();
        }
    }
}
