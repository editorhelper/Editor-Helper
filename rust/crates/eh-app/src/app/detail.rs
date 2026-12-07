//! Страница ресурса (перенос Views/ResourceDetailView.xaml.cs). Скачивание и установку
//! ведёт общий менеджер: страница только показывает состояние задачи, поэтому уход в
//! другой раздел задачу не прерывает, а возвращение показывает её ход.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use slint::ComponentHandle;
use slint::{ModelRc, SharedString, VecModel};

use eh_client::card_versions;
use eh_client::install::detector::InstallState;
use eh_client::install::installer::{CopyRequest, InstallStage, LaunchRequest};
use eh_client::install::manager::{JobKind, JobSnapshot};
use eh_client::model::{InstallationType, Resource, ResourceType};
use eh_client::platform::signature::SignatureState;
use eh_client::requirements::{self, Check, EditorInstall, Requirement};

use super::{download_folder, post, App};
use crate::strings::{is_russian, l};
use crate::{DetailData, DetailFact, LinkItem, VersionChoice};

/// Модели списков страницы программы, пережившие перерисовку.
#[derive(Default)]
pub struct DetailModels {
    facts: Kept<DetailFact>,
    tags: Kept<SharedString>,
    links: Kept<LinkItem>,
    others: Kept<VersionChoice>,
    versions: Kept<VersionChoice>,
}

type Kept<T> = RefCell<Option<(Vec<T>, ModelRc<T>)>>;

/// Та же модель, пока содержимое прежнее: страница перерисовывается на каждый шаг задачи,
/// и новая модель заново создавала бы элементы списка с анимацией появления (теги мигали).
fn stable<T: Clone + PartialEq + 'static>(slot: &Kept<T>, items: Vec<T>) -> ModelRc<T> {
    let mut slot = slot.borrow_mut();
    if let Some((old, model)) = slot.as_ref() {
        if *old == items {
            return model.clone();
        }
    }
    let model = ModelRc::new(VecModel::from(items.clone()));
    *slot = Some((items, model.clone()));
    model
}

fn t(ru: &str, en: &str) -> String {
    if is_russian() {
        ru.to_string()
    } else {
        en.to_string()
    }
}

pub struct DetailState {
    pub card: Resource,
    pub target: Resource,
    pub downloaded_path: Option<String>,
    pub message: String,
    pub error: bool,
    pub instructions_summary: String,
    pub instructions: String,
    pub instructions_open: bool,
    pub others: Vec<Resource>,
    pub cover_url: Option<String>,
    pub cover: Option<slint::Image>,
    /// Обложка в едином стиле — живая сцена из слоёв
    pub art: crate::CoverArt,
}

impl App {
    /// Открыть карточку; id может быть и версией программы (из уведомления о задаче).
    pub fn open_resource(self: &Rc<Self>, id: &str) {
        let Some(resources) = self.resources.borrow().clone() else { return };
        if let Some(r) = resources.iter().find(|r| r.id.eq_ignore_ascii_case(id)) {
            let preferred = r.version_of.as_ref().and(r.package.clone());
            self.show_detail(r.clone(), preferred.map(|p| p.id));
            return;
        }
        for r in resources.iter() {
            for p in r.install_packages() {
                if r.for_package(&p).id.eq_ignore_ascii_case(id) {
                    self.show_detail(r.clone(), Some(p.id.clone()));
                    return;
                }
            }
        }
    }

    /// Открытие страницы никогда не запускает скачивание или установку: это делают только
    /// кнопки страницы по явному нажатию.
    fn show_detail(self: &Rc<Self>, card: Resource, package_id: Option<String>) {
        let packages = card.install_packages();
        // Открыли во время установки одной из версий — сразу показываем её
        let running = packages.iter().find(|p| self.installs.find(&card.for_package(p).id).is_some_and(|j| j.running)).cloned();
        let chosen = package_id.and_then(|id| packages.iter().find(|p| p.id == id).cloned()).or(running).or_else(|| packages.first().cloned());
        let target = chosen.as_ref().map(|p| card.for_package(p)).unwrap_or_else(|| card.clone());
        let others: Vec<Resource> =
            self.resources.borrow().as_ref().map(|all| card_versions::other_versions(&card, all).into_iter().cloned().collect()).unwrap_or_default();
        let downloaded_path = self.downloads.file_path(&card.id);
        let cover_url = card.thumbnail.clone().filter(|t| !t.trim().is_empty());
        let (cover, has, art) = self.cover_for(&card.title, cover_url.as_deref());
        *self.detail.borrow_mut() = Some(DetailState {
            card,
            target,
            downloaded_path,
            message: String::new(),
            error: false,
            instructions_summary: String::new(),
            instructions: String::new(),
            instructions_open: false,
            others,
            cover_url,
            cover: has.then_some(cover),
            art,
        });
        self.close_menu();
        self.ui().set_detail_open(true);
        let id = self.detail.borrow().as_ref().map(|d| d.card.id.clone());
        if let Some(id) = id {
            self.prepare_art(&id);
        }
        self.render_detail();
    }

    pub fn close_detail(self: &Rc<Self>, rebuild: bool) {
        if self.detail.borrow_mut().take().is_none() {
            return;
        }
        self.ui().set_detail_open(false);
        // Возврат в список: метки «Скачано» и «Установлено» могли измениться
        if rebuild {
            self.refresh_card_labels();
        }
    }

    pub fn detail_is_for(&self, id: &str) -> bool {
        self.detail.borrow().as_ref().is_some_and(|d| d.target.id.eq_ignore_ascii_case(id))
    }

    pub fn detail_cover_loaded(self: &Rc<Self>, url: &str, image: &slint::Image) {
        let matches = self.detail.borrow().as_ref().is_some_and(|d| d.cover_url.as_deref().map(str::trim) == Some(url));
        if matches {
            if let Some(d) = self.detail.borrow_mut().as_mut() {
                d.cover = Some(image.clone());
            }
            self.render_detail();
        }
    }

    /// Нарисовалась сцена обложки этой программы (или не удалась — тогда картинка сервера).
    pub fn detail_art_loaded(self: &Rc<Self>, key: &str) {
        let generated = self.covers_generated.borrow().clone();
        let found = {
            let state = self.detail.borrow();
            state.as_ref().and_then(|d| {
                let url = d.cover_url.as_deref().map(str::trim)?;
                (super::cover_art::art_key(&d.card.title) == key && generated.contains(url)).then(|| url.to_string())
            })
        };
        let Some(url) = found else { return };
        let art = self.cover_art.borrow().get(key).cloned().flatten();
        if let Some(d) = self.detail.borrow_mut().as_mut() {
            match art {
                Some(a) => {
                    d.cover = Some(a.flat.clone());
                    d.art = a;
                }
                None => d.cover = self.covers.borrow().get(&url).cloned().flatten(),
            }
        }
        self.render_detail();
    }

