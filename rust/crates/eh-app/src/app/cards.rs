//! Карточка ресурса для сетки (как Ui/ResourceCardView.cs): подписи, метки установки,
//! обложки. Обложки с сервера грузятся в фоне и подставляются в уже показанные карточки.

use std::rc::Rc;
use std::time::Duration;

use slint::SharedString;

use eh_client::card_versions;
use eh_client::install::detector::InstallState;
use eh_client::install::manager::JobKind;
use eh_client::model::{Resource, ResourcePackage};

use super::{for_each_card, post, App};
use crate::strings::{is_russian, plural_ru};
use crate::{CardData, CoverArt};

/// Номер состояния системы: растёт при сбросе кэша реестра и по завершении задач —
/// ответы проверки установки, запомненные раньше, больше не годятся.
pub(super) static DETECT_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Сколько помнится ответ проверки (программу могли поставить и мимо Editor Helper)
const DETECT_MEMO: Duration = Duration::from_secs(3);

fn memo_key(card: &Resource, package: &ResourcePackage) -> String {
    format!("{}\n{}\n{}", card.id, package.id, package.version.as_deref().unwrap_or(""))
}

impl App {
    /// Стоит ли версия. Ответ помнится несколько секунд: карточки пересобираются на каждый
    /// шаг хода задачи и при смене раздела, а проверка читает реестр и диск.
    pub fn is_installed(&self, card: &Resource, package: &ResourcePackage) -> bool {
        let (key, generation) = (memo_key(card, package), DETECT_GEN.load(std::sync::atomic::Ordering::Relaxed));
        if let Some((_, _, yes)) = self.installed_memo.borrow().get(&key).filter(|(g, at, _)| *g == generation && at.elapsed() < DETECT_MEMO) {
            return *yes;
        }
        let ctx = self.installs.context();
        let variant = card.for_package(package);
        let yes = ctx.detection.detect(&variant, card.install_packages().len() > 1, ctx.system.as_ref()).state == InstallState::Installed;
        self.installed_memo.borrow_mut().insert(key, (generation, std::time::Instant::now(), yes));
        yes
    }

    /// Версия той же программы, которая стоит вместо этой (для подписи «Установлена 2020»).
    fn other_installed_version(&self, card: &Resource, package: &ResourcePackage) -> Option<String> {
        let (key, generation) = (memo_key(card, package), DETECT_GEN.load(std::sync::atomic::Ordering::Relaxed));
        if let Some((_, _, v)) = self.other_memo.borrow().get(&key).filter(|(g, at, _)| *g == generation && at.elapsed() < DETECT_MEMO) {
            return v.clone();
        }
        let ctx = self.installs.context();
        let found = ctx.detection.other_version(&card.for_package(package), false, ctx.system.as_ref()).map(|(_, v)| v);
        self.other_memo.borrow_mut().insert(key, (generation, std::time::Instant::now(), found.clone()));
        found
    }

    /// «Установлено», «Установлена 2020», «Установлены 2020, 2024»; None — ничего не стоит.
    pub fn installed_badge(&self, r: &Resource) -> Option<String> {
        let packages = r.install_packages();
        if packages.is_empty() {
            return None;
        }
        if packages.len() == 1 {
            if self.is_installed(r, &packages[0]) {
                return Some(if is_russian() { "Установлено".into() } else { "Installed".into() });
            }
            // Стоит другая версия той же программы — показываем, какая
            return self.other_installed_version(r, &packages[0]).map(|v| {
                if is_russian() {
                    format!("Установлена {v}")
                } else {
                    format!("Installed {v}")
                }
            });
        }
        let labels = card_versions::package_labels(r);
        let mut installed: Vec<String> = vec![];
        for (i, p) in packages.iter().enumerate() {
            if self.is_installed(r, p) {
                let label = labels[i].split(" · ").next().unwrap_or_default().to_string();
                // На карточке — только номер версии: сборка («— RePack by …») видна на странице программы
                let label = label.split(" — ").next().unwrap_or_default().trim().to_string();
                if !installed.iter().any(|x| x.eq_ignore_ascii_case(&label)) {
                    installed.push(label);
                }
            }
        }
        let ru = is_russian();
        match installed.len() {
            0 => None,
            1 => Some(format!("{} {}", if ru { "Установлена" } else { "Installed" }, installed[0])),
            2..=3 => Some(format!("{} {}", if ru { "Установлены" } else { "Installed" }, installed.join(", "))),
            n => Some(if ru { format!("Установлено версий: {n}") } else { format!("Installed versions: {n}") }),
        }
    }

