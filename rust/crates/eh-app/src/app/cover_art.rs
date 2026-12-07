//! Обложки в едином стиле как многослойные сцены. Сервер отдаёт обложку одной картинкой;
//! если это обложка, созданная автоматически (чёрно-белый JPEG 1280×720 от eh-cover),
//! клиент рисует ту же композицию по слоям — фон, ленты, звёзды, плитки, иконку, строки
//! названия — и интерфейс двигает каждый слой отдельно. Обложки, загруженные владельцем,
//! показываются как есть.
//!
//! Слои рисуются в worker: при наведении/открытии (до двух задач сразу) и заранее, в фоне,
//! для карточек, которые видны на экране (одна задача за раз).
//! LRU хранит до 32 сцен; неактивным карточкам достаточно дискового плоского превью.
//! Половина кадра 1280×720 и обрезка по содержимому — около 2–3 МБ на программу.

use std::rc::Rc;

use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

use super::{for_each_card, post, App};
use crate::{CoverArt, CoverLayer, CoverPaw};

/// Масштаб слоёв: половина кадра 1280×720. Карточка каталога ~340 px, шапка страницы
/// программы 256 px — с запасом и на экранах 150–200%.
const SCALE: f32 = 0.5;

/// Программа, к которой относится обложка: название без версии и сборки (как у сервера
/// при генерации — та же композиция).
pub fn art_key(title: &str) -> String {
    eh_shared::build_info::product_from_title(title).unwrap_or_else(|| title.trim().to_string())
}

fn image(p: &tiny_skia::Pixmap) -> Image {
    // Пиксели tiny-skia уже умножены на прозрачность
    Image::from_rgba8_premultiplied(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(p.data(), p.width(), p.height()))
}

fn to_art(l: &eh_cover::CoverLayers, flat: &tiny_skia::Pixmap) -> CoverArt {
    let (fw, fh) = (l.width as f32, l.height as f32);
    let layer = |o: Option<&eh_cover::Layer>| match o {
        Some(l) => CoverLayer {
            img: image(&l.pixmap),
            x: l.x as f32 / fw,
            y: l.y as f32 / fh,
            w: l.pixmap.width() as f32 / fw,
            h: l.pixmap.height() as f32 / fh,
            on: true,
        },
        None => CoverLayer::default(),
    };
    let (w, h) = (eh_cover::WIDTH as f32, eh_cover::HEIGHT as f32);
    let paws: Vec<CoverPaw> =
        l.paws.iter().map(|p| CoverPaw { x: p.x / w, y: p.y / h, s: eh_cover::PAW_BOX * p.size / eh_cover::PAW_SIZE / w, r: p.angle }).collect();
    CoverArt {
        ready: true,
        expected: false,
        flat: image(flat),
        glow: layer(l.glow.as_ref()),
        far: layer(l.far.as_ref()),
        ribbon_a: layer(l.ribbons.first()),
        ribbon_b: layer(l.ribbons.get(1)),
        ribbon_c: layer(l.ribbons.get(2)),
        paw_field: layer(l.paw_field.as_ref()),
        paw: image(&l.paw),
        paws: Rc::new(slint::VecModel::from(paws)).into(),
        tile_back: layer(l.tile_back.as_ref()),
        halo: layer(l.halo.as_ref()),
        tile: layer(l.tile.as_ref()),
        glyph: layer(l.glyph.as_ref()),
        rim: layer(l.rim.as_ref()),
        divider: layer(l.divider.as_ref()),
        brand: layer(l.brand.as_ref()),
        line1: layer(l.lines.first()),
        line2: layer(l.lines.get(1)),
        icon_x: l.icon_center.0 / w,
        icon_y: l.icon_center.1 / h,
    }
}

impl App {
    /// Слои нужны сейчас: наведение, фокус, страница программы.
    pub fn prepare_art(self: &Rc<Self>, id: &str) {
        self.prepare_art_with(id, true);
    }

    /// Карточка на экране: слои заранее, в фоне, чтобы первое наведение их не ждало.
    pub fn prewarm_art(self: &Rc<Self>, id: &str) {
        self.prepare_art_with(id, false);
    }

    fn prepare_art_with(self: &Rc<Self>, id: &str, urgent: bool) {
        if !self.effects_on() {
            return;
        }
        let resource = self.resources.borrow().as_ref().and_then(|rs| rs.iter().find(|r| r.id == id)).cloned();
        let Some(resource) = resource else {
            return;
        };
        if !resource.thumbnail.as_deref().map(str::trim).is_some_and(|url| self.covers_generated.borrow().contains(url)) {
            return;
        }
        if self.art_for_with(&resource.title, urgent).is_some() {
            self.apply_art(&art_key(&resource.title));
        }
    }
    /// Сцена до прихода слоёв; `expected` — слои будут, картинку сервера не приближать.
    pub fn art_placeholder(&self, title: &str, url: &str) -> CoverArt {
        let key = art_key(title);
        let expected = self.effects_on()
            && self.covers_generated.borrow().contains(url)
            && !matches!(self.cover_art.borrow().get(&key), Some(None))
            && eh_cover::spec_for(&key).icon.is_some();
        CoverArt { expected, ..Default::default() }
    }