    pub fn detail_on_job(self: &Rc<Self>, snap: &JobSnapshot) {
        let ours = self.detail_is_for(&snap.resource_id);
        if ours {
            if snap.kind == JobKind::Download && !snap.running {
                if let Some(path) = &snap.downloaded_path {
                    if let Some(d) = self.detail.borrow_mut().as_mut() {
                        d.downloaded_path = Some(path.clone());
                    }
                }
            }
            self.render_detail();
        }
    }

    // ------------------------------------------------------------------ отрисовка

    pub fn render_detail(self: &Rc<Self>) {
        let state = self.detail.borrow();
        let Some(d) = state.as_ref() else { return };
        let card = &d.card;
        let packages = card.install_packages();
        let is_package = d.target.package.as_ref().is_some_and(|p| !p.files.is_empty());
        let job = self.installs.find(&d.target.id);
        let running = job.as_ref().is_some_and(|j| j.running);
        let several = packages.len() > 1;
        let labels = card_versions::package_labels(card);

        let texts = card.shown();
        let mut data = DetailData {
            id: card.id.clone().into(),
            title: card.title.clone().into(),
            author: match texts.author.filter(|a| !a.trim().is_empty()) {
                Some(a) => format!("{} {a}", t("Автор:", "by")),
                None => match card_versions::shown_application(card) {
                    a if a.is_empty() => t("Программа", "Program").to_string(),
                    a => a,
                },
            }
            .into(),
            description: eh_client::format::plain_text(texts.description).into(),
            long_description: eh_client::format::plain_text(texts.long_description.unwrap_or_default()).into(),
            kind: card_versions::type_name(card.resource_type()).into(),
            application: card_versions::shown_application(card).into(),
            version: if several { Self::versions_caption(card) } else { card_versions::version_caption(card) }.into(),
            cover: d.cover.clone().unwrap_or_default(),
            has_cover: d.cover.is_some(),
            art: d.art.clone(),
            favorite: self.favorites.borrow().contains(&card.id),
            can_favorite: true,
            is_package,
            instructions: d.instructions.clone().into(),
            instructions_summary: d.instructions_summary.clone().into(),
            instructions_open: d.instructions_open,
            ..Default::default()
        };

        let none = "—".to_string();
        let value = |v: Option<String>| v.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| none.clone());
        // Имя и размер — у выбранной версии (файлы поста), иначе у карточки
        let files = d.target.package.as_ref().map(|p| p.files.as_slice()).unwrap_or_default();
        let (file_name, file_size) = match files {
            [] => (card.file_name.clone(), card.file_size),
            [one] => (Some(one.name.clone()), one.size_bytes),
            [first, rest @ ..] => (Some(format!("{} {} {}", first.name, t("и ещё", "and"), rest.len())), files.iter().map(|f| f.size_bytes).sum()),
        };
        let mut facts = vec![
            (l("File Name"), value(file_name)),
            (l("File Size"), eh_client::format::file_size(file_size)),
            (l("Category"), value(Some(texts.category.to_string()))),
        ];
        if !card.supported_versions.is_empty() {
            facts.push((l("Supported Versions"), card.supported_versions.join(", ")));
        }
        // Нужная программа выбранной версии: её наличие проверяется перед скачиванием
        if let Some(req) = requirements::requirement_for(&d.target, d.target.package.as_ref()) {
            let versions = if req.versions.is_any() { String::new() } else { format!(" {}", req.versions.text()) };
            facts.push((t("Нужна программа", "Requires"), format!("{}{versions}", req.title)));
        }
        facts.push((l("Installation"), describe_installation(card.installation_type)));
        // Сборка выбранной версии: «RePack by X», «Официальная версия», архитектура
        // Неизвестное происхождение здесь не пишем: это и так видно в окне перед запуском установщика
        if let Some(b) = d.target.package.as_ref().and_then(|p| p.build.as_ref()).filter(|b| b.kind != eh_shared::build_info::BuildKind::Unknown) {
            let info = b.info();
            let mut text = info.label();
            if let Some(arch) = &info.arch {
                text.push_str(&format!(" · {arch}"));
            }
            facts.push((t("Сборка", "Build"), text));
        }
        let date = |d| if is_russian() { eh_client::format::date_ru(d) } else { eh_client::format::date(d) };
        facts.push((l("Published"), date(card.published_at)));
        facts.push((l("Updated"), date(card.updated_at)));
        facts.push((l("License"), if card.is_free { l("Free") } else { l("Paid") }));
        facts.push((l("Checksum"), value(card.checksum.clone())));
        let models = &self.detail_models;
        data.facts = stable(&models.facts, facts.into_iter().map(|(label, value)| DetailFact { label: label.into(), value: value.into() }).collect());
        data.tags = stable(&models.tags, texts.tags.iter().map(|tag| SharedString::from(format!("#{tag}"))).collect());
        // ссылка на файл в хранилище — служебная: пользователю её не показываем
        let mut links: Vec<LinkItem> = card
            .links
            .iter()
            .filter(|x| eh_client::updates::is_safe_web_url(&x.url) && !eh_client::card_versions::is_storage_link(&x.url))
            .map(|x| LinkItem { title: x.shown_label().into(), url: x.url.clone().into() })
            .collect();
        // та же страница уже есть среди ссылок карточки — второй кнопки не нужно
        let same = |a: &str, b: &str| a.trim().trim_end_matches('/').eq_ignore_ascii_case(b.trim().trim_end_matches('/'));
        let listed = |u: &str| card.links.iter().any(|x| same(&x.url, u));
        if let Some(doc) = card.documentation_url.as_deref().filter(|u| eh_client::updates::is_safe_web_url(u) && !listed(u)) {
            links.push(LinkItem { title: t("Документация", "Documentation").into(), url: doc.into() });
        }
        data.links = stable(&models.links, links);
        let mut others: Vec<VersionChoice> = d
            .others
            .iter()
            .map(|o| VersionChoice {
                id: o.id.clone().into(),
                label: card_versions::version_label(o).into(),
                size: SharedString::new(),
                installed: false,
                selected: false,
            })
            .collect();
        if !others.is_empty() {
            others.insert(
                0,
                VersionChoice {
                    id: card.id.clone().into(),
                    label: card_versions::version_label(card).into(),
                    size: SharedString::new(),
                    installed: false,
                    selected: true,
                },
            );
        }
        data.others = stable(&models.others, others);
        data.versions = stable(&models.versions, if several {
            packages
                .iter()
                .enumerate()
                .map(|(i, p)| VersionChoice {
                    id: p.id.clone().into(),
                    label: labels[i].clone().into(),
                    size: SharedString::new(),
                    installed: self.is_installed(card, p),
                    selected: d.target.package.as_ref().is_some_and(|tp| tp.id == p.id),
                })
                .collect()
        } else {
            vec![]
        });