    /// Подпись версий в углу: «2024 · 2020», при большом числе — «5 версий».
    pub fn versions_caption(r: &Resource) -> String {
        let mut labels: Vec<String> = vec![];
        for l in card_versions::package_labels(r) {
            let label = l.split(" · ").next().unwrap_or_default().to_string();
            // На карточке — только номер версии: сборка («— RePack by …») видна на странице программы
            let label = label.split(" — ").next().unwrap_or_default().trim().to_string();
            if !labels.iter().any(|x| x.eq_ignore_ascii_case(&label)) {
                labels.push(label);
            }
        }
        match labels.len() {
            1 => labels.remove(0),
            2..=3 => labels.join(" · "),
            n if is_russian() => plural_ru(n, "версия", "версии", "версий"),
            n => format!("{n} versions"),
        }
    }

    fn running_job(&self, r: &Resource) -> Option<JobKind> {
        if let Some(j) = self.installs.find(&r.id).filter(|j| j.running) {
            return Some(j.kind);
        }
        r.install_packages().iter().find_map(|p| self.installs.find(&r.for_package(p).id).filter(|j| j.running).map(|j| j.kind))
    }

    /// Метка идущей задачи на карточке; пусто — ничего не идёт. Карточка сама ничего
    /// не запускает: скачивание и установка — только кнопками страницы программы.
    pub fn activity_label(&self, r: &Resource) -> String {
        let ru = is_russian();
        match (self.running_job(r), ru) {
            (Some(JobKind::Package), true) => "Идёт установка".into(),
            (Some(JobKind::Package), false) => "Installing".into(),
            (Some(_), true) => "Идёт скачивание".into(),
            (Some(_), false) => "Downloading".into(),
            (None, _) => String::new(),
        }
    }
    /// Состояние быстрых действий карточки: (вид, несколько версий, статус, ход, без процентов).
    fn quick_state(&self, r: &Resource) -> (&'static str, bool, String, f32, bool) {
        let packages = r.install_packages();
        if packages.iter().all(|p| p.files.is_empty()) {
            return ("", false, String::new(), 0.0, false);
        }
        let running =
            std::iter::once(r.id.clone()).chain(packages.iter().map(|p| r.for_package(p).id)).find_map(|id| self.installs.find(&id).filter(|j| j.running));
        if let Some(job) = running {
            let status = if job.waiting_for_user {
                if is_russian() {
                    "Ждём вашего решения".to_string()
                } else {
                    "Waiting for you".to_string()
                }
            } else {
                stage_word(&job)
            };
            return ("busy", false, status, (job.status.percent.unwrap_or(0.0) / 100.0) as f32, job.status.percent.is_none());
        }
        let installed = packages.iter().filter(|p| !p.files.is_empty() && self.is_installed(r, p)).count();
        if installed > 0 {
            return ("installed", installed > 1, String::new(), 0.0, false);
        }
        let available = packages.iter().filter(|p| !p.files.is_empty()).count();
        ("install", available > 1, String::new(), 0.0, false)
    }

    pub fn card_data(self: &Rc<Self>, r: &Resource, downloaded_path: Option<&str>) -> CardData {
        let installed = self.installed_badge(r);
        let downloaded = downloaded_path.is_some_and(|p| std::path::Path::new(p).exists());
        let packages = r.install_packages();
        let (cover, has_cover, art) = self.cover_for(&r.title, r.thumbnail.as_deref());
        let (quick, quick_several, quick_status, quick_progress, quick_indeterminate) = self.quick_state(r);
        CardData {
            quick: quick.into(),
            quick_several,
            quick_status: quick_status.into(),
            quick_progress,
            quick_indeterminate,
            id: r.id.clone().into(),
            title: r.title.clone().into(),
            description: eh_client::format::plain_text(r.shown().description).into(),
            kind: card_versions::type_name(r.resource_type()).into(),
            owner_only: r.owner_only,
            application: card_versions::shown_application(r).into(),
            footer: if packages.len() > 1 { Self::versions_caption(r).into() } else { card_versions::version_caption(r).into() },
            cover,
            has_cover,
            art,
            downloaded,
            installed_badge: installed.clone().unwrap_or_default().into(),
            activity: self.activity_label(r).into(),
        }
    }