    /// Сцена для программы: готовая — сразу, нет — рисуется в фоне, карточки получат её позже.
    /// None — ещё не готова (или не удалась: тогда показывается картинка сервера).
    pub fn art_for(self: &Rc<Self>, title: &str) -> Option<Option<CoverArt>> {
        self.art_for_with(title, true)
    }

    fn art_for_with(self: &Rc<Self>, title: &str, urgent: bool) -> Option<Option<CoverArt>> {
        let key = art_key(title);
        if let Some(art) = self.cover_art.borrow().get(&key) {
            let mut lru = self.art_lru.borrow_mut();
            lru.retain(|old| old != &key);
            lru.push_back(key.clone());
            return Some(art.clone());
        }
        // Знака для программы нет — живая сцена вышла бы одним текстом; картинка сервера
        // (с иконкой из установщика, если она нашлась) лучше
        if eh_cover::spec_for(&key).icon.is_none() {
            self.cover_art.borrow_mut().insert(key.clone(), None);
            return Some(None);
        }
        // срочная не ждёт фоновую: кто закончит первым, тот и попадёт в карточки
        let spawn = match self.art_pending.borrow_mut().entry(key.clone()) {
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert(urgent);
                true
            }
            std::collections::hash_map::Entry::Occupied(mut e) => urgent && !std::mem::replace(e.get_mut(), true),
        };
        if spawn {
            #[cfg(feature = "ui-script")]
            crate::uiscript::trace(&format!("сцена рисуется: {key}{}", if urgent { " (срочно)" } else { "" }));
            let k = key.clone();
            let key_for_worker = key.clone();
            self.rt.spawn(async move {
                static URGENT: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();
                static BACKGROUND: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();
                let slots =
                    if urgent { URGENT.get_or_init(|| tokio::sync::Semaphore::new(2)) } else { BACKGROUND.get_or_init(|| tokio::sync::Semaphore::new(1)) };
                let _slot = slots.acquire().await;
                let layers = tokio::task::spawn_blocking(move || {
                    let started = std::time::Instant::now();
                    std::panic::catch_unwind(|| {
                        let layers = eh_cover::render_layers(&eh_cover::spec_for(&k), SCALE);
                        let rendered = started.elapsed();
                        let flat = layers.compose();
                        eh_shared::diagnostics::debug(
                            "cover.scene",
                            &format!("Layers {} ms; composition {} ms", rendered.as_millis(), started.elapsed().saturating_sub(rendered).as_millis()),
                        );
                        (layers, flat)
                    })
                    .ok()
                })
                .await
                .ok()
                .flatten();
                let k = key_for_worker;
                post(move |app| app.art_loaded(k, layers));
            });
        }
        None
    }

    fn art_loaded(self: &Rc<Self>, key: String, layers: Option<(eh_cover::CoverLayers, tiny_skia::Pixmap)>) {
        self.art_pending.borrow_mut().remove(&key);
        // дубль: сцена уже в карточках
        if self.cover_art.borrow().get(&key).is_some_and(Option::is_some) {
            return;
        }
        #[cfg(feature = "ui-script")]
        crate::uiscript::trace(&format!("сцена готова: {key}"));
        let art = layers.as_ref().map(|(layers, flat)| to_art(layers, flat));
        self.cover_art.borrow_mut().insert(key.clone(), art);
        let mut lru = self.art_lru.borrow_mut();
        lru.retain(|old| old != &key);
        lru.push_back(key.clone());
        while lru.len() > 32 {
            if let Some(old) = lru.pop_front() {
                self.cover_art.borrow_mut().remove(&old);
            }
        }
        drop(lru);
        self.apply_art(&key);
    }

    /// Готовая сцена (или отказ) — в показанные карточки и на страницу программы.
    pub fn apply_art(self: &Rc<Self>, key: &str) {
        let Some(art) = self.cover_art.borrow().get(key).cloned() else { return };
        let Some(resources) = self.resources.borrow().clone() else { return };
        // Карточки этой программы с обложкой в едином стиле
        let generated = self.covers_generated.borrow().clone();
        let ours = |title: &str, thumb: Option<&str>| art_key(title) == key && thumb.map(str::trim).is_some_and(|u| generated.contains(u));
        let ids: Vec<slint::SharedString> = resources.iter().filter(|r| ours(&r.title, r.thumbnail.as_deref())).map(|r| r.id.as_str().into()).collect();
        let models = self.row_models.borrow().clone();
        for_each_card(&models, |card| {
            if !ids.contains(&card.id) {
                return false;
            }
            match &art {
                Some(a) => {
                    card.cover = a.flat.clone();
                    card.art = a.clone();
                }
                None => {
                    // Слои не получились — показываем картинку сервера
                    let r = resources.iter().find(|r| r.id.as_str() == card.id.as_str());
                    let raster = r.and_then(|r| r.thumbnail.as_deref()).and_then(|u| self.covers.borrow().get(u.trim()).cloned().flatten());
                    let Some(raster) = raster else { return false };
                    card.cover = raster;
                    card.art = CoverArt::default();
                }
            }
            card.has_cover = true;
            true
        });
        self.detail_art_loaded(key);
    }
}