        data.cancel_label = l("Cancel").into();
        data.cancel_enabled = true;
        data.primary_visible = true;
        data.primary_enabled = true;
        if is_package {
            let package = d.target.package.as_ref().unwrap();
            let total: i64 = package.files.iter().map(|f| f.size_bytes).sum();
            data.size_text = if package.files.len() > 1 {
                format!(
                    "{} · {}",
                    eh_client::format::file_size(total),
                    if is_russian() {
                        crate::strings::plural_ru(package.files.len(), "файл", "файла", "файлов")
                    } else {
                        format!("{} files", package.files.len())
                    }
                )
            } else {
                eh_client::format::file_size(total)
            }
            .into();
        } else {
            data.size_text = format!("{} {}", t("Размер:", "Download size:"), eh_client::format::file_size(card.file_size)).into();
        }

        if running {
            let job = job.as_ref().unwrap();
            data.busy = true;
            data.primary_enabled = false;
            data.primary_label = match job.kind {
                _ if job.status.stage == InstallStage::Queued => t("В очереди…", "Queued…"),
                JobKind::Package => t("Установка…", "Installing…"),
                JobKind::Download => t("Скачивание…", "Downloading…"),
                JobKind::Uninstall => t("Удаление…", "Uninstalling…"),
            }
            .into();
            data.cancel_enabled = !job.cancel_requested;
            // Пока работает установщик (деинсталлятор) Windows, отмена лишь прекращает ожидание: подписываем честно
            data.cancel_label = if job.status.stage == InstallStage::Queued {
                t("Убрать из очереди", "Remove from queue")
            } else if job.status.stage == InstallStage::Waiting || job.kind == JobKind::Uninstall {
                t("Не ждать", "Stop waiting")
            } else {
                l("Cancel")
            }
            .into();
            data.message = if job.waiting_for_user {
                t("Ждём вашего решения в окне подтверждения", "Waiting for your decision in the confirmation window")
            } else {
                job.status.text.clone()
            }
            .into();
            data.status_detail = job.status.detail.clone().unwrap_or_default().into();
            data.indeterminate = job.status.percent.is_none();
            data.progress = (job.status.percent.unwrap_or(0.0) / 100.0) as f32;
            data.secondary_visible = false;
        } else if is_package {
            self.render_package_idle(d, &mut data, job.as_ref(), several, &labels);
        } else {
            // Обычный ресурс: «Скачать» и «Установить»
            let downloaded = d.downloaded_path.as_ref().is_some_and(|p| std::path::Path::new(p).exists());
            data.downloaded_path = d.downloaded_path.clone().unwrap_or_default().into();
            data.primary_label = if downloaded { l("Downloaded") } else { l("Download") }.into();
            data.primary_enabled = card.download_url.as_deref().is_some_and(|u| !u.trim().is_empty());
            data.secondary_label = l("Install").into();
            data.secondary_visible = downloaded || card.installation_type == InstallationType::Manual;
            if let Some(job) = job.as_ref().filter(|j| j.kind == JobKind::Download) {
                let ok = job.outcome.as_ref().is_some_and(|o| o.installed);
                data.message =
                    if ok { job.status.text.clone() } else { job.outcome.as_ref().map(|o| o.message.clone()).unwrap_or_else(|| job.status.text.clone()) }
                        .into();
                data.message_error = !ok && job.status.stage != InstallStage::Cancelled;
            }
            if !d.message.is_empty() {
                data.message = d.message.clone().into();
                data.message_error = d.error;
            }
        }
        drop(state);
        self.ui().set_detail(data);
    }

    fn render_package_idle(&self, d: &DetailState, data: &mut DetailData, job: Option<&JobSnapshot>, several: bool, labels: &[String]) {
        let ctx = self.installs.context();
        let detection = ctx.detection.detect(&d.target, several, ctx.system.as_ref());
        let downloaded_size = self.installs.downloaded_size(&d.target);
        data.delete_files_label = t("Удалить установщик", "Delete installer").into();
        if let Some(job) = job.filter(|j| j.kind == JobKind::Package && !j.outcome.as_ref().is_some_and(|o| o.installed)) {
            // Прошлая попытка не удалась: показываем причину; файлы на месте — установщик сразу
            data.message = job.outcome.as_ref().map(|o| o.message.clone()).unwrap_or_else(|| job.status.text.clone()).into();
            // Ручная установка и неподтверждённая — не ошибки, а честный итог
            data.message_error = !matches!(job.status.stage, InstallStage::Cancelled | InstallStage::Manual | InstallStage::Unconfirmed);
            if let Some(folder) = job.outcome.as_ref().and_then(|o| o.folder.as_ref()) {
                data.downloaded_path = folder.display().to_string().into();
            }
            data.primary_label = if self.installs.has_downloaded(&d.target) {
                t("Запустить установщик", "Run installer")
            } else {
                t("Повторить", "Retry")
            }
            .into();
            data.can_delete_files = downloaded_size > 0;
            return;
        }
        // Итог последнего удаления этой версии
        let removal = job.filter(|j| j.kind == JobKind::Uninstall && !j.running).map(|j| {
            let ok = j.outcome.as_ref().is_some_and(|o| o.installed);
            let text = if ok {
                t("Удалено с компьютера", "Removed from this computer")
            } else {
                j.outcome.as_ref().map(|o| o.message.clone()).unwrap_or_else(|| j.status.text.clone())
            };
            (text, !ok && j.status.stage != InstallStage::Cancelled)
        });
        if detection.state == InstallState::Installed {
            data.installed = true;
            data.can_uninstall = true;
            data.primary_label = t("Переустановить", "Reinstall").into();
            let index = d.card.install_packages().iter().position(|p| d.target.package.as_ref().is_some_and(|tp| tp.id == p.id));
            let label = if several { index.map(|i| labels[i].clone()) } else { None };
            let mut text = match label {
                Some(l) => format!("{} {l}", t("Установлена версия", "Installed version")),
                None => t("Установлено", "Installed"),
            };
            // «1.0.0+abc123» — служебный хвост сборки не нужен; номер, уже названный в подписи, не повторяем
            if let Some(v) = detection.version.as_deref().filter(|v| !v.is_empty() && !text.contains(v.split('+').next().unwrap_or(v).trim())) {
                text.push_str(&format!(" · {}", v.split('+').next().unwrap_or(v).trim()));
            }
            data.message = text.into();
            if let Some((m, error)) = removal.filter(|(_, e)| *e) {
                data.message = m.into();
                data.message_error = error;
            }
            // Программа стоит — скачанный установщик только занимает место
            let installs = self.installs.clone();
            let target = d.target.clone();
            self.rt.spawn_blocking(move || {
                let _ = installs.delete_files(&target);
            });
            return;
        }
        if self.installs.has_downloaded(&d.target) {
            data.primary_label = t("Запустить установщик", "Run installer").into();
            data.message = t("Файлы уже скачаны: установщик откроется сразу", "Files are already downloaded: the installer opens right away").into();
        } else if let Some((entry, version)) = ctx.detection.other_version(&d.target, several, ctx.system.as_ref()) {
            // Та же программа другой версии: установка из карточки её обновит или заменит
            data.primary_label = t("Обновить", "Update").into();
            let wanted = d.target.package.as_ref().and_then(|p| p.version.clone()).unwrap_or_default();
            // «(HandBrake 1.10.2)» рядом с «1.10.2» ничего не добавляет — название записи только если в нём нет версии
            let source = if entry.contains(&version) { String::new() } else { format!(" ({entry})") };
            data.message = format!(
                "{} {version}{source}. {} {wanted}.",
                t("На компьютере установлена версия", "Installed on this computer:"),
                t("В карточке —", "This card has")
            )
            .into();
        } else {
            data.primary_label = l("Install").into();
            let package = d.target.package.as_ref().unwrap();
            let names: Vec<&str> = package.files.iter().map(|f| f.name.as_str()).collect();
            let plan = eh_shared::package_plan::plan(&names, &package.mode, package.installer_path.as_deref());
            data.message = match plan.scenario {
                eh_shared::package_plan::PackageScenario::MultiVolume => format!(
                    "{} {}",
                    t("Многотомный архив:", "Multi-volume archive:"),
                    if is_russian() {
                        crate::strings::plural_ru(plan.archives[0].volumes.len(), "часть", "части", "частей")
                    } else {
                        format!("{} parts", plan.archives[0].volumes.len())
                    }
                ),
                eh_shared::package_plan::PackageScenario::IndependentArchives => {
                    if is_russian() {
                        crate::strings::plural_ru(plan.archives.len(), "архив", "архива", "архивов")
                    } else {
                        format!("{} archives", plan.archives.len())
                    }
                }
                _ => String::new(),
            }
            .into();
        }
        if let Some((m, error)) = removal {
            data.message = m.into();
            data.message_error = error;
        }
        if !d.message.is_empty() {
            data.message = d.message.clone().into();
            data.message_error = d.error;
        }
        data.can_delete_files = downloaded_size > 0;
        if downloaded_size > 0 {
            data.delete_files_label =
                format!("{} · {}", t("Удалить установщик", "Delete installer"), eh_client::format::file_size(downloaded_size as i64)).into();
        }
    }

    // ------------------------------------------------------------------ действия

    fn set_detail_message(self: &Rc<Self>, message: &str, error: bool) {
        if let Some(d) = self.detail.borrow_mut().as_mut() {
            d.message = message.to_string();
            d.error = error;
        }
        self.render_detail();
    }

    /// «Скачать» / «Установить»: сначала — есть ли нужная программа, потом скачивание.
    pub fn detail_primary(self: &Rc<Self>) {
        let Some(target) = self.detail.borrow().as_ref().map(|d| d.target.clone()) else { return };
        if self.installs.find(&target.id).is_some_and(|j| j.running) {
            return;
        }
        self.with_requirement(target, AfterCheck::Primary);
    }

    fn detail_primary_checked(self: &Rc<Self>) {
        let Some((target, card, is_package)) =
            self.detail.borrow().as_ref().map(|d| (d.target.clone(), d.card.clone(), d.target.package.as_ref().is_some_and(|p| !p.files.is_empty())))
        else {
            return;
        };
        if self.installs.find(&target.id).is_some_and(|j| j.running) {
            return;
        }
        if let Some(d) = self.detail.borrow_mut().as_mut() {
            d.message.clear();
        }
        if is_package {
            let signed_in = self.session.borrow().as_ref().is_some_and(|s| s.is_authenticated());
            if !signed_in {
                self.set_detail_message(&t("Войдите в аккаунт, чтобы установить программу.", "Sign in to install the program."), true);
                self.open_auth();
                return;
            }
            self.start_install(target);
            self.render_detail();
            return;
        }
        // Обычный файл: существующий не перезаписываем без подтверждения
        let folder = download_folder(&self.settings.borrow());
        let file_name = card.file_name.clone().filter(|f| !f.trim().is_empty()).unwrap_or_else(|| format!("{}.zip", card.slug));
        let existing = folder.join(&file_name);
        let start = move |app: &Rc<App>, overwrite: bool| {
            let downloads = app.downloads.clone();
            let id = card.id.clone();
            let folder = download_folder(&app.settings.borrow());
            app.installs.start_download(card.clone(), folder, overwrite, Some(std::sync::Arc::new(move |path: String| downloads.mark(&id, &path))));
            app.render_detail();
        };
        if existing.exists() {
            self.ask(
                &t("Файл уже скачан", "File already downloaded"),
                &t(
                    &format!("«{file_name}» уже лежит в папке загрузок. Скачать заново и заменить его?"),
                    &format!("“{file_name}” is already in the downloads folder. Download it again and replace it?"),
                ),
                &t("Скачать заново", "Download again"),
                &l("Cancel"),
                "",
                move |app, answer| {
                    if answer == "ok" {
                        start(app, true);
                    }
                },
            );
        } else {
            start(self, false);
        }
    }

    /// «Установить» для обычного ресурса: копирование в папку программы или инструкция.
    pub fn detail_secondary(self: &Rc<Self>) {
        let Some(target) = self.detail.borrow().as_ref().map(|d| d.target.clone()) else { return };
        self.with_requirement(target, AfterCheck::Secondary);
    }

    fn detail_secondary_checked(self: &Rc<Self>) {
        let Some((card, path)) = self.detail.borrow().as_ref().map(|d| (d.card.clone(), d.downloaded_path.clone())) else { return };
        if path.is_none() && card.installation_type != InstallationType::Manual {
            self.set_detail_message(&t("Сначала скачайте ресурс, затем установите его.", "Download the resource first, then install it."), true);
            return;
        }
        // Установка затрагивает файлы Adobe — спрашиваем подтверждение
        let message = if is_russian() {
            format!(
                "Editor Helper установит «{}».\n\nПродолжайте, только если доверяете ресурсу и хотите поместить его в папки {}.",
                card.title, card.application
            )
        } else {
            format!(
                "Editor Helper will install \"{}\".\n\nOnly proceed if you trust this resource and want it placed in your {} folders.",
                card.title, card.application
            )
        };
        self.ask(&t("Подтвердите установку", "Confirm Installation"), &message, &l("Install"), &l("Cancel"), "", move |app, answer| {
            if answer != "ok" {
                return;
            }
            let result = eh_client::installation::install_resource(&card, path.as_deref().unwrap_or(""));
            if !result.success {
                app.set_detail_message(&result.message, true);
                return;
            }
            if result.requires_manual_steps {
                if let Some(d) = app.detail.borrow_mut().as_mut() {
                    d.instructions_summary = result.message.clone();
                    d.instructions = result.instructions.clone().unwrap_or_default();
                    d.instructions_open = true;
                }
                app.render_detail();
            } else {
                if let Some(p) = &result.installed_path {
                    app.downloads.mark(&card.id, p);
                }
                app.set_detail_message(&result.message, false);
            }
        });
    }

    pub fn detail_cancel(self: &Rc<Self>) {
        let Some(id) = self.detail.borrow().as_ref().map(|d| d.target.id.clone()) else { return };
        self.installs.cancel(&id);
        self.render_detail();
    }

    pub fn detail_favorite(self: &Rc<Self>) {
        let Some(id) = self.detail.borrow().as_ref().map(|d| d.card.id.clone()) else { return };
        let favorites = self.favorites.borrow().clone();
        if favorites.is_server_backed() && !self.session.borrow().as_ref().is_some_and(|s| s.is_authenticated()) {
            self.toast(&l("Sign in to save resources"), false);
            self.open_auth();
            return;
        }
        self.rt.spawn(async move {
            let result = favorites.toggle(&id).await;
            post(move |app| {
                match result {
                    Ok(true) => app.toast(&l("Added to saved"), true),
                    Ok(false) => app.toast(&l("Removed from saved"), false),
                    Err(e) => app.toast(&e, false),
                }
                app.render_detail();
            });
        });
    }

    pub fn detail_version(self: &Rc<Self>, id: &str) {
        if id == "close-instructions" {
            if let Some(d) = self.detail.borrow_mut().as_mut() {
                d.instructions_open = false;
            }
            self.render_detail();
            return;
        }
        if let Some(other) = id.strip_prefix("other:") {
            let current = self.detail.borrow().as_ref().map(|d| d.card.id.clone());
            if current.as_deref() != Some(other) {
                self.open_resource(other);
            }
            return;
        }
        {
            let mut s = self.detail.borrow_mut();
            let Some(d) = s.as_mut() else { return };
            let Some(p) = d.card.install_packages().into_iter().find(|p| p.id == id) else { return };
            d.target = d.card.for_package(&p);
            d.message.clear();
        }
        self.render_detail();
    }

    /// «Удалить» установленную версию (план, подтверждение и задача — в uninstall.rs).
    pub fn detail_uninstall(self: &Rc<Self>) {
        let Some((card, target)) = self.detail.borrow().as_ref().map(|d| (d.card.clone(), d.target.clone())) else { return };
        if let Some(d) = self.detail.borrow_mut().as_mut() {
            d.message.clear();
        }
        self.request_uninstall(card, target);
    }

    pub fn detail_delete_files(self: &Rc<Self>) {
        let Some(target) = self.detail.borrow().as_ref().map(|d| d.target.clone()) else { return };
        if self.installs.find(&target.id).is_some_and(|j| j.running) {
            return;
        }
        let installs = self.installs.clone();
        self.rt.spawn_blocking(move || {
            let freed = installs.delete_files(&target);
            let left = installs.downloaded_size(&target);
            post(move |app| {
                if !app.detail_is_for(&target.id) {
                    return;
                }
                // Прошлая неудачная попытка больше не актуальна
                app.installs.forget(&target.id);
                if left > 0 {
                    app.set_detail_message(
                        &t(
                            "Часть файлов занята (установщик ещё открыт?). Закройте его и нажмите ещё раз.",
                            "Some files are in use (is the installer still open?). Close it and try again.",
                        ),
                        true,
                    );
                } else {
                    app.set_detail_message(
                        &format!("{} {}", t("Установщик удалён, освобождено", "Installer deleted, freed"), eh_client::format::file_size(freed as i64)),
                        false,
                    );
                }
            });
        });
    }

    pub fn detail_open_folder(self: &Rc<Self>) {
        let Some((path, card, instructions)) = self.detail.borrow().as_ref().map(|d| (d.downloaded_path.clone(), d.card.clone(), d.instructions_open)) else {
            return;
        };
        if instructions {
            if let Some(folder) = eh_client::installation::suggested_folder(&card.application).filter(|f| f.exists()) {
                eh_client::platform::process::shell_open(&folder.display().to_string());
                return;
            }
        }
        if let Some(p) = path {
            eh_client::installation::open_in_explorer(&p);
            return;
        }
        // Пакет для ручной установки: папка со скачанными и распакованными файлами
        let target = self.detail.borrow().as_ref().map(|d| d.target.id.clone()).unwrap_or_default();
        if let Some(folder) = self.installs.find(&target).and_then(|j| j.outcome).and_then(|o| o.folder).filter(|f| f.exists()) {
            eh_client::platform::process::shell_open(&folder.display().to_string());
        }
    }
}