    /// Подписи кнопок и метки на показанных карточках после изменения задач.
    pub fn refresh_card_labels(self: &Rc<Self>) {
        let Some(resources) = self.resources.borrow().clone() else { return };
        let models = self.row_models.borrow().clone();
        for_each_card(&models, |card| {
            let Some(r) = resources.iter().find(|r| r.id.as_str() == card.id.as_str()) else { return false };
            let path = self.downloads.file_path(&r.id);
            let fresh = self.card_data_cached_cover(r, path.as_deref(), card);
            if fresh.activity != card.activity
                || fresh.installed_badge != card.installed_badge
                || fresh.downloaded != card.downloaded
                || fresh.quick != card.quick
                || fresh.quick_several != card.quick_several
                || fresh.quick_status != card.quick_status
                || fresh.quick_progress != card.quick_progress
                || fresh.quick_indeterminate != card.quick_indeterminate
            {
                *card = fresh;
                return true;
            }
            false
        });
    }

    fn card_data_cached_cover(self: &Rc<Self>, r: &Resource, path: Option<&str>, current: &CardData) -> CardData {
        let mut data = self.card_data(r, path);
        if current.has_cover && !data.has_cover {
            data.cover = current.cover.clone();
            data.has_cover = true;
            data.art = current.art.clone();
        }
        data
    }

    // ------------------------------------------------------------------ обложки

    /// Обложка из кэша; нет — загрузка в фоне, карточка получит её позже. Обложка в едином
    /// стиле получает живые слои, когда карточка видна на экране или под курсором; до этого
    /// показывается тот же сохранённый плоский кадр, без генерации десятков невидимых сцен.
    pub fn cover_for(self: &Rc<Self>, title: &str, thumbnail: Option<&str>) -> (slint::Image, bool, CoverArt) {
        let none = || (slint::Image::default(), false, CoverArt::default());
        let Some(url) = thumbnail.map(str::trim).filter(|t| !t.is_empty()) else { return none() };
        let remote = url.starts_with("https://") || url.starts_with("http://");
        if remote
            && self.covers.borrow().contains_key(url)
            && self.cover_checked.borrow().get(url).is_none_or(|at| at.elapsed() >= Duration::from_secs(15 * 60))
        {
            self.request_cover(url);
        }
        if self.covers_generated.borrow().contains(url) {
            if let Some(art) = self.cover_art.borrow().get(&super::cover_art::art_key(title)).cloned().flatten() {
                return (art.flat.clone(), true, art);
            }
            // Картинка сервера не совпадает со сценой: пока сцена рисуется — без обложки,
            // карточку обновит apply_art (сцены не будет — тогда картинка сервера ниже)
            if self.covers_restyled.borrow().contains(url) && self.art_for(title).is_none() {
                return none();
            }
        }
        if let Some(cached) = self.covers.borrow().get(url) {
            let mut lru = self.cover_lru.borrow_mut();
            lru.retain(|key| key != url);
            lru.push_back(url.into());
            return match cached {
                Some(img) => (img.clone(), true, self.art_placeholder(title, url)),
                None => none(),
            };
        }
        if !remote {
            // Локальный файл рядом с приложением (локальный каталог)
            let path = eh_client::paths::root().join(url);
            let img = slint::Image::load_from_path(&path).ok();
            self.covers.borrow_mut().insert(url.to_string(), img.clone());
            return match img {
                Some(i) => (i, true, CoverArt::default()),
                None => none(),
            };
        }
        self.request_cover(url);
        none()
    }

    fn request_cover(self: &Rc<Self>, url: &str) {
        let private =
            self.resources.borrow().as_ref().is_some_and(|all| all.iter().any(|r| r.owner_only && r.thumbnail.as_deref().map(str::trim) == Some(url)));
        let session = if private {
            let Some(session) = self.session.borrow().clone() else { return };
            Some(session)
        } else {
            None
        };
        if self.covers_pending.borrow_mut().insert(url.to_string()) {
            let url = url.to_string();
            // загрузка переживает смену страницы: обложка останется в памяти и не будет
            // запрошена заново; прерывает её только смена аккаунта
            let mut epoch = self.cover_epoch.subscribe();
            let generation = self.account_epoch.get();
            self.rt.spawn(async move {
                tokio::select! {biased;
                    _=epoch.changed()=>{},
                    _=load_cover(url,generation,session)=>{},
                }
            });
        }
    }