fn describe_installation(kind: InstallationType) -> String {
    match kind {
        InstallationType::CopyToFolder => l("Copy to a folder you choose"),
        InstallationType::Script => l("Automatic script installation"),
        InstallationType::Installer => l("Runs a separate installer"),
        InstallationType::Extension => l("Extension manager"),
        InstallationType::Manual => l("Manual installation"),
    }
}

// ---------------------------------------------------------------------- диалоги установщика

/// В архиве несколько установщиков: пользователь выбирает нужный в меню.
pub async fn choose_installer(candidates: Vec<PathBuf>, root: PathBuf) -> Option<PathBuf> {
    let (tx, rx) = tokio::sync::oneshot::channel::<Option<PathBuf>>();
    let tx = std::sync::Mutex::new(Some(tx));
    let list = candidates.clone();
    post(move |app| {
        let items: Vec<crate::MenuItem> = list
            .iter()
            .enumerate()
            .map(|(i, p)| crate::MenuItem {
                id: i.to_string().into(),
                icon: "\u{E7B8}".into(),
                text: p.strip_prefix(&root).unwrap_or(p).display().to_string().into(),
                hint: SharedString::new(),
                accent: false,
            })
            .collect();
        app.bring_to_front();
        let size = app.ui().window().size();
        let scale = app.ui().window().scale_factor();
        let (x, y) = (size.width as f32 / scale / 2.0 - 140.0, size.height as f32 / scale / 3.0);
        app.show_menu(
            &t("Какой установщик запустить?", "Which installer to run?"),
            &t("В архиве несколько программ установки", "The archive has several installers"),
            items,
            x,
            y,
            move |_app, id| {
                if let (Ok(i), Some(tx)) = (id.parse::<usize>(), tx.lock().unwrap().take()) {
                    let _ = tx.send(list.get(i).cloned());
                }
            },
        );
    });
    rx.await.ok().flatten().filter(|p| candidates.contains(p))
}

/// Что сделать после проверки нужной программы.
#[derive(Clone, Debug)]
pub enum AfterCheck {
    Primary,
    Secondary,
    /// Быстрая установка с карточки: (карточка, версия)
    Quick(Box<(Resource, Resource)>),
}

/// Установки редактора на этом компьютере. В сценарных проверках (сборка ui-script) их
/// можно подменить: EH_FAKE_EDITORS="After Effects=2020,2024;Photoshop=" — без настоящих программ.
fn editor_installs(app: &str, system: &dyn eh_client::install::detector::SystemProbe) -> Vec<EditorInstall> {
    #[cfg(feature = "ui-script")]
    if let Ok(fake) = std::env::var("EH_FAKE_EDITORS") {
        let file = std::env::var("EH_FAKE_EDITORS_FILE").ok().and_then(|f| std::fs::read_to_string(f).ok());
        let spec = file.unwrap_or(fake);
        for part in spec.split(';') {
            let Some((name, versions)) = part.split_once('=') else { continue };
            if !name.trim().eq_ignore_ascii_case(app) {
                continue;
            }
            return versions
                .split(',')
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(|v| {
                    if v == "?" {
                        return EditorInstall { source: "тест", ..Default::default() };
                    }
                    let n: i64 = v.split('.').next().and_then(|x| x.parse().ok()).unwrap_or(0);
                    EditorInstall {
                        label: Some(v.to_string()),
                        year: (n >= 1990).then_some(n),
                        number: eh_client::install::detector::parse_version(Some(v)),
                        source: "тест",
                        ..Default::default()
                    }
                })
                .collect();
        }
        return vec![];
    }
    requirements::find_installs(app, system)
}