    /// `restyle` — обложка в фирменном стиле, но нарисована не генератором (эталон After
    /// Effects): в покое она не совпадает со сценой из слоёв, поэтому карточка сразу ждёт
    /// сцену и показывает её плоский кадр — иначе при первом наведении картинка сменилась бы
    /// скачком. Сцены не будет (нет знака, ошибка) — `apply_art` поставит картинку сервера.
    fn cover_loaded(self: &Rc<Self>, url: String, pixels: Option<slint::SharedPixelBuffer<slint::Rgba8Pixel>>, generated: bool, restyle: bool) {
        #[cfg(feature = "ui-script")]
        crate::uiscript::trace(&format!("обложка пришла{}", if pixels.is_some() { "" } else { " (нет)" }));
        self.covers_pending.borrow_mut().remove(&url);
        self.cover_checked.borrow_mut().insert(url.clone(), std::time::Instant::now());
        let image = pixels.map(slint::Image::from_rgba8);
        self.covers.borrow_mut().insert(url.clone(), image.clone());
        if restyle && image.is_some() {
            self.covers_restyled.borrow_mut().insert(url.clone());
        } else if image.is_some() {
            self.covers_restyled.borrow_mut().remove(&url);
        }
        if generated && image.is_some() {
            // Обложка в едином стиле: карточки получат живую сцену, когда нарисуются слои
            self.covers_generated.borrow_mut().insert(url.clone());
            let resources = self.resources.borrow().clone().unwrap_or_default();
            for r in resources.iter().filter(|r| r.thumbnail.as_deref().map(str::trim) == Some(url.as_str())) {
                // Сцена уже есть (та же программа в другой карточке) — подставить сразу
                if self.cover_art.borrow().contains_key(&super::cover_art::art_key(&r.title)) {
                    self.apply_art(&super::cover_art::art_key(&r.title));
                }
            }
        } else if image.is_some() {
            self.covers_generated.borrow_mut().remove(&url);
        }
        let Some(image) = image else {
            let attempt = {
                let mut retries = self.cover_retry.borrow_mut();
                let attempt = retries.entry(url.clone()).or_default();
                *attempt = attempt.saturating_add(1);
                *attempt
            };
            eh_shared::diagnostics::warn("cover", &format!("Cover unavailable, attempt {attempt}"));
            let delay = match attempt {
                1 => 2,
                2 => 5,
                _ => 30,
            };
            let weak = Rc::downgrade(self);
            slint::Timer::single_shot(Duration::from_secs(delay), move || {
                if let Some(app) = weak.upgrade() {
                    app.covers.borrow_mut().remove(&url);
                    if attempt < 3 {
                        let resource =
                            app.resources.borrow().as_ref().and_then(|rs| rs.iter().find(|r| r.thumbnail.as_deref().map(str::trim) == Some(&url)).cloned());
                        if let Some(resource) = resource {
                            let _ = app.cover_for(&resource.title, Some(&url));
                        }
                    }
                }
            });
            return;
        };
        self.cover_retry.borrow_mut().remove(&url);
        // Bound CPU/GPU cache ownership; existing visible models retain their image handles.
        let mut lru = self.cover_lru.borrow_mut();
        lru.retain(|key| key != &url);
        lru.push_back(url.clone());
        while lru.len() > 128 {
            if let Some(old) = lru.pop_front() {
                self.covers.borrow_mut().remove(&old);
                self.covers_generated.borrow_mut().remove(&old);
                self.covers_restyled.borrow_mut().remove(&old);
                self.cover_checked.borrow_mut().remove(&old);
            }
        }
        drop(lru);
        let Some(resources) = self.resources.borrow().clone() else { return };
        if restyle {
            for r in resources.iter().filter(|r| r.thumbnail.as_deref().map(str::trim) == Some(url.as_str())) {
                // Готова или известно, что не выйдет — сразу; рисуется — art_loaded вызовет apply_art
                if self.art_for(&r.title).is_some() {
                    self.apply_art(&super::cover_art::art_key(&r.title));
                }
            }
            return;
        }
        let ids: Vec<(SharedString, CoverArt)> = resources
            .iter()
            .filter(|r| r.thumbnail.as_deref().map(str::trim) == Some(url.as_str()))
            .map(|r| (SharedString::from(r.id.as_str()), self.art_placeholder(&r.title, &url)))
            .collect();
        let models = self.row_models.borrow().clone();
        for_each_card(&models, |card| {
            if let Some((_, placeholder)) = ids.iter().find(|(id, _)| *id == card.id) {
                card.cover = image.clone();
                card.has_cover = true;
                if !generated || !card.art.ready {
                    card.art = placeholder.clone();
                }
                return true;
            }
            false
        });
        self.detail_cover_loaded(&url, &image);
        if generated {
            for resource in resources.iter().filter(|r| r.thumbnail.as_deref().map(str::trim) == Some(url.as_str())) {
                if self.cover_art.borrow().contains_key(&super::cover_art::art_key(&resource.title)) {
                    self.apply_art(&super::cover_art::art_key(&resource.title));
                }
            }
            let detail_id = self.detail.borrow().as_ref().filter(|d| d.cover_url.as_deref().map(str::trim) == Some(url.as_str())).map(|d| d.card.id.clone());
            if let Some(id) = detail_id {
                self.prepare_art(&id);
            }
        }
    }
}