/// Тип ресурса словами: «плагин» и «для установки этого плагина».
fn kind_words(kind: ResourceType) -> (String, String) {
    match kind {
        ResourceType::Plugin => (t("плагин", "plugin"), t("этого плагина", "this plugin")),
        ResourceType::Script => (t("скрипт", "script"), t("этого скрипта", "this script")),
        ResourceType::Extension => (t("расширение", "extension"), t("этого расширения", "this extension")),
        _ => (t("ресурс", "resource"), t("этого ресурса", "this resource")),
    }
}

impl App {
    /// Проверка нужной программы до скачивания: реестр и папки читаются в фоне (кэш реестра
    /// сбрасывается — только что поставленный редактор виден сразу), ответ — на странице.
    fn with_requirement(self: &Rc<Self>, target: Resource, then: AfterCheck) {
        let Some(req) = requirements::requirement_for(&target, target.package.as_ref()) else {
            self.after_check(then);
            return;
        };
        let ctx = self.installs.context().clone();
        let target_id = target.id.clone();
        let kind = target.resource_type();
        // Редактор, поставленный из каталога Editor Helper (и portable): его знает своё определение установок
        let from_catalog = if cfg!(feature = "ui-script") && std::env::var_os("EH_FAKE_EDITORS").is_some() { vec![] } else { self.editor_from_catalog(&req) };
        self.rt.spawn_blocking(move || {
            (ctx.invalidate)();
            let mut installs = editor_installs(req.app, ctx.system.as_ref());
            for i in from_catalog {
                if !installs.iter().any(|x| x.label.is_some() && x.label == i.label) {
                    installs.push(i);
                }
            }
            post(move |app| app.requirement_checked(&target_id, kind, req, installs, then));
        });
    }

    fn after_check(self: &Rc<Self>, then: AfterCheck) {
        match then {
            AfterCheck::Primary => self.detail_primary_checked(),
            AfterCheck::Secondary => self.detail_secondary_checked(),
            AfterCheck::Quick(pair) => {
                let (card, target) = *pair;
                self.quick_install_checked(card, target);
            }
        }
    }

    /// «Установить» / «Переустановить» без страницы программы (быстрые действия карточки):
    /// те же проверки, что у кнопки страницы — вход, нужная программа, подтверждение запуска.
    pub fn request_install(self: &Rc<Self>, card: Resource, target: Resource) {
        if self.card_busy(&card) {
            self.toast(&t("Дождитесь окончания текущей операции с этой программой.", "Wait for the current operation on this program to finish."), false);
            return;
        }
        let signed_in = self.session.borrow().as_ref().is_some_and(|s| s.is_authenticated());
        if !signed_in {
            self.toast(&t("Войдите в аккаунт, чтобы установить программу.", "Sign in to install the program."), false);
            self.open_auth();
            return;
        }
        self.with_requirement(target.clone(), AfterCheck::Quick(Box::new((card, target))));
    }

    fn quick_install_checked(self: &Rc<Self>, card: Resource, target: Resource) {
        if self.card_busy(&card) {
            return;
        }
        self.start_install(target);
        self.refresh_card_labels();
        self.render_detail();
    }

    /// Запуск установки; если пользователь поставил её в очередь за редактором — после него.
    fn start_install(self: &Rc<Self>, target: Resource) {
        let after = self.queue_after.borrow_mut().take().filter(|(id, _)| *id == target.id).map(|(_, after)| after).unwrap_or_default();
        self.installs.start_package_after(target, after);
    }

    /// Версия редактора из каталога, которая прямо сейчас ставится (или ждёт очереди) и
    /// подходит под требование: (id задачи, название).
    fn editor_in_queue(&self, req: &Requirement) -> Option<(String, String)> {
        let (card, _) = self.editor_card(&Requirement { versions: Default::default(), ..req.clone() })?;
        card.install_packages().iter().find_map(|p| {
            let v = p.version.as_deref()?.trim().to_string();
            let n = eh_client::install::detector::parse_version(Some(&v));
            let install = EditorInstall { label: Some(v), year: n.map(|n| n[0]).filter(|y| *y >= 1990), number: n, ..Default::default() };
            if req.versions.accepts(&install) == Some(false) {
                return None;
            }
            let variant = card.for_package(p);
            let job = self.installs.find(&variant.id).filter(|j| j.running && j.kind == JobKind::Package)?;
            Some((job.resource_id, job.title))
        })
    }

    /// Версии редактора из каталога, которые Editor Helper считает установленными.
    fn editor_from_catalog(self: &Rc<Self>, req: &Requirement) -> Vec<EditorInstall> {
        let Some((card, _)) = self.editor_card(&Requirement { versions: Default::default(), ..req.clone() }) else { return vec![] };
        card.install_packages()
            .iter()
            .filter(|p| self.is_installed(&card, p))
            .map(|p| {
                let v = p.version.clone().filter(|v| !v.trim().is_empty());
                let n = eh_client::install::detector::parse_version(v.as_deref());
                EditorInstall { label: v, year: n.map(|n| n[0]).filter(|y| *y >= 1990), number: n, source: "Editor Helper", ..Default::default() }
            })
            .collect()
    }

    /// Карточка редактора в каталоге и версия для него: подходящая по требованию, иначе основная.
    fn editor_card(&self, req: &Requirement) -> Option<(Resource, Option<String>)> {
        let resources = self.resources.borrow().clone()?;
        let spec = requirements::editor(req.app)?;
        let card = resources
            .iter()
            .filter(|r| r.resource_type() == ResourceType::Program)
            .find(|r| eh_client::card_versions::base_title(&r.title).eq_ignore_ascii_case(&eh_client::card_versions::base_title(spec.title)))
            .or_else(|| {
                resources.iter().filter(|r| r.resource_type() == ResourceType::Program).find(|r| r.title.to_lowercase().contains(&spec.title.to_lowercase()))
            })?
            .clone();
        // Подходящая версия: самая новая из допустимых
        let mut packages: Vec<(EditorInstall, String)> = card
            .install_packages()
            .iter()
            .filter_map(|p| {
                let v = p.version.as_deref()?.trim().to_string();
                let n = eh_client::install::detector::parse_version(Some(&v));
                let year = n.map(|n| n[0]).filter(|y| *y >= 1990);
                Some((EditorInstall { label: Some(v), year, number: n, ..Default::default() }, p.id.clone()))
            })
            .filter(|(i, _)| req.versions.accepts(i) == Some(true))
            .collect();
        packages.sort_by(|a, b| (b.0.year, b.0.number).cmp(&(a.0.year, a.0.number)));
        let package = packages.first().map(|(_, id)| id.clone());
        Some((card, package))
    }

    fn requirement_checked(self: &Rc<Self>, target_id: &str, kind: ResourceType, req: Requirement, installs: Vec<EditorInstall>, then: AfterCheck) {
        // Пока шла проверка, страницу закрыли или открыли другую версию — ничего не начинаем
        if !matches!(then, AfterCheck::Quick(_)) && !self.detail_is_for(target_id) {
            return;
        }
        let (kind_word, kind_of) = kind_words(kind);
        let result = requirements::check(Some(&req), &installs);
        let editor = self.editor_card(&req);
        let name = req.app;
        let range = req.versions.text();
        let found = installs.iter().map(|i| requirements::install_text(name, i)).collect::<Vec<_>>().join(", ");
        let open_editor = move |app: &Rc<App>, editor: Option<(Resource, Option<String>)>| {
            if let Some((card, package)) = editor {
                app.show_detail(card, package);
            }
        };
        // нужный редактор уже ставится из каталога: можно встать в очередь за ним
        let queued_editor = if matches!(result, Check::Missing | Check::Incompatible(_)) { self.editor_in_queue(&req) } else { None };
        if let Some((job_id, job_title)) = queued_editor {
            let target = target_id.to_string();
            self.ask_with_icon(
                "missing",
                &t("Поставить в очередь?", "Add to the queue?"),
                &t(
                    &format!("Для установки {kind_of} требуется {}. «{job_title}» сейчас устанавливается.\n\nУстановка начнётся сама, когда «{job_title}» будет установлена. Если она не установится, установка не начнётся.", req.title),
                    &format!("Installing {kind_of} requires {}. “{job_title}” is being installed right now.\n\nThe installation will start by itself once “{job_title}” is installed. If that fails, it will not start.", req.title),
                ),
                &t("Поставить в очередь", "Add to queue"),
                &l("Cancel"),
                "",
                move |app, answer| {
                    if answer == "ok" {
                        *app.queue_after.borrow_mut() = Some((target, vec![job_id]));
                        app.after_check(then);
                    }
                },
            );
            return;
        }
        match result {
            Check::NotRequired | Check::Ready(_) => self.after_check(then),
            Check::Missing => {
                let (ok, cancel) = match &editor {
                    Some(_) => (format!("{} {name}", t("Найти", "Find")), l("Cancel")),
                    None => (t("Понятно", "OK"), String::new()),
                };
                self.ask_with_icon(
                    "missing",
                    &format!("{} {}", t("Необходим", "Requires"), req.title),
                    &t(
                        &format!("Для установки {kind_of} требуется {}. Программа не обнаружена на вашем компьютере.", req.title),
                        &format!("Installing {kind_of} requires {}. It was not found on this computer.", req.title),
                    ),
                    &ok,
                    &cancel,
                    "",
                    move |app, answer| {
                        if answer == "ok" {
                            open_editor(app, editor);
                        }
                    },
                );
            }
            Check::Incompatible(_) => {
                let suggested = editor.as_ref().and_then(|(card, p)| {
                    let pkg = p.as_ref()?;
                    card.install_packages().into_iter().find(|x| &x.id == pkg).and_then(|x| x.version)
                });
                let (ok, cancel) = match (&editor, &suggested) {
                    (Some(_), Some(v)) => (format!("{} {name} {v}", t("Открыть", "Open")), l("Cancel")),
                    (Some(_), None) => (format!("{} {name}", t("Найти", "Find")), l("Cancel")),
                    (None, _) => (t("Понятно", "OK"), String::new()),
                };
                self.ask_with_icon(
                    "version",
                    &format!("{} {name}", t("Несовместимая версия", "Incompatible version of")),
                    &t(
                        &format!("Этот {kind_word} поддерживает {name} {range}.\n\nОбнаружена версия: {found}."),
                        &format!("This {kind_word} supports {name} {range}.\n\nFound: {found}."),
                    ),
                    &ok,
                    &cancel,
                    "",
                    move |app, answer| {
                        if answer == "ok" {
                            open_editor(app, editor);
                        }
                    },
                );
            }
            Check::Unverified(_) => {
                let extra = if editor.is_some() { format!("{} {name}", t("Найти", "Find")) } else { String::new() };
                self.ask_with_icon(
                    "unknown",
                    &format!("{} {name}", t("Не удалось проверить версию", "Could not check the version of")),
                    &t(
                        &format!("Этот {kind_word} поддерживает {name} {range}, а версию установленной программы определить не удалось.\n\nУстанавливайте, только если уверены, что версия подходит."),
                        &format!("This {kind_word} supports {name} {range}, but the installed version could not be determined.\n\nInstall only if you are sure the version fits."),
                    ),
                    &t("Установить всё равно", "Install anyway"),
                    &l("Cancel"),
                    &extra,
                    move |app, answer| match answer {
                        "ok" => app.after_check(then),
                        "extra" => open_editor(app, editor),
                        _ => {}
                    },
                );
            }
        }
    }
}