/// Этап задачи одним словом для полосы на карточке: скачивание, распаковка, установка…
fn stage_word(job: &eh_client::install::manager::JobSnapshot) -> String {
    use eh_client::install::installer::InstallStage as S;
    let ru = is_russian();
    let pct = job.status.percent.map(|p| format!(" · {p:.0}%")).unwrap_or_default();
    let word = match (job.kind, job.status.stage) {
        (_, S::Queued) => {
            if ru {
                "В очереди"
            } else {
                "Queued"
            }
        }
        (JobKind::Uninstall, S::Checking) => {
            if ru {
                "Проверка удаления"
            } else {
                "Verifying removal"
            }
        }
        (JobKind::Uninstall, _) => {
            if ru {
                "Удаление"
            } else {
                "Uninstalling"
            }
        }
        (_, S::Downloading | S::Preparing) => {
            if ru {
                "Скачивание"
            } else {
                "Downloading"
            }
        }
        (_, S::Verifying) => {
            if ru {
                "Проверка файлов"
            } else {
                "Verifying files"
            }
        }
        (_, S::Extracting) => {
            if ru {
                "Распаковка"
            } else {
                "Extracting"
            }
        }
        (_, S::Checking) => {
            if ru {
                "Проверка установки"
            } else {
                "Checking"
            }
        }
        (_, S::Copying) => {
            if ru {
                "Копирование"
            } else {
                "Copying"
            }
        }
        _ => {
            if ru {
                "Установка"
            } else {
                "Installing"
            }
        }
    };
    format!("{word}{pct}")
}

/// Обложка в фирменном стиле, но не из генератора (эталон After Effects): тоже станет живой
/// сценой из слоёв — если у программы есть знак (см. `cover_art::art_for`), иначе останется
/// картинкой сервера.
fn in_style(p: &slint::SharedPixelBuffer<slint::Rgba8Pixel>) -> bool {
    eh_cover::looks_in_style(p.as_bytes(), p.width(), p.height())
}