/// Текст вопроса о запуске: (заголовок, текст, кнопка запуска, кнопка отказа). Обычный
/// случай — спокойное «готов к установке»; предупреждение — только при настоящем риске
/// (недействительная подпись, замечания к файлам поста). Об антивирусной проверке окно
/// ничего не утверждает: её Editor Helper не выполняет, это делают SmartScreen и Defender.
pub fn launch_dialog(request: &LaunchRequest) -> (String, String, String, String) {
    let risky = request.signature == SignatureState::Invalid || !request.warnings.is_empty();
    let name = if request.title.trim().is_empty() { request.display_name.clone() } else { request.title.clone() };
    let mut text = if is_russian() { format!("«{name}» — загрузка завершена.") } else { format!("“{name}” has finished downloading.") };
    text += &format!("\n{} · {}", request.display_name, eh_client::format::file_size(request.size as i64));
    if let Some(build) = &request.build {
        text += &format!("\n{}: {build}", t("Сборка", "Build"));
    }
    if let Some(args) = &request.args {
        text += &format!("\n{}: {args}", t("Параметры запуска", "Arguments"));
    }
    if request.signature == SignatureState::Trusted {
        text += &format!("\n{}", t("Издатель подтверждён цифровой подписью.", "The publisher is confirmed by a digital signature."));
    }
    if request.signature == SignatureState::Invalid {
        text += &format!("\n\n⚠ {}", t("Цифровая подпись файла недействительна: файл мог быть изменён после подписания.", "The file's digital signature is invalid: the file may have been changed after it was signed."));
    }
    for w in request.warnings.iter().take(4) {
        text += &format!("\n⚠ {w}");
    }
    if risky {
        text += &format!("\n\n{}", t("Запускайте, только если доверяете источнику.", "Run it only if you trust the source."));
    } else {
        if !request.auto_skipped.is_empty() {
            text += &format!("\n\n{} {}.", t("Автоматический запуск не выполнен:", "Not opened automatically:"), request.auto_skipped.join("; "));
        }
        text += &format!("\n\n{}", t("Откроется окно установщика; Windows может попросить разрешение.", "The installer window will open; Windows may ask for permission."));
    }
    if request.signature == SignatureState::Invalid {
        (t("Подпись установщика недействительна", "Installer signature is invalid"), text, t("Запустить всё равно", "Run anyway"), l("Cancel"))
    } else if risky {
        (t("Проверьте файл перед установкой", "Check the file before installing"), text, t("Установить", "Install"), l("Cancel"))
    } else {
        (t("Файл готов к установке", "Ready to install"), text, t("Установить", "Install"), t("Позже", "Later"))
    }
}

/// Скачанный установщик запускается только с согласия: окно в приложении, а если
/// пользователь сейчас не в нём — ещё и уведомление Windows с кнопками «Установить» и
/// «Позже». Окно при этом не выходит на передний план само: не отнимает фокус у игры.
pub async fn confirm_launch(request: LaunchRequest) -> bool {
    let (tx, rx) = tokio::sync::oneshot::channel::<bool>();
    post(move |app| {
        let (title, text, ok, cancel) = launch_dialog(&request);
        let away = app.user_away();
        if !away {
            app.bring_to_front();
        }
        app.ask(&title, &text, &ok, &cancel, "", move |_app, answer| {
            let _ = tx.send(answer == "ok");
        });
        let token = crate::notify::new_token();
        *app.pending_launch.borrow_mut() = Some(token.clone());
        if away {
            let name = if request.title.trim().is_empty() { request.display_name.clone() } else { request.title.clone() };
            let line = if is_russian() { format!("«{name}» успешно скачан.") } else { format!("“{name}” has been downloaded.") };
            let second = if request.signature == SignatureState::Invalid {
                t("Подпись установщика недействительна — откройте Editor Helper.", "The installer signature is invalid — open Editor Helper.")
            } else {
                t("Файл готов к установке.", "The file is ready to install.")
            };
            let mut actions = vec![(t("Установить", "Install"), crate::notify::Target::Launch { token: token.clone(), install: true })];
            // При риске установка — только из окна приложения, где видно предупреждение
            if request.signature == SignatureState::Invalid || !request.warnings.is_empty() {
                actions.clear();
            }
            actions.push((t("Позже", "Later"), crate::notify::Target::Launch { token: token.clone(), install: false }));
            let key = format!("launch:{token}");
            let card = if request.resource_id.is_empty() { crate::notify::Target::Home } else { crate::notify::Target::Resource(request.resource_id.clone()) };
            app.notify_with_actions(&key, "Editor Helper", vec![line, second], card, actions, crate::tray::Kind::Info);
            crate::window::flash(app.hwnd.get(), true);
        }
    });
    rx.await.unwrap_or(false)
}

/// Копирование в Program Files: сначала согласие здесь, затем окно UAC Windows.
pub async fn confirm_copy(request: CopyRequest) -> bool {
    let (tx, rx) = tokio::sync::oneshot::channel::<bool>();
    post(move |app| {
        app.bring_to_front();
        app.ask(
            &t("Нужны права администратора", "Administrator rights required"),
            &format!(
                "{} ({}): {}\n\n{}",
                t("Файлы будут скопированы в папку редактора", "Files will be copied to the editor folder"),
                request.files,
                request.target.display(),
                t(
                    "Писать туда без прав администратора нельзя — Windows попросит подтвердить. Другие папки не изменяются.",
                    "This folder needs administrator rights — Windows will ask to confirm. No other folders are changed."
                )
            ),
            &t("Продолжить", "Continue"),
            &l("Cancel"),
            "",
            move |_app, answer| {
                let _ = tx.send(answer == "ok");
            },
        );
    });
    rx.await.unwrap_or(false)
}

/// Portable-программа: куда её поставить.
pub async fn choose_folder(title: String, suggested: PathBuf) -> Option<PathBuf> {
    let (tx, rx) = tokio::sync::oneshot::channel::<Option<PathBuf>>();
    post(move |app| {
        let _ = std::fs::create_dir_all(&suggested);
        let dialog = rfd::AsyncFileDialog::new().set_title(&title).set_directory(&suggested);
        let dialog = match crate::platform::DialogParent::of(app.hwnd.get()) {
            Some(p) => dialog.set_parent(&p),
            None => dialog,
        };
        app.bring_to_front();
        app.rt.spawn(async move {
            let picked = dialog.pick_folder().await.map(|h| h.path().to_path_buf());
            let _ = tx.send(picked);
        });
    });
    rx.await.ok().flatten()
}

/// Выбор из нескольких вариантов (например, версия After Effects для плагина).
pub async fn choose_option(question: String, options: Vec<String>) -> Option<usize> {
    let (tx, rx) = tokio::sync::oneshot::channel::<Option<usize>>();
    let tx = std::sync::Mutex::new(Some(tx));
    let count = options.len();
    post(move |app| {
        let items: Vec<crate::MenuItem> = options
            .iter()
            .enumerate()
            .map(|(i, o)| crate::MenuItem {
                id: i.to_string().into(),
                icon: "\u{E8B7}".into(),
                text: o.as_str().into(),
                hint: SharedString::new(),
                accent: false,
            })
            .collect();
        app.bring_to_front();
        let size = app.ui().window().size();
        let scale = app.ui().window().scale_factor();
        let (x, y) = (size.width as f32 / scale / 2.0 - 140.0, size.height as f32 / scale / 3.0);
        app.show_menu(&question, "", items, x, y, move |_app, id| {
            if let (Ok(i), Some(tx)) = (id.parse::<usize>(), tx.lock().unwrap().take()) {
                let _ = tx.send(Some(i));
            }
        });
    });
    rx.await.ok().flatten().filter(|i| *i < count)
}