async fn load_cover(url: String, generation: u64, private: Option<std::sync::Arc<eh_client::session::SessionService>>) {
    static CACHE: std::sync::OnceLock<std::sync::Arc<eh_client::cover_cache::CoverCache>> = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| eh_client::cover_cache::CoverCache::new(eh_client::paths::user_data().join("cache/covers-v1")));
    let started = std::time::Instant::now();
    let cached = if private.is_none() { cache.cached(&url).await } else { None };
    let mut served_cache = false;
    if let Some(cached) = cached {
        let fresh = !cached.stale;
        let file = eh_cover::looks_generated(&cached.bytes);
        let pixels = decode_cover_worker(cached.bytes).await;
        let restyle = !file && pixels.as_ref().is_some_and(in_style);
        let generated = file || restyle;
        if let Some(pixels) = pixels {
            let source = url.clone();
            post(move |app| {
                if app.account_epoch.get() == generation {
                    app.cover_loaded(source, Some(pixels), generated, restyle)
                }
            });
            served_cache = true;
            eh_shared::diagnostics::debug("cover.cache", &format!("Disk hit: {} ms", started.elapsed().as_millis()));
            if fresh {
                return;
            }
        } else {
            cache.invalidate(&url).await;
        }
    }
    let result = match private {
        Some(session) => cache.load_private(&url, &session).await,
        None => cache.load(&url).await,
    };
    match result {
        Ok(bytes) => {
            let file = eh_cover::looks_generated(&bytes);
            let pixels = decode_cover_worker(bytes).await;
            let restyle = !file && pixels.as_ref().is_some_and(in_style);
            let generated = file || restyle;
            if pixels.is_none() {
                cache.invalidate(&url).await;
            }
            post(move |app| {
                if app.account_epoch.get() == generation {
                    app.cover_loaded(url, pixels, generated, restyle)
                }
            });
            eh_shared::diagnostics::debug("cover.fetch", &format!("Ready: {} ms", started.elapsed().as_millis()));
        }
        Err(error) => {
            eh_shared::diagnostics::warn("cover.fetch", &error);
            if !served_cache {
                post(move |app| {
                    if app.account_epoch.get() == generation {
                        app.cover_loaded(url, None, false, false)
                    }
                });
            }
        }
    }
}

pub(super) async fn decode_cover_worker(bytes: Vec<u8>) -> Option<slint::SharedPixelBuffer<slint::Rgba8Pixel>> {
    static SLOTS: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();
    // Половина ядер, от 2 до 4: при двух слотах 20 обложек «Всего» вставали в очередь
    // на полсекунды; память декодера по-прежнему ограничена (64 МиБ на слот)
    let slots = std::thread::available_parallelism().map(|n| n.get() / 2).unwrap_or(2).clamp(2, 4);
    let slot = SLOTS.get_or_init(|| std::sync::Arc::new(tokio::sync::Semaphore::new(slots))).clone().acquire_owned().await.ok()?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        decode_cover(&bytes)
    })
    .await
    .ok()
    .flatten()
}

/// Наибольшая сторона превью обложки: больше 2x размера карточки (692 px по ширине).
const COVER_PREVIEW: u32 = 900;

/// Размер превью: сторона не больше COVER_PREVIEW, пропорции сохранены.
fn preview_size(w: u32, h: u32) -> (u32, u32) {
    if w <= COVER_PREVIEW && h <= COVER_PREVIEW {
        return (w, h);
    }
    let k = COVER_PREVIEW as f64 / w.max(h) as f64;
    (((w as f64 * k).round() as u32).clamp(1, COVER_PREVIEW), ((h as f64 * k).round() as u32).clamp(1, COVER_PREVIEW))
}

/// Декодирование PNG/JPEG/WebP и уменьшение до превью. Уменьшение — усреднением по
/// площади (`thumbnail`), а серые обложки (их рисует сервер) переводятся в RGBA сразу в
/// буфер окна: замер на обложке 1280×720 — 7–11 мс вместо 39–45 мс (Triangle + общий
/// to_rgba8), разница в среднем ~1/255, на размере карточки не видна.
fn decode_cover(bytes: &[u8]) -> Option<slint::SharedPixelBuffer<slint::Rgba8Pixel>> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    let (w, h) = preview_size(img.width(), img.height());
    let resize = (w, h) != (img.width(), img.height());
    match img {
        image::DynamicImage::ImageLuma8(gray) => {
            let gray = if resize { image::imageops::thumbnail(&gray, w, h) } else { gray };
            let mut out = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(gray.width(), gray.height());
            for (px, &v) in out.make_mut_slice().iter_mut().zip(gray.as_raw()) {
                *px = slint::Rgba8Pixel { r: v, g: v, b: v, a: 255 };
            }
            Some(out)
        }
        other => {
            let rgba = other.to_rgba8();
            let rgba = if resize { image::imageops::thumbnail(&rgba, w, h) } else { rgba };
            Some(slint::SharedPixelBuffer::clone_from_slice(rgba.as_raw(), rgba.width(), rgba.height()))
        }
    }
}
