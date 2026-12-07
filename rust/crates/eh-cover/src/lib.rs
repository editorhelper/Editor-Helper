//! Обложки карточек в едином стиле — по образцу обложки Adobe After Effects, сделанной
//! владельцем (`reference/after-effects-original.png`): глубокий чёрный фон, стеклянная
//! плитка с толщиной и настоящей иконкой программы слева (за ней — наклонённая пластина),
//! тонкий светящийся разделитель, марка и название справа, световые ленты, искры-крестики
//! и мелкие звёзды. Только чёрно-белая палитра.
//!
//! Обложка рисуется слоями (`render_layers`): клиент двигает каждый слой отдельно и
//! получает живую сцену; файл для сервера (`render`) — те же слои, сложенные в покое.
//!
//! Обложка одна на программу: версии, годы и авторы сборок на неё не попадают.
//! Результат детерминирован: та же программа всегда даёт тот же файл (повторный запуск
//! не плодит разные картинки), а частицы у разных программ расположены по-своему.

use ab_glyph::{Font, FontRef, PxScale, ScaleFont};
use image::ImageEncoder;
use tiny_skia::{
    BlendMode, Color, FillRule, GradientStop, LinearGradient, Mask, Paint, Path, PathBuilder, Pixmap, PixmapPaint, Point, RadialGradient, Rect, Shader,
    SpreadMode, Stroke, Transform,
};

pub const WIDTH: u32 = 1280;
pub const HEIGHT: u32 = 720;

static BOLD: &[u8] = include_bytes!("../fonts/Montserrat-Bold.ttf");
static MEDIUM: &[u8] = include_bytes!("../fonts/Montserrat-Medium.ttf");

/// Что нарисовать: настоящая иконка программы в стеклянной плитке, марка (строка над
/// названием) и название. Иконки нет — плитка не рисуется (выдуманных знаков не бывает).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverSpec {
    pub icon: Option<std::borrow::Cow<'static, [u8]>>,
    /// Ключ встроенной иконки (after-effects, photoshop…); None — своя или никакой.
    pub icon_key: Option<String>,
    pub brand: Option<String>,
    pub name: String,
}

/// Оригинальные иконки (источники — `icons/SOURCES.txt`).
pub const ICONS: &[(&str, &[u8])] = &[
    ("after-effects", include_bytes!("../icons/after-effects.png")),
    ("photoshop", include_bytes!("../icons/photoshop.png")),
    ("premiere-pro", include_bytes!("../icons/premiere-pro.png")),
    ("illustrator", include_bytes!("../icons/illustrator.png")),
    ("audition", include_bytes!("../icons/audition.png")),
    ("indesign", include_bytes!("../icons/indesign.png")),
    ("topaz-video-ai", include_bytes!("../icons/topaz-video-ai.png")),
    ("topaz-photo-ai", include_bytes!("../icons/topaz-photo-ai.png")),
    ("topaz-video-enhance-ai", include_bytes!("../icons/topaz-video-enhance-ai.png")),
    ("handbrake", include_bytes!("../icons/handbrake.png")),
    ("flowframes", include_bytes!("../icons/flowframes.png")),
    ("media-encoder", include_bytes!("../icons/media-encoder.png")),
    ("red-giant", include_bytes!("../icons/red-giant.png")),
    ("universe", include_bytes!("../icons/universe.png")),
    ("maxon", include_bytes!("../icons/maxon.png")),
    ("rsmb", include_bytes!("../icons/rsmb.png")),
    ("sapphire", include_bytes!("../icons/sapphire.png")),
    ("flow", include_bytes!("../icons/flow.png")),
    ("uwu2x", include_bytes!("../icons/uwu2x.png")),
    ("element-3d", include_bytes!("../icons/element-3d.png")),
    ("fx-console", include_bytes!("../icons/fx-console.png")),
    ("fast-layers", include_bytes!("../icons/fast-layers.png")),
    ("unmult", include_bytes!("../icons/unmult.png")),
    ("trapcode-suite", include_bytes!("../icons/trapcode-suite.png")),
    ("deep-glow", include_bytes!("../icons/deep-glow.png")),
    ("shadow-studio", include_bytes!("../icons/shadow-studio.png")),
    ("x264vfw", include_bytes!("../icons/x264vfw.png")),
    ("saber", include_bytes!("../icons/saber.png")),
    ("color-vibrance", include_bytes!("../icons/color-vibrance.png")),
    ("fxaa", include_bytes!("../icons/fxaa.png")),
    ("continuum", include_bytes!("../icons/continuum.png")),
    ("aftercodecs", include_bytes!("../icons/aftercodecs.png")),
    ("autosway", include_bytes!("../icons/autosway.png")),
    ("ballpoint", include_bytes!("../icons/ballpoint.png")),
    ("bevelizer", include_bytes!("../icons/bevelizer.png")),
    ("crossphere-bokeh", include_bytes!("../icons/crossphere-bokeh.png")),
    ("crt-emulator", include_bytes!("../icons/crt-emulator.png")),
    ("clearplus", include_bytes!("../icons/clearplus.png")),
    ("filmconvert-nitrate", include_bytes!("../icons/filmconvert-nitrate.png")),
    ("glitchify", include_bytes!("../icons/glitchify.png")),
    ("heat-distortion", include_bytes!("../icons/heat-distortion.png")),
    ("influx", include_bytes!("../icons/influx.png")),
    ("jpeg-glitch", include_bytes!("../icons/jpeg-glitch.png")),
    ("mocha-pro", include_bytes!("../icons/mocha-pro.png")),
    ("newton", include_bytes!("../icons/newton.png")),
    ("optical-flares", include_bytes!("../icons/optical-flares.png")),
    ("omino-suite", include_bytes!("../icons/omino-suite.png")),
    ("shooter-suite", include_bytes!("../icons/shooter-suite.png")),
    ("pixdither", include_bytes!("../icons/pixdither.png")),
    ("polytrace", include_bytes!("../icons/polytrace.png")),
    ("signal", include_bytes!("../icons/signal.png")),
    ("twitch", include_bytes!("../icons/twitch.png")),
    ("twixtor", include_bytes!("../icons/twixtor.png")),
    ("magic-bullet-looks", include_bytes!("../icons/magic-bullet-looks.png")),
];

/// Происхождение иконки: `official` — знак правообладателя (источник указан), `designed` —
/// нарисован для каталога по назначению программы, когда официального знака нет.
/// Придуманная иконка за официальную не выдаётся.
pub const ICON_ORIGINS: &[(&str, &str, &str)] = &[
    ("after-effects", "official", "ресурсы AfterFX.exe (After Effects 2022)"),
    ("photoshop", "official", "Wikimedia Commons, Adobe Photoshop CC icon.svg"),
    ("premiere-pro", "official", "Wikimedia Commons, Adobe Premiere Pro CC icon.svg"),
    ("illustrator", "official", "Wikimedia Commons, Adobe Illustrator CC icon.svg"),
    ("audition", "official", "Wikimedia Commons, Adobe Audition CC icon.svg"),
    ("indesign", "official", "Wikimedia Commons, Adobe InDesign CC icon.svg"),
    ("media-encoder", "official", "Wikimedia Commons, Adobe Media Encoder Icon.svg"),
    ("topaz-video-ai", "official", "ресурсы установщика Topaz Video AI 6.2.0"),
    ("topaz-photo-ai", "official", "ресурсы установщика Topaz Photo AI 4.0.4"),
    ("topaz-video-enhance-ai", "official", "ресурсы установщика Topaz Video Enhance AI 2.6.4"),
    ("handbrake", "official", "ресурсы HandBrake.exe"),
    ("flowframes", "official", "ресурсы Flowframes.exe"),
    ("red-giant", "official", "Maxon, страница бренда: Red Giant Mark (декабрь 2025)"),
    ("universe", "official", "Maxon, страница бренда: Universe Mark (декабрь 2025)"),
    ("maxon", "official", "Maxon, страница бренда: Maxon Mark (декабрь 2025)"),
    ("rsmb", "official", "знак RE:Vision Effects, revisionfx.com (у RSMB своего значка нет)"),
    ("sapphire", "official", "ресурсы установщика Boris FX Sapphire 2025"),
    ("flow", "official", "логотип из пакета Flow 1.4.2 (panel/files/logo.svg)"),
    ("uwu2x", "official", "знак uwu2x из расширения uwu2x Pro 8.7 (client/uwu2x.png), перерисован крупнее"),
    ("element-3d", "designed", "официального значка Element 3D нет: куб на орбите — 3D-объекты в композиции"),
    ("fx-console", "designed", "официальная картинка FX Console есть только 128 px: строка поиска эффекта"),
    ("fast-layers", "designed", "официального значка нет: стопка слоёв и линии скорости"),
    ("unmult", "designed", "у Unmult (iBelieveInSwordfish) значка нет: свечение на шахматке прозрачности"),
    ("trapcode-suite", "designed", "отдельного знака Trapcode нет: спираль частиц"),
    ("deep-glow", "designed", "значок Deep Glow недоступен: звезда света с ореолом"),
    ("shadow-studio", "designed", "значок Shadow Studio 3 недоступен: объект с длинной тенью и источник света"),
    ("x264vfw", "designed", "логотип x264 есть только мелким растром: кадр плёнки и поток"),
    ("saber", "designed", "в установщике Saber только фото 128 px: световой клинок с ореолом"),
    ("color-vibrance", "designed", "у VC Color Vibrance значка нет: три цветовых круга"),
    ("fxaa", "designed", "у FXAA (Plugin Everything) значка нет: круг из пикселей и гладкой половины"),
    ("continuum", "official", "Ресурсы Continuum_2024_Adobe_17_0_2_Windows.exe, прочитаны без запуска"),
    ("aftercodecs", "designed", "Editor Helper: векторный символ по назначению инструмента; icons-src/aftercodecs.svg"),
    ("autosway", "designed", "Editor Helper: векторный символ по назначению инструмента; icons-src/autosway.svg"),
    ("ballpoint", "designed", "Editor Helper: векторный символ по назначению инструмента; icons-src/ballpoint.svg"),
    ("bevelizer", "official", "https://aescripts.com/media/author/author_media/dragoy/products/Bevelizer/bevelizer-logo-w-1.png"),
    ("crossphere-bokeh", "designed", "Editor Helper: векторный символ по назначению инструмента; icons-src/crossphere-bokeh.svg"),
    ("crt-emulator", "designed", "Editor Helper: векторный символ по назначению инструмента; icons-src/crt-emulator.svg"),
    ("clearplus", "designed", "Editor Helper: векторный символ по назначению инструмента; icons-src/clearplus.svg"),
    ("filmconvert-nitrate", "designed", "Editor Helper: векторный символ по назначению инструмента; icons-src/filmconvert-nitrate.svg"),
    ("glitchify", "designed", "Editor Helper: векторный символ по назначению инструмента; icons-src/glitchify.svg"),
    ("heat-distortion", "designed", "Editor Helper: векторный символ по назначению инструмента; icons-src/heat-distortion.svg"),
    ("influx", "designed", "Editor Helper: векторный символ по назначению инструмента; icons-src/influx.svg"),
    ("jpeg-glitch", "designed", "Editor Helper: векторный символ по назначению инструмента; icons-src/jpeg-glitch.svg"),
    ("mocha-pro", "official", "Ресурсы Boris FX Mocha Pro 2024 Adobe v11.0 CE.exe, прочитаны без запуска"),
    ("newton", "designed", "Editor Helper: векторный символ по назначению инструмента; icons-src/newton.svg"),
    ("optical-flares", "designed", "Editor Helper: векторный символ по назначению инструмента; icons-src/optical-flares.svg"),
    ("omino-suite", "designed", "Editor Helper: векторный символ по назначению инструмента; icons-src/omino-suite.svg"),
    ("shooter-suite", "designed", "Editor Helper: векторный символ по назначению инструмента; icons-src/shooter-suite.svg"),
    ("pixdither", "designed", "Editor Helper: векторный символ по назначению инструмента; icons-src/pixdither.svg"),
    ("polytrace", "designed", "Editor Helper: векторный символ по назначению инструмента; icons-src/polytrace.svg"),
    ("signal", "designed", "Editor Helper: векторный символ по назначению инструмента; icons-src/signal.svg"),
    ("twitch", "designed", "Editor Helper: векторный символ по назначению инструмента; icons-src/twitch.svg"),
    ("twixtor", "designed", "Editor Helper: векторный символ по назначению инструмента; icons-src/twixtor.svg"),
    ("magic-bullet-looks", "designed", "Editor Helper: векторный символ по назначению инструмента; icons-src/magic-bullet-looks.svg"),
];

pub fn icon_origin(key: &str) -> Option<(&'static str, &'static str)> {
    ICON_ORIGINS.iter().find(|(k, _, _)| *k == key).map(|(_, kind, source)| (*kind, *source))
}

pub fn icon(key: &str) -> Option<&'static [u8]> {
    ICONS.iter().find(|(k, _)| *k == key).map(|(_, b)| *b)
}

/// Известные программы: (что искать в названии, иконка, марка, название на обложке).
/// Порядок важен: более длинные названия раньше («video enhance ai» до «video ai»).
const KNOWN: &[(&str, Option<&str>, Option<&str>, &str)] = &[
    ("=boris fx continuum", Some("continuum"), Some("Boris FX"), "Continuum"),
    ("=bcc countiniuum", Some("continuum"), Some("Boris FX"), "Continuum"),
    ("=bcc continuum", Some("continuum"), Some("Boris FX"), "Continuum"),
    ("=continuum", Some("continuum"), Some("Boris FX"), "Continuum"),
    ("=aftercodecs", Some("aftercodecs"), Some("Autokroma"), "AfterCodecs"),
    ("=autosway", Some("autosway"), Some("ada scripts"), "AutoSway"),
    ("=ballpoint", Some("ballpoint"), Some("Pixel Sorter Studio"), "Ballpoint"),
    ("=bevelizer", Some("bevelizer"), Some("Dragoy"), "Bevelizer"),
    ("=crossphere bokeh", Some("crossphere-bokeh"), Some("CROSSPHERE"), "Crossphere Bokeh"),
    ("=bokeh", Some("crossphere-bokeh"), Some("CROSSPHERE"), "Crossphere Bokeh"),
    ("=crt emulator", Some("crt-emulator"), Some("EZCO"), "CRT Emulator"),
    ("=ezco-crt-emulator", Some("crt-emulator"), Some("EZCO"), "CRT Emulator"),
    ("=crtemulator", Some("crt-emulator"), Some("EZCO"), "CRT Emulator"),
    ("=clearplus", Some("clearplus"), Some("vimager"), "ClearPlus"),
    ("=filmconvert nitrate", Some("filmconvert-nitrate"), Some("FilmConvert"), "FilmConvert Nitrate"),
    ("=film convert nitrate", Some("filmconvert-nitrate"), Some("FilmConvert"), "FilmConvert Nitrate"),
    ("=glitchify", Some("glitchify"), Some("Cinema Spice"), "Glitchify"),
    ("=heat distortion", Some("heat-distortion"), Some("Video Copilot"), "Heat Distortion"),
    ("=heatdistortion", Some("heat-distortion"), Some("Video Copilot"), "Heat Distortion"),
    ("=influx", Some("influx"), Some("Autokroma"), "Influx"),
    ("=jpeg glitch", Some("jpeg-glitch"), Some("Zaebects"), "JPEG Glitch"),
    ("=mocha pro", Some("mocha-pro"), Some("Boris FX"), "Mocha Pro"),
    ("=borisfx mocha pro", Some("mocha-pro"), Some("Boris FX"), "Mocha Pro"),
    ("=boris fx mocha pro", Some("mocha-pro"), Some("Boris FX"), "Mocha Pro"),
    ("=newton", Some("newton"), Some("Motion Boutique"), "Newton"),
    ("=newton 4", Some("newton"), Some("Motion Boutique"), "Newton"),
    ("=optical flares", Some("optical-flares"), Some("Video Copilot"), "Optical Flares"),
    ("=opticalflares", Some("optical-flares"), Some("Video Copilot"), "Optical Flares"),
    ("=omino suite", Some("omino-suite"), Some("Omino"), "Omino Suite"),
    ("=omino", Some("omino-suite"), Some("Omino"), "Omino Suite"),
    ("=red giant shooter suite", Some("shooter-suite"), Some("Red Giant"), "Red Giant Shooter Suite"),
    ("=red giant shooter", Some("shooter-suite"), Some("Red Giant"), "Red Giant Shooter Suite"),
    ("=shooter suite", Some("shooter-suite"), Some("Red Giant"), "Red Giant Shooter Suite"),
    ("=pixdither", Some("pixdither"), Some("Wunkolo"), "PixDither"),
    ("=polytrace", Some("polytrace"), Some("Cinema Spice"), "Polytrace"),
    ("=signal", Some("signal"), Some("Zaebects"), "Signal"),
    ("=twitch", Some("twitch"), Some("Video Copilot"), "Twitch"),
    ("=twixtor", Some("twixtor"), Some("RE:Vision Effects"), "Twixtor"),
    ("=revision fx twixtor pro", Some("twixtor"), Some("RE:Vision Effects"), "Twixtor"),
    ("=re:vision twixtor", Some("twixtor"), Some("RE:Vision Effects"), "Twixtor"),
    ("=magic bullet looks", Some("magic-bullet-looks"), Some("Red Giant"), "Magic Bullet Looks"),
    ("=magic bullet looks 2024", Some("magic-bullet-looks"), Some("Red Giant"), "Magic Bullet Looks"),
    ("after effects", Some("after-effects"), Some("Adobe"), "After Effects"),
    ("photoshop", Some("photoshop"), Some("Adobe"), "Photoshop"),
    ("premiere pro", Some("premiere-pro"), Some("Adobe"), "Premiere Pro"),
    ("premiere", Some("premiere-pro"), Some("Adobe"), "Premiere Pro"),
    ("illustrator", Some("illustrator"), Some("Adobe"), "Illustrator"),
    ("audition", Some("audition"), Some("Adobe"), "Audition"),
    ("indesign", Some("indesign"), Some("Adobe"), "InDesign"),
    ("media encoder", Some("media-encoder"), Some("Adobe"), "Media Encoder"),
    ("lightroom classic", None, Some("Adobe"), "Lightroom Classic"),
    ("lightroom", None, Some("Adobe"), "Lightroom"),
    ("character animator", None, Some("Adobe"), "Character Animator"),
    ("animate", None, Some("Adobe"), "Animate"),
    ("topaz video enhance ai", Some("topaz-video-enhance-ai"), Some("Topaz Labs"), "Video Enhance AI"),
    ("topaz video ai", Some("topaz-video-ai"), Some("Topaz Labs"), "Video AI"),
    ("topaz photo ai", Some("topaz-photo-ai"), Some("Topaz Labs"), "Photo AI"),
    ("handbrake", Some("handbrake"), None, "HandBrake"),
    ("flowframes", Some("flowframes"), None, "Flowframes"),
    // Maxon и Red Giant: сначала продукты, потом общий набор
    ("red giant universe", Some("universe"), Some("Red Giant"), "Universe"),
    ("trapcode", Some("trapcode-suite"), Some("Red Giant"), "Trapcode Suite"),
    ("red giant", Some("red-giant"), Some("Maxon"), "Red Giant"),
    ("maxon app", Some("maxon"), None, "Maxon App"),
    ("element 3d", Some("element-3d"), Some("Video Copilot"), "Element 3D"),
    ("fx console", Some("fx-console"), Some("Video Copilot"), "FX Console"),
    ("reelsmart", Some("rsmb"), Some("RE:Vision Effects"), "ReelSmart Motion Blur"),
    ("rsmb", Some("rsmb"), Some("RE:Vision Effects"), "ReelSmart Motion Blur"),
    ("sapphire", Some("sapphire"), Some("Boris FX"), "Sapphire"),
    ("deep glow", Some("deep-glow"), Some("Plugin Everything"), "Deep Glow"),
    ("shadow studio", Some("shadow-studio"), Some("Plugin Everything"), "Shadow Studio 3"),
    ("fast layers", Some("fast-layers"), None, "Fast Layers"),
    ("unmult", Some("unmult"), None, "Unmult"),
    ("uwu2x", Some("uwu2x"), None, "uwu2x"),
    ("x264vfw", Some("x264vfw"), None, "x264vfw"),
    ("color vibrance", Some("color-vibrance"), Some("Video Copilot"), "Color Vibrance"),
    ("fxaa", Some("fxaa"), Some("Plugin Everything"), "FXAA"),
    // «Saber» — только название целиком: иначе совпадёт с чужими словами
    ("=saber", Some("saber"), Some("Video Copilot"), "Saber"),
    // «Flow» — только название целиком: слово встречается в других (Flowframes)
    ("=flow", Some("flow"), None, "Flow"),
];

/// Производители, чьё имя идёт строкой марки над названием продукта.
const BRANDS: &[(&str, &str)] =
    &[("topaz labs", "Topaz Labs"), ("topaz", "Topaz Labs"), ("maxon", "Maxon"), ("red giant", "Red Giant"), ("boris fx", "Boris FX")];

/// Обложка по названию программы (без версии): иконка, марка и название.
pub fn spec_for(title: &str) -> CoverSpec {
    let clean = title.trim();
    let lower = clean.to_lowercase();
    for (needle, key, brand, name) in KNOWN {
        let hit = match needle.strip_prefix('=') {
            Some(exact) => lower == exact,
            None => lower.contains(needle),
        };
        if hit {
            return CoverSpec {
                icon: key.and_then(icon).map(std::borrow::Cow::Borrowed),
                icon_key: key.map(str::to_string),
                brand: brand.map(str::to_string),
                name: (*name).into(),
            };
        }
    }
    for (key, brand) in BRANDS {
        if lower.starts_with(key) {
            let rest = clean[key.len()..].trim().trim_start_matches(|c: char| !c.is_alphanumeric()).trim().to_string();
            if !rest.is_empty() {
                return CoverSpec { icon: None, icon_key: None, brand: Some((*brand).into()), name: rest };
            }
        }
    }
    CoverSpec { icon: None, icon_key: None, brand: None, name: clean.to_string() }
}
// ------------------------------------------------------------------ рисование
//
// Обложка собирается из независимых слоёв (фон, световые ленты, звёзды, плитки, иконка,
// разделитель, строки названия). Клиент двигает каждый слой отдельно; плоская картинка
// для сервера — те же слои, сложенные в покое, так что анимированная обложка в покое
// совпадает с файлом обложки.
//
// Координаты композиции — в кадре 1280×720; слой рисуется сразу в нужном масштабе
// (клиенту хватает половины), а потом обрезается по своему содержимому.

fn white(a: f32) -> Color {
    Color::from_rgba(1.0, 1.0, 1.0, a.clamp(0.0, 1.0)).unwrap()
}

fn gray(v: f32, a: f32) -> Color {
    Color::from_rgba(v, v, v, a.clamp(0.0, 1.0)).unwrap()
}

/// Детерминированный генератор для частиц (xorshift).
struct Rng(u64);

impl Rng {
    fn new(seed: &str) -> Rng {
        let mut h: u64 = 0xcbf29ce484222325;
        for b in seed.bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        Rng(h | 1)
    }
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }
    fn range(&mut self, a: f32, b: f32) -> f32 {
        a + (b - a) * self.next()
    }
}

/// Поле вокруг кадра (в координатах 1280×720): слои рисуются с запасом за краями, чтобы
/// при параллаксе и дрейфе у края не открывался обрезанный конец ленты или звёздного поля.
const PAD: f32 = 48.0;

/// Холст слоя в масштабе `s` (1.0 — кадр 1280×720) с полем `PAD` со всех сторон.
struct Canvas {
    s: f32,
    /// Поле в пикселях холста
    pad: i32,
    w: u32,
    h: u32,
}

impl Canvas {
    fn new(s: f32) -> Canvas {
        let pad = (PAD * s).round() as i32;
        Canvas { s, pad, w: (WIDTH as f32 * s).round() as u32 + 2 * pad as u32, h: (HEIGHT as f32 * s).round() as u32 + 2 * pad as u32 }
    }
    fn layer(&self) -> Pixmap {
        Pixmap::new(self.w, self.h).unwrap()
    }
    /// Перевод координат кадра 1280×720 в пиксели холста
    fn t(&self) -> Transform {
        Transform::from_row(self.s, 0.0, 0.0, self.s, self.pad as f32, self.pad as f32)
    }
    /// Точка кадра 1280×720 в пикселях холста
    fn px(&self, v: f32) -> f32 {
        v * self.s + self.pad as f32
    }
    /// Обрезка слоя по содержимому; координаты — относительно кадра (за полем — отрицательные)
    fn crop(&self, p: Pixmap) -> Option<Layer> {
        crop(p).map(|l| Layer { x: l.x - self.pad, y: l.y - self.pad, ..l })
    }
    /// Радиус размытия в пикселях слоя
    fn r(&self, px: f32) -> usize {
        (px * self.s).round().max(1.0) as usize
    }
}

fn rounded_rect(cx: f32, cy: f32, size: f32, radius: f32) -> Path {
    let (x0, y0) = (cx - size / 2.0, cy - size / 2.0);
    let (x1, y1) = (x0 + size, y0 + size);
    let k = radius * 0.5523;
    let mut pb = PathBuilder::new();
    pb.move_to(x0 + radius, y0);
    pb.line_to(x1 - radius, y0);
    pb.cubic_to(x1 - radius + k, y0, x1, y0 + radius - k, x1, y0 + radius);
    pb.line_to(x1, y1 - radius);
    pb.cubic_to(x1, y1 - radius + k, x1 - radius + k, y1, x1 - radius, y1);
    pb.line_to(x0 + radius, y1);
    pb.cubic_to(x0 + radius - k, y1, x0, y1 - radius + k, x0, y1 - radius);
    pb.line_to(x0, y0 + radius);
    pb.cubic_to(x0, y0 + radius - k, x0 + radius - k, y0, x0 + radius, y0);
    pb.close();
    pb.finish().unwrap()
}

/// Размытие по Гауссу приближённо: три прохода прямоугольного фильтра по обеим осям.
fn blur(p: &mut Pixmap, radius: usize) {
    if radius == 0 {
        return;
    }
    let (w, h) = (p.width() as usize, p.height() as usize);
    let data = p.data_mut();
    let mut tmp = vec![0u8; data.len()];
    for _ in 0..3 {
        box_pass(data, &mut tmp, w, h, radius, true);
        box_pass(&tmp, data, w, h, radius, false);
    }
}

/// Прямоугольник непрозрачного содержимого (x0, y0, x1, y1), пустой растр — None.
fn content_bounds(p: &Pixmap) -> Option<(usize, usize, usize, usize)> {
    let (w, h) = (p.width() as usize, p.height() as usize);
    let data = p.data();
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for y in 0..h {
        let row = &data[y * w * 4..(y + 1) * w * 4];
        let Some(first) = (0..w).find(|&x| row[x * 4 + 3] != 0) else { continue };
        let last = (first..w).rev().find(|&x| row[x * 4 + 3] != 0).unwrap_or(first);
        x0 = x0.min(first);
        x1 = x1.max(last + 1);
        y0 = y0.min(y);
        y1 = y + 1;
    }
    (x0 < x1).then_some((x0, y0, x1, y1))
}

/// То же размытие, но только там, где оно что-то меняет: прямоугольник содержимого плюс
/// 3·r+1 (три прохода прямоугольного фильтра не разносят свет дальше 3·r). Слои обложки —
/// холсты во весь кадр с небольшим пятном (строка текста, плитка, разделитель), и размытие
/// всего холста было основной ценой живой обложки. Результат бит в бит тот же: на границе
/// области исходные пиксели нулевые на всех проходах, у края кадра — тот же край.
fn blur_content(p: &mut Pixmap, radius: usize) {
    if radius == 0 {
        return;
    }
    let Some((x0, y0, x1, y1)) = content_bounds(p) else { return };
    let (w, h) = (p.width() as usize, p.height() as usize);
    let m = 3 * radius + 1;
    let (bx0, by0, bx1, by1) = (x0.saturating_sub(m), y0.saturating_sub(m), (x1 + m).min(w), (y1 + m).min(h));
    let (rw, rh) = (bx1 - bx0, by1 - by0);
    if rw * rh * 10 >= w * h * 9 {
        blur(p, radius);
        return;
    }
    let Some(mut sub) = Pixmap::new(rw as u32, rh as u32) else { return blur(p, radius) };
    {
        let (src, dst) = (p.data(), sub.data_mut());
        for y in 0..rh {
            let from = ((by0 + y) * w + bx0) * 4;
            dst[y * rw * 4..(y + 1) * rw * 4].copy_from_slice(&src[from..from + rw * 4]);
        }
    }
    blur(&mut sub, radius);
    let (src, dst) = (sub.data(), p.data_mut());
    for y in 0..rh {
        let to = ((by0 + y) * w + bx0) * 4;
        dst[to..to + rw * 4].copy_from_slice(&src[y * rw * 4..(y + 1) * rw * 4]);
    }
}

/// Один проход прямоугольного фильтра. Четыре канала пикселя считаются вместе (раньше —
/// четыре отдельных обхода строки); арифметика и округление те же.
fn box_pass(src: &[u8], dst: &mut [u8], w: usize, h: usize, r: usize, horizontal: bool) {
    let (outer, inner) = if horizontal { (h, w) } else { (w, h) };
    let idx = |o: usize, i: usize| if horizontal { (o * w + i) * 4 } else { (i * w + o) * 4 };
    let div = (2 * r + 1) as u32;
    let px = |at: usize| [src[at] as u32, src[at + 1] as u32, src[at + 2] as u32, src[at + 3] as u32];
    for o in 0..outer {
        let mut sum = [0u32; 4];
        for k in 0..=r.min(inner - 1) {
            let p = px(idx(o, k));
            for ch in 0..4 {
                sum[ch] += p[ch];
            }
        }
        let edge = px(idx(o, 0));
        for ch in 0..4 {
            sum[ch] += edge[ch] * r as u32;
        }
        for i in 0..inner {
            let at = idx(o, i);
            for ch in 0..4 {
                dst[at + ch] = (sum[ch] / div) as u8;
            }
            let add = px(idx(o, (i + r + 1).min(inner - 1)));
            let sub = px(idx(o, i.saturating_sub(r)));
            for ch in 0..4 {
                sum[ch] = sum[ch] + add[ch] - sub[ch];
            }
        }
    }
}

/// Слой со своим свечением: размытая копия под ним и сам слой сверху. Свет белый, поэтому
/// обычное наложение такого слоя на тёмный фон даёт то же, что «экран».
fn with_glow(l: Pixmap, radius: usize, strength: f32) -> Pixmap {
    let mut halo = l.clone();
    blur_content(&mut halo, radius);
    let mut out = Pixmap::new(l.width(), l.height()).unwrap();
    let screen = PixmapPaint { opacity: strength.min(1.0), blend_mode: BlendMode::Screen, ..Default::default() };
    out.draw_pixmap(0, 0, halo.as_ref(), &screen, Transform::identity(), None);
    if strength > 1.0 {
        let extra = PixmapPaint { opacity: (strength - 1.0).min(1.0), blend_mode: BlendMode::Screen, ..Default::default() };
        out.draw_pixmap(0, 0, halo.as_ref(), &extra, Transform::identity(), None);
    }
    out.draw_pixmap(0, 0, l.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
    out
}

type P = (f32, f32);

fn curve_between(a: &[P; 4], b: &[P; 4], k: f32) -> [P; 4] {
    std::array::from_fn(|i| (a[i].0 + (b[i].0 - a[i].0) * k, a[i].1 + (b[i].1 - a[i].1) * k))
}

/// Кривая Безье с яркостью, меняющейся вдоль неё (stops: доля длины → яркость).
fn stroke_curve(p: &mut Pixmap, t: Transform, pts: &[P; 4], width: f32, stops: &[(f32, f32)]) {
    let mut pb = PathBuilder::new();
    pb.move_to(pts[0].0, pts[0].1);
    pb.cubic_to(pts[1].0, pts[1].1, pts[2].0, pts[2].1, pts[3].0, pts[3].1);
    let path = pb.finish().unwrap();
    let mut paint = Paint { anti_alias: true, ..Default::default() };
    paint.shader = LinearGradient::new(
        Point::from_xy(pts[0].0, pts[0].1),
        Point::from_xy(pts[3].0, pts[3].1),
        stops.iter().map(|(at, a)| GradientStop::new(*at, white(*a))).collect(),
        SpreadMode::Pad,
        Transform::identity(),
    )
    .unwrap_or(Shader::SolidColor(white(stops[0].1)));
    p.stroke_path(&path, &paint, &Stroke { width, ..Default::default() }, t, None);
}

fn soft_spot(p: &mut Pixmap, t: Transform, at: P, radius: f32, alpha: f32) {
    let mut paint = Paint { anti_alias: true, ..Default::default() };
    paint.shader = RadialGradient::new(
        Point::from_xy(at.0, at.1),
        Point::from_xy(at.0, at.1),
        radius,
        vec![GradientStop::new(0.0, white(alpha)), GradientStop::new(0.35, white(alpha * 0.35)), GradientStop::new(1.0, white(0.0))],
        SpreadMode::Pad,
        Transform::identity(),
    )
    .unwrap();
    if let Some(r) = Rect::from_xywh(at.0 - radius, at.1 - radius, radius * 2.0, radius * 2.0) {
        p.fill_rect(r, &paint, t, None);
    }
}

/// Световая лента: полупрозрачное полотно между двумя кривыми, пучок тонких нитей,
/// яркая кромка и сгусток света на ней — как изгибы света на обложке After Effects.
struct Ribbon {
    edge: [P; 4],
    far: [P; 4],
    strands: usize,
    /// Яркость кромки вдоль ленты (доля длины → яркость)
    glow: &'static [(f32, f32)],
    /// Яркий штрих на кромке: место (0..1), полуширина (доля длины), яркость
    knot: Option<(f32, f32, f32)>,
}

fn draw_ribbon(l: &mut Pixmap, c: &Canvas, r: &Ribbon) {
    let t = c.t();
    let (a, b) = (&r.edge, &r.far);
    // Полотно
    let mut pb = PathBuilder::new();
    pb.move_to(a[0].0, a[0].1);
    pb.cubic_to(a[1].0, a[1].1, a[2].0, a[2].1, a[3].0, a[3].1);
    pb.line_to(b[3].0, b[3].1);
    pb.cubic_to(b[2].0, b[2].1, b[1].0, b[1].1, b[0].0, b[0].1);
    pb.close();
    if let Some(path) = pb.finish() {
        let mut paint = Paint { anti_alias: true, ..Default::default() };
        let peak = r.glow.iter().map(|g| g.1).fold(0.0f32, f32::max);
        paint.shader = LinearGradient::new(
            Point::from_xy(a[0].0, a[0].1),
            Point::from_xy(a[3].0, a[3].1),
            vec![GradientStop::new(0.0, white(0.0)), GradientStop::new(0.55, white(0.07 * peak)), GradientStop::new(1.0, white(0.03 * peak))],
            SpreadMode::Pad,
            Transform::identity(),
        )
        .unwrap();
        l.fill_path(&path, &paint, FillRule::Winding, t, None);
    }
    // Нити: от кромки к дальнему краю всё тусклее
    for k in 1..=r.strands {
        let f = k as f32 / r.strands as f32;
        let curve = curve_between(a, b, f.powf(1.35));
        let fade = (1.0 - f).powf(1.3) * 0.11 + 0.015;
        let stops: Vec<(f32, f32)> = r.glow.iter().map(|(at, v)| (*at, v * fade)).collect();
        stroke_curve(l, t, &curve, 0.75, &stops);
    }
    // Кромка
    stroke_curve(l, t, a, 2.3, r.glow);
    // Штрих света вдоль кромки: толстый и мягкий снаружи, тонкий и яркий внутри
    if let Some((at, spread, alpha)) = r.knot {
        let peak = |a: f32, s: f32| [(0.0, 0.0), ((at - s).max(0.001), 0.0), (at, a), ((at + s).min(0.999), 0.0), (1.0, 0.0)];
        stroke_curve(l, t, a, 7.0, &peak(alpha * 0.35, spread * 1.6));
        stroke_curve(l, t, a, 3.2, &peak(alpha, spread));
    }
}

/// Текст в маску покрытия; возвращает ширину строки (в пикселях слоя).
fn draw_text(p: &mut Pixmap, font: &FontRef, size: f32, x: f32, baseline: f32, text: &str, alpha: f32) -> f32 {
    let scaled = font.as_scaled(PxScale::from(size));
    let mut mask = Mask::new(p.width(), p.height()).unwrap();
    let (mw, mh) = (p.width() as i32, p.height() as i32);
    let mut caret = x;
    let mut prev = None;
    for c in text.chars() {
        let id = scaled.glyph_id(c);
        if let Some(pid) = prev {
            caret += scaled.kern(pid, id);
        }
        let glyph = id.with_scale_and_position(size, ab_glyph::point(caret, baseline));
        caret += scaled.h_advance(id);
        prev = Some(id);
        if let Some(og) = font.outline_glyph(glyph) {
            let b = og.px_bounds();
            let data = mask.data_mut();
            og.draw(|gx, gy, cov| {
                let (px, py) = (b.min.x as i32 + gx as i32, b.min.y as i32 + gy as i32);
                if px >= 0 && py >= 0 && px < mw && py < mh {
                    let i = (py * mw + px) as usize;
                    data[i] = data[i].max((cov.clamp(0.0, 1.0) * 255.0) as u8);
                }
            });
        }
    }
    let mut paint = Paint::default();
    paint.set_color(white(alpha));
    p.fill_rect(Rect::from_xywh(0.0, 0.0, p.width() as f32, p.height() as f32).unwrap(), &paint, Transform::identity(), Some(&mask));
    caret - x
}

fn text_width(font: &FontRef, size: f32, text: &str) -> f32 {
    let scaled = font.as_scaled(PxScale::from(size));
    let mut w = 0.0;
    let mut prev = None;
    for c in text.chars() {
        let id = scaled.glyph_id(c);
        if let Some(pid) = prev {
            w += scaled.kern(pid, id);
        }
        w += scaled.h_advance(id);
        prev = Some(id);
    }
    w
}

/// Строки названия: в одну, если влезает крупно, иначе в две по словам.
fn layout_name(font: &FontRef, name: &str, max_width: f32) -> (Vec<String>, f32) {
    for size in [110.0f32, 104.0, 96.0, 90.0, 84.0, 78.0, 72.0] {
        if text_width(font, size, name) <= max_width {
            return (vec![name.to_string()], size);
        }
    }
    let ws: Vec<&str> = name.split_whitespace().collect();
    if ws.len() > 1 {
        // Разрез, при котором самая длинная строка короче всего
        let mut best: Option<(f32, String, String)> = None;
        for cut in 1..ws.len() {
            let (a, b) = (ws[..cut].join(" "), ws[cut..].join(" "));
            let longest = text_width(font, 100.0, &a).max(text_width(font, 100.0, &b));
            if best.as_ref().is_none_or(|(l, _, _)| longest < *l) {
                best = Some((longest, a, b));
            }
        }
        let (longest, a, b) = best.unwrap();
        let size = (max_width / longest * 100.0).min(80.0);
        return (vec![a, b], size);
    }
    let size = (max_width / text_width(font, 100.0, name) * 100.0).min(72.0);
    (vec![name.to_string()], size)
}

// ------------------------------------------------------------------ слои

/// Слой композиции: картинка и её левый верхний угол в пикселях кадра (в масштабе слоёв).
#[derive(Clone)]
pub struct Layer {
    pub pixmap: Pixmap,
    pub x: i32,
    pub y: i32,
}

/// След лапы: центр, размер (пикселей кадра 1280×720 на единицу `PAW_PARTS`) и курс в
/// градусах по часовой (0 — пальцы вверх).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Paw {
    pub x: f32,
    pub y: f32,
    pub size: f32,
    pub angle: f32,
}

/// Сторона квадрата картинки следа (в координатах 1280×720) при размере `PAW_SIZE`.
pub const PAW_BOX: f32 = 44.0;
pub const PAW_SIZE: f32 = 16.0;

/// След лапы из эллипсов (cx, cy, rx, ry, поворот°) в единицах размера, центр — (0, 0),
/// пальцы вверх. Подушечка — два эллипса, пальцы — четыре; всё вместе в круге радиусом 0.8.
/// Ту же фигуру рисуют обложки, фон окна и шейдер фона.
pub const PAW_PARTS: [(f32, f32, f32, f32, f32); 6] = [
    (0.0, 0.42, 0.44, 0.30, 0.0),
    (0.0, 0.25, 0.28, 0.24, 0.0),
    (-0.20, -0.36, 0.15, 0.205, -8.0),
    (0.20, -0.36, 0.15, 0.205, 8.0),
    (-0.52, -0.08, 0.13, 0.18, -32.0),
    (0.52, -0.08, 0.13, 0.18, 32.0),
];

/// Контур следа (объединение эллипсов, заливать Winding) с переводом `t` из единиц следа.
pub fn paw_path(t: Transform) -> Option<Path> {
    let mut pb = PathBuilder::new();
    for (cx, cy, rx, ry, deg) in PAW_PARTS {
        let oval = PathBuilder::from_oval(Rect::from_xywh(-rx, -ry, rx * 2.0, ry * 2.0)?)?;
        pb.push_path(&oval.transform(Transform::from_translate(cx, cy).pre_rotate(deg))?);
    }
    pb.finish()?.transform(t)
}

/// Все слои обложки, снизу вверх. Нет иконки — нет плиток, разделителя и иконки.
pub struct CoverLayers {
    pub scale: f32,
    pub width: u32,
    pub height: u32,
    /// Свет за плиткой: мягкое пятно на чёрном
    pub glow: Option<Layer>,
    /// Дальние тонкие дуги
    pub far: Option<Layer>,
    /// Световые ленты: правая верхняя, левая нижняя, правая нижняя
    pub ribbons: Vec<Layer>,
    pub paw_field: Option<Layer>,
    /// Картинка одного следа (размер `PAW_SIZE`, квадрат `PAW_BOX`, пальцы вверх)
    pub paw: Pixmap,
    pub paws: Vec<Paw>,
    pub tile_back: Option<Layer>,
    pub halo: Option<Layer>,
    pub tile: Option<Layer>,
    pub glyph: Option<Layer>,
    pub rim: Option<Layer>,
    pub divider: Option<Layer>,
    pub brand: Option<Layer>,
    pub lines: Vec<Layer>,
    /// Центр передней плитки (ось наклона иконки), координаты 1280×720
    pub icon_center: P,
}

/// Фон кадра под всеми слоями.
pub const BASE: u8 = 3;

/// Обрезка слоя по содержимому (с полем в пиксель).
fn crop(p: Pixmap) -> Option<Layer> {
    let (w, h) = (p.width() as i32, p.height() as i32);
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, -1, -1);
    for (i, px) in p.pixels().iter().enumerate() {
        if px.alpha() > 1 {
            let (x, y) = (i as i32 % w, i as i32 / w);
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
    }
    if x1 < x0 {
        return None;
    }
    let (x0, y0) = ((x0 - 1).max(0), (y0 - 1).max(0));
    let (x1, y1) = ((x1 + 1).min(w - 1), (y1 + 1).min(h - 1));
    let rect = tiny_skia::IntRect::from_xywh(x0, y0, (x1 - x0 + 1) as u32, (y1 - y0 + 1) as u32)?;
    Some(Layer { pixmap: p.clone_rect(rect)?, x: x0, y: y0 })
}

/// Геометрия плиток: передняя (центр, сторона, наклон) и задняя пластина.
const TILE: (f32, f32, f32) = (322.0, 362.0, 316.0);
const TILE_ANGLE: f32 = -6.0;
/// Сдвиг плитки по горизонтали на единицу высоты: правое ребро «ближе», как на эталоне,
/// где плитка развёрнута к зрителю в перспективе (аффинное приближение).
const TILE_SKEW: f32 = 0.12;

/// Положение передней плитки: поворот и сдвиг вокруг её центра (в координатах кадра).
fn tile_local() -> Transform {
    let (cx, cy, _) = TILE;
    let skew = Transform::from_row(1.0, 0.0, TILE_SKEW, 1.0, -TILE_SKEW * cy, 0.0);
    Transform::from_rotate_at(TILE_ANGLE, cx, cy).pre_concat(skew)
}

/// Передняя плитка с толщиной: ребро (смещённая копия) и лицевая грань.
fn front_tile_layers(c: &Canvas) -> (Pixmap, Pixmap, Pixmap, Transform) {
    let (cx, cy, size) = TILE;
    let t = c.t().pre_concat(tile_local());
    let face = rounded_rect(cx, cy, size, 48.0);

    // Ореол вокруг плитки — отдельный слой: его яркость живёт своей жизнью
    let mut halo = c.layer();
    let mut hp = Paint { anti_alias: true, ..Default::default() };
    hp.set_color(white(0.8));
    halo.stroke_path(&face, &hp, &Stroke { width: 6.0, ..Default::default() }, t, None);
    blur_content(&mut halo, c.r(12.0));

    let mut tile = c.layer();
    // Ребро: та же плитка, сдвинутая вниз-влево, — видна толщина стекла
    let side = rounded_rect(cx - 7.0, cy + 9.0, size, 48.0);
    let mut fill = Paint { anti_alias: true, ..Default::default() };
    fill.set_color(gray(0.05, 1.0));
    tile.fill_path(&side, &fill, FillRule::Winding, t, None);
    let mut edge = Paint { anti_alias: true, ..Default::default() };
    edge.shader = LinearGradient::new(
        Point::from_xy(cx - size / 2.0, cy + size / 2.0),
        Point::from_xy(cx + size / 2.0, cy - size / 2.0),
        vec![GradientStop::new(0.0, white(0.85)), GradientStop::new(0.5, white(0.3)), GradientStop::new(1.0, white(0.1))],
        SpreadMode::Pad,
        Transform::identity(),
    )
    .unwrap();
    tile.stroke_path(&side, &edge, &Stroke { width: 1.6, ..Default::default() }, t, None);
    // Лицевая грань: тёмное стекло с бликом сверху-слева
    fill.shader = LinearGradient::new(
        Point::from_xy(cx - size / 2.0, cy - size / 2.0),
        Point::from_xy(cx + size / 2.0, cy + size / 2.0),
        vec![GradientStop::new(0.0, gray(0.15, 1.0)), GradientStop::new(0.45, gray(0.05, 1.0)), GradientStop::new(1.0, gray(0.02, 1.0))],
        SpreadMode::Pad,
        Transform::identity(),
    )
    .unwrap();
    tile.fill_path(&face, &fill, FillRule::Winding, t, None);

    // Кромка лицевой грани: ярче сверху-слева и снизу-справа, гаснет посередине
    let mut rim = c.layer();
    edge.shader = LinearGradient::new(
        Point::from_xy(cx - size / 2.0, cy - size / 2.0),
        Point::from_xy(cx + size / 2.0, cy + size / 2.0),
        vec![GradientStop::new(0.0, white(1.0)), GradientStop::new(0.45, white(0.45)), GradientStop::new(1.0, white(0.9))],
        SpreadMode::Pad,
        Transform::identity(),
    )
    .unwrap();
    rim.stroke_path(&face, &edge, &Stroke { width: 2.4, ..Default::default() }, t, None);
    // Блики на кромке, как на эталоне: верхний левый угол и нижняя часть правого ребра
    let corner = |x: f32, y: f32| {
        let mut p = [Point::from_xy(x, y)];
        t.map_points(&mut p);
        (p[0].x, p[0].y)
    };
    for (x, y, len, alpha) in [(cx - size / 2.0 + 10.0, cy - size / 2.0 + 10.0, 120.0, 0.9), (cx + size / 2.0, cy + size * 0.18, 150.0, 0.55)] {
        let (px, py) = corner(x, y);
        let mut sp = Paint { anti_alias: true, ..Default::default() };
        sp.shader = RadialGradient::new(
            Point::from_xy(px, py),
            Point::from_xy(px, py),
            len * c.s * 0.5,
            vec![GradientStop::new(0.0, white(alpha)), GradientStop::new(1.0, white(0.0))],
            SpreadMode::Pad,
            Transform::identity(),
        )
        .unwrap();
        let mut mask = Mask::new(c.w, c.h).unwrap();
        mask.fill_path(&face, FillRule::Winding, true, t);
        let mut inner = Mask::new(c.w, c.h).unwrap();
        inner.fill_path(&face, FillRule::Winding, true, t.pre_concat(Transform::from_row(0.982, 0.0, 0.0, 0.982, cx * 0.018, cy * 0.018)));
        // Только узкая полоска у края грани
        let mut band = c.layer();
        band.fill_rect(Rect::from_xywh(0.0, 0.0, c.w as f32, c.h as f32).unwrap(), &sp, Transform::identity(), Some(&mask));
        band.apply_mask(&invert(&inner));
        rim.draw_pixmap(0, 0, band.as_ref(), &PixmapPaint { blend_mode: BlendMode::Plus, ..Default::default() }, Transform::identity(), None);
    }
    let rim = with_glow(rim, c.r(3.0), 0.7);
    (halo, tile, rim, t)
}

fn invert(m: &Mask) -> Mask {
    let mut out = m.clone();
    for v in out.data_mut() {
        *v = 255 - *v;
    }
    out
}

/// Задняя стеклянная пластина: сильнее наклонена и чуть «уходит» в глубину (скос).
fn back_tile_layer(c: &Canvas) -> Pixmap {
    let (cx, cy, size) = TILE;
    let (bx, by) = (cx - 64.0, cy - 34.0);
    let local = Transform::from_rotate_at(-13.0, bx, by).pre_concat(Transform::from_row(1.0, 0.0, -0.12, 0.96, 0.12 * by, 0.04 * by));
    let t = c.t().pre_concat(local);
    let plate = rounded_rect(bx, by, size * 1.02, 50.0);
    let mut l = c.layer();
    let mut fill = Paint { anti_alias: true, ..Default::default() };
    fill.shader = LinearGradient::new(
        Point::from_xy(bx - size / 2.0, by - size / 2.0),
        Point::from_xy(bx + size / 2.0, by + size / 2.0),
        vec![GradientStop::new(0.0, white(0.07)), GradientStop::new(1.0, white(0.015))],
        SpreadMode::Pad,
        Transform::identity(),
    )
    .unwrap();
    l.fill_path(&plate, &fill, FillRule::Winding, t, None);
    let mut edge = Paint { anti_alias: true, ..Default::default() };
    edge.shader = LinearGradient::new(
        Point::from_xy(bx - size / 2.0, by - size / 2.0),
        Point::from_xy(bx + size / 2.0, by + size / 2.0),
        vec![GradientStop::new(0.0, white(0.55)), GradientStop::new(0.6, white(0.16)), GradientStop::new(1.0, white(0.3))],
        SpreadMode::Pad,
        Transform::identity(),
    )
    .unwrap();
    l.stroke_path(&plate, &edge, &Stroke { width: 1.5, ..Default::default() }, t, None);
    with_glow(l, c.r(4.0), 0.5)
}

/// Иконка в передней плитке, со своим свечением.
fn glyph_layer(c: &Canvas, icon_png: &[u8]) -> Option<Pixmap> {
    let (cx, cy, size) = TILE;
    let icon = prepare_icon(icon_png, (size * c.s).round() as u32)?;
    let (iw, ih) = (icon.pixmap.width() as f32 / c.s, icon.pixmap.height() as f32 / c.s);
    // Знак лежит на грани плитки и наклоняется вместе с ней
    let place = c.t().pre_concat(tile_local()).pre_translate(cx - iw / 2.0, cy - ih / 2.0).pre_scale(1.0 / c.s, 1.0 / c.s);
    let mut art = c.layer();
    let mut clip = Mask::new(c.w, c.h).unwrap();
    clip.fill_path(&rounded_rect(cx, cy, size, 48.0), FillRule::Winding, true, c.t().pre_concat(tile_local()));
    let quality = PixmapPaint { quality: tiny_skia::FilterQuality::Bicubic, ..Default::default() };
    art.draw_pixmap(0, 0, icon.pixmap.as_ref(), &quality, place, if icon.full || icon.glyph { Some(&clip) } else { None });
    // Свечение слабое, как на эталоне: знак остаётся чётким
    Some(with_glow(art, c.r(6.0), if icon.glyph { 0.16 } else { 0.12 }))
}

/// Свет за плиткой и слабый отсвет справа сверху.
fn glow_layer(c: &Canvas) -> Pixmap {
    let mut l = c.layer();
    let t = c.t();
    let mut paint = Paint { anti_alias: true, ..Default::default() };
    paint.shader = RadialGradient::new(
        Point::from_xy(330.0, 360.0),
        Point::from_xy(330.0, 360.0),
        540.0,
        vec![GradientStop::new(0.0, white(0.1)), GradientStop::new(0.55, white(0.03)), GradientStop::new(1.0, white(0.0))],
        SpreadMode::Pad,
        Transform::identity(),
    )
    .unwrap();
    l.fill_rect(Rect::from_xywh(-PAD, -PAD, WIDTH as f32 + 2.0 * PAD, HEIGHT as f32 + 2.0 * PAD).unwrap(), &paint, t, None);
    soft_spot(&mut l, t, (1080.0, 120.0), 360.0, 0.035);
    l
}

/// Три световые ленты композиции (одна на всю коллекцию, как на обложке After Effects).
fn ribbons() -> [Ribbon; 3] {
    [
        // Правая верхняя: падает от верхнего края к правому; нити сходятся вверху и
        // расходятся веером к правому краю, на изгибе — яркий штрих
        Ribbon {
            edge: [(790.0, -12.0), (925.0, 78.0), (1060.0, 150.0), (1292.0, 192.0)],
            far: [(805.0, -12.0), (990.0, 8.0), (1150.0, 34.0), (1292.0, 66.0)],
            strands: 6,
            glow: &[(0.0, 0.05), (0.4, 0.5), (0.68, 1.0), (1.0, 0.7)],
            knot: Some((0.66, 0.16, 1.0)),
        },
        // Левая нижняя: выходит из левого края и уходит под угол плитки
        Ribbon {
            edge: [(-14.0, 428.0), (70.0, 466.0), (150.0, 506.0), (262.0, 562.0)],
            far: [(-14.0, 452.0), (110.0, 548.0), (250.0, 650.0), (380.0, 742.0)],
            strands: 5,
            glow: &[(0.0, 0.25), (0.55, 0.95), (1.0, 0.3)],
            knot: Some((0.55, 0.18, 0.8)),
        },
        // Правая нижняя: поднимается от нижнего края к правому; нити сходятся у правого
        // края и расходятся книзу, яркий штрих в нижней трети
        Ribbon {
            edge: [(760.0, 742.0), (900.0, 660.0), (1080.0, 560.0), (1292.0, 462.0)],
            far: [(540.0, 742.0), (770.0, 640.0), (1020.0, 534.0), (1292.0, 470.0)],
            strands: 6,
            glow: &[(0.0, 0.0), (0.25, 0.75), (0.4, 1.0), (1.0, 0.5)],
            knot: Some((0.36, 0.16, 1.0)),
        },
    ]
}

fn far_layer(c: &Canvas) -> Pixmap {
    let mut l = c.layer();
    let t = c.t();
    // (опорные точки, толщина, яркость вдоль дуги)
    type Arc = ([P; 4], f32, &'static [(f32, f32)]);
    let arcs: [Arc; 4] = [
        // Большая дуга вокруг плитки слева
        ([(-20.0, 200.0), (70.0, 380.0), (150.0, 590.0), (270.0, 742.0)], 0.9, &[(0.0, 0.0), (0.5, 0.28), (1.0, 0.05)]),
        // Дуга у правого края
        ([(1110.0, -20.0), (1205.0, 140.0), (1262.0, 300.0), (1292.0, 400.0)], 0.8, &[(0.0, 0.05), (0.5, 0.22), (1.0, 0.0)]),
        // Тонкая линия под верхней лентой
        ([(680.0, -12.0), (900.0, 80.0), (1080.0, 230.0), (1292.0, 300.0)], 0.7, &[(0.0, 0.0), (0.6, 0.18), (1.0, 0.06)]),
        // Слабая линия над нижней лентой
        ([(430.0, 742.0), (700.0, 640.0), (980.0, 540.0), (1292.0, 500.0)], 0.7, &[(0.0, 0.0), (0.5, 0.14), (1.0, 0.04)]),
    ];
    for (pts, width, stops) in arcs {
        stroke_curve(&mut l, t, &pts, width, stops);
    }
    with_glow(l, c.r(3.0), 0.6)
}

fn paw_field_layer(c: &Canvas, rng: &mut Rng) -> Pixmap {
    let (w, h) = (WIDTH as f32, HEIGHT as f32);
    let mut l = c.layer();
    let mut dot = Paint { anti_alias: true, ..Default::default() };
    // редкие матовые следы вне текста и логотипа
    for _ in 0..18 {
        let (x, y) = (rng.range(-PAD, w + PAD), rng.range(-PAD, h + PAD));
        if (120.0..1240.0).contains(&x) && (210.0..540.0).contains(&y) {
            continue;
        }
        let r = rng.range(7.0, 12.0);
        dot.set_color(white(rng.range(0.08, 0.18)));
        if let Some(path) = paw_path(Transform::from_translate(x, y).pre_rotate(rng.range(-45.0, 70.0)).pre_scale(r, r)) {
            l.fill_path(&path, &dot, FillRule::Winding, c.t(), None);
        }
    }
    with_glow(l, c.r(2.0), 0.6)
}

/// Картинка одного следа: матовый светлый отпечаток, к краям темнее, с мягким свечением.
fn paw_image(s: f32) -> Pixmap {
    let px = (PAW_BOX * s).round().max(8.0) as u32;
    let k = px as f32 / PAW_BOX;
    let mut l = Pixmap::new(px, px).unwrap();
    let c = PAW_BOX / 2.0;
    let t = Transform::from_scale(k, k);
    let mut paint = Paint { anti_alias: true, ..Default::default() };
    paint.shader = RadialGradient::new(
        Point::from_xy(c, c + 0.2 * PAW_SIZE),
        Point::from_xy(c, c + 0.2 * PAW_SIZE),
        PAW_SIZE,
        vec![GradientStop::new(0.0, white(0.82)), GradientStop::new(1.0, white(0.42))],
        SpreadMode::Pad,
        Transform::identity(),
    )
    .unwrap();
    if let Some(path) = paw_path(Transform::from_translate(c, c).pre_scale(PAW_SIZE, PAW_SIZE)) {
        l.fill_path(&path, &paint, FillRule::Winding, t, None);
    }
    with_glow(l, (3.0 * k).round().max(1.0) as usize, 0.6)
}

/// Короткая тропинка следов: шаги по очереди слева и справа от линии курса.
fn trail(start: P, heading: f32, steps: usize, stride: f32, size: f32) -> impl Iterator<Item = Paw> {
    let a = heading.to_radians();
    let (dir, side) = ((a.sin(), -a.cos()), (a.cos(), a.sin()));
    (0..steps).map(move |i| {
        let (along, off) = (i as f32 * stride, if i % 2 == 0 { 0.32 } else { -0.32 } * stride);
        Paw { x: start.0 + dir.0 * along + side.0 * off, y: start.1 + dir.1 * along + side.1 * off, size, angle: heading }
    })
}

/// Все слои обложки в масштабе `scale` (1.0 — кадр 1280×720).
pub fn render_layers(spec: &CoverSpec, scale: f32) -> CoverLayers {
    let bold = FontRef::try_from_slice(BOLD).expect("шрифт Montserrat Bold");
    let medium = FontRef::try_from_slice(MEDIUM).expect("шрифт Montserrat Medium");
    let c = Canvas::new(scale);
    let mut rng = Rng::new(&format!("{}|{}", spec.brand.as_deref().unwrap_or(""), spec.name));

    let glow = c.crop(glow_layer(&c));
    let far = c.crop(far_layer(&c));
    let ribbons = ribbons()
        .iter()
        .filter_map(|r| {
            let mut l = c.layer();
            draw_ribbon(&mut l, &c, r);
            c.crop(with_glow(l, c.r(7.0), 1.5))
        })
        .collect();
    let paw_field = c.crop(paw_field_layer(&c, &mut rng));
    // Тропинка внизу под названием и два отдельных следа по углам
    let mut paws: Vec<Paw> = trail((536.0, 670.0), 64.0, 3, 58.0, 18.0).collect();
    paws.push(Paw { x: 106.0, y: 88.0, size: 21.0, angle: 35.0 });
    paws.push(Paw { x: rng.range(830.0, 920.0), y: rng.range(134.0, 166.0), size: 16.0, angle: 72.0 });

    // Плитки и настоящая иконка — только если иконка есть
    let glyph = spec.icon.as_deref().and_then(|png| glyph_layer(&c, png)).and_then(|p| c.crop(p));
    let (mut tile_back, mut halo, mut tile, mut rim, mut divider) = (None, None, None, None, None);
    if glyph.is_some() {
        tile_back = c.crop(back_tile_layer(&c));
        let (h, t, r, _) = front_tile_layers(&c);
        halo = c.crop(h);
        tile = c.crop(t);
        rim = c.crop(r);
        // Разделитель между иконкой и названием
        let mut line = c.layer();
        let mut lp = Paint { anti_alias: true, ..Default::default() };
        lp.shader = LinearGradient::new(
            Point::from_xy(0.0, 232.0),
            Point::from_xy(0.0, 492.0),
            vec![GradientStop::new(0.0, white(0.0)), GradientStop::new(0.5, white(0.9)), GradientStop::new(1.0, white(0.0))],
            SpreadMode::Pad,
            Transform::identity(),
        )
        .unwrap();
        line.fill_rect(Rect::from_xywh(529.0, 232.0, 1.6, 260.0).unwrap(), &lp, c.t(), None);
        divider = c.crop(with_glow(line, c.r(4.0), 0.8));
    }

    // Марка и название: каждая строка — свой слой. Без иконки название занимает её место.
    let text_x = if glyph.is_some() { 580.0 } else { 120.0 };
    let max_w = WIDTH as f32 - text_x - 44.0;
    let (lines, name_size) = layout_name(&bold, &spec.name, max_w);
    let line_gap = name_size * 1.08;
    let brand_size = 62.0;
    let block = if spec.brand.is_some() { brand_size * 1.1 } else { 0.0 } + line_gap * lines.len() as f32;
    // Блок текста чуть выше центра, как на эталоне
    let top = 330.0 - block / 2.0;
    let mut baseline = top;
    let s = c.s;
    let mut brand = None;
    if let Some(b) = &spec.brand {
        baseline += brand_size;
        let mut l = c.layer();
        draw_text(&mut l, &medium, brand_size * s, c.px(text_x + 2.0), c.px(baseline), b, 0.92);
        brand = c.crop(with_glow(l, c.r(6.0), 0.1));
        baseline += brand_size * 0.1;
    }
    let mut line_layers = vec![];
    for line in &lines {
        baseline += line_gap * 0.92;
        let mut l = c.layer();
        draw_text(&mut l, &bold, name_size * s, c.px(text_x), c.px(baseline), line, 1.0);
        if let Some(layer) = c.crop(with_glow(l, c.r(8.0), 0.14)) {
            line_layers.push(layer);
        }
        baseline += line_gap * 0.08;
    }

    CoverLayers {
        scale,
        width: (WIDTH as f32 * scale).round() as u32,
        height: (HEIGHT as f32 * scale).round() as u32,
        glow,
        far,
        ribbons,
        paw_field,
        paw: paw_image(scale * 2.0),
        paws,
        tile_back,
        halo,
        tile,
        glyph,
        rim,
        divider,
        brand,
        lines: line_layers,
        icon_center: (TILE.0, TILE.1),
    }
}

impl CoverLayers {
    /// Слои снизу вверх; крупные следы рисуются после фоновых лапок.
    pub fn below_paws(&self) -> impl Iterator<Item = &Layer> {
        self.glow.iter().chain(self.far.iter()).chain(self.ribbons.iter()).chain(self.paw_field.iter())
    }
    pub fn above_paws(&self) -> impl Iterator<Item = &Layer> {
        self.tile_back
            .iter()
            .chain(self.halo.iter())
            .chain(self.tile.iter())
            .chain(self.glyph.iter())
            .chain(self.rim.iter())
            .chain(self.divider.iter())
            .chain(self.brand.iter())
            .chain(self.lines.iter())
    }

    /// Обложка в покое: все слои на своих местах, одна картинка.
    pub fn compose(&self) -> Pixmap {
        let mut img = Pixmap::new(self.width, self.height).unwrap();
        img.fill(Color::from_rgba8(BASE, BASE, BASE, 255));
        let normal = PixmapPaint::default();
        for l in self.below_paws() {
            img.draw_pixmap(l.x, l.y, l.pixmap.as_ref(), &normal, Transform::identity(), None);
        }
        let smooth = PixmapPaint { quality: tiny_skia::FilterQuality::Bicubic, ..Default::default() };
        for p in &self.paws {
            let side = PAW_BOX * p.size / PAW_SIZE * self.scale;
            let k = side / self.paw.width() as f32;
            let half = self.paw.width() as f32 / 2.0;
            let t = Transform::from_translate(p.x * self.scale, p.y * self.scale).pre_rotate(p.angle).pre_scale(k, k).pre_translate(-half, -half);
            img.draw_pixmap(0, 0, self.paw.as_ref(), &smooth, t, None);
        }
        for l in self.above_paws() {
            img.draw_pixmap(l.x, l.y, l.pixmap.as_ref(), &normal, Transform::identity(), None);
        }
        img
    }
}

/// Рисует обложку (RGBA, без прозрачности) — сложенные в покое слои.
pub fn render(spec: &CoverSpec) -> Pixmap {
    render_layers(spec, 1.0).compose()
}

/// JPEG в оттенках серого: обложка чёрно-белая, так файл меньше и без цветных артефактов.
pub fn encode_jpeg(p: &Pixmap, quality: u8) -> Vec<u8> {
    let luma: Vec<u8> = p
        .data()
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
        .map(|(i, px)| {
            let y = 0.2126 * px[0] as f32 + 0.7152 * px[1] as f32 + 0.0722 * px[2] as f32;
            // Лёгкий шум против полос на тёмных градиентах
            let noise = (((i as u32).wrapping_mul(2654435761) >> 28) as f32 - 7.5) * 0.12;
            (y + noise).round().clamp(0.0, 255.0) as u8
        })
        .collect();
    let mut out = vec![];
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality).encode(&luma, p.width(), p.height(), image::ExtendedColorType::L8).expect("JPEG");
    out
}

/// Пиксели без умножения на прозрачность (RGBA8) — для PNG и интерфейса.
pub fn straight_rgba(p: &Pixmap) -> Vec<u8> {
    p.pixels()
        .iter()
        .flat_map(|px| {
            let c = px.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect()
}

/// PNG с прозрачностью (проверка слоёв глазами).
pub fn encode_png(p: &Pixmap) -> Vec<u8> {
    let mut out = vec![];
    image::codecs::png::PngEncoder::new(&mut out).write_image(&straight_rgba(p), p.width(), p.height(), image::ExtendedColorType::Rgba8).expect("PNG");
    out
}

/// Готовая обложка для программы с таким названием.
pub fn cover_jpeg(title: &str) -> Vec<u8> {
    encode_jpeg(&render(&spec_for(title)), 90)
}

/// Похоже ли на обложку, созданную `cover_jpeg`: JPEG в оттенках серого 1280×720.
/// Загруженные владельцем картинки (цветные, другого размера, PNG) так не выглядят.
pub fn looks_generated(bytes: &[u8]) -> bool {
    if !bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return false;
    }
    let Ok(decoder) = image::codecs::jpeg::JpegDecoder::new(std::io::Cursor::new(bytes)) else { return false };
    use image::ImageDecoder;
    decoder.dimensions() == (WIDTH, HEIGHT) && decoder.color_type() == image::ColorType::L8
}

/// Обложка в фирменном стиле, но сделанная не `cover_jpeg` (эталон After Effects — PNG
/// другого размера): 16:9, оттенки серого, тёмный фон. Такая обложка программы, у которой
/// есть знак, показывается живой сценой генератора, как остальные; цветные и любые другие
/// загруженные картинки — как есть. `rgba` — декодированные пиксели (по 4 байта).
pub fn looks_in_style(rgba: &[u8], width: u32, height: u32) -> bool {
    if width < 320 || height < 180 || rgba.len() < (width as usize) * (height as usize) * 4 {
        return false;
    }
    let ratio = width as f32 / height as f32;
    if (ratio - 16.0 / 9.0).abs() > 16.0 / 9.0 * 0.03 {
        return false;
    }
    // Сетка 64×36 точек: цвет — хоть немного заметный оттенок, яркость — средняя
    let (mut colored, mut total, mut light) = (0u32, 0u32, 0f32);
    for gy in 0..36u32 {
        for gx in 0..64u32 {
            let (x, y) = (gx * width / 64 + width / 128, gy * height / 36 + height / 72);
            let i = ((y * width + x) * 4) as usize;
            let (r, g, b) = (rgba[i] as i32, rgba[i + 1] as i32, rgba[i + 2] as i32);
            if (r - g).abs().max((g - b).abs()).max((r - b).abs()) > 12 {
                colored += 1;
            }
            light += (r + g + b) as f32 / (3.0 * 255.0);
            total += 1;
        }
    }
    colored * 200 <= total && light / (total as f32) < 0.3
}

/// Иконка, подготовленная к обложке: монохромный слой размером с плитку.
pub struct PreparedIcon {
    pixmap: Pixmap,
    /// Знак на однотонной плитке (Ae, Ps, Topaz): рисуется белым знаком на нашем стекле.
    glyph: bool,
    /// Непрозрачный квадрат (Flowframes): обрезается по форме плитки.
    full: bool,
}

fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Разбор иконки: плитка-знак (однотонный фон + знак) или рисунок. Цвет уходит, форма
/// и пропорции остаются: обложки коллекции чёрно-белые, как эталон After Effects.
pub fn prepare_icon(png: &[u8], size: u32) -> Option<PreparedIcon> {
    let img = image::load_from_memory(png).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    // Границы по непрозрачным пикселям: поля вокруг значка не уменьшают его
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for (x, y, p) in img.enumerate_pixels() {
        if p[3] > 16 {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
    }
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let crop = image::imageops::crop_imm(&img, x0, y0, x1 - x0 + 1, y1 - y0 + 1).to_image();
    let (cw, ch) = crop.dimensions();
    let opaque: Vec<&image::Rgba<u8>> = crop.pixels().filter(|p| p[3] > 200).collect();
    let coverage = opaque.len() as f32 / (cw * ch) as f32;
    // Самый частый цвет непрозрачной части
    let mut bins = std::collections::HashMap::<(u8, u8, u8), (u32, [u64; 3])>::new();
    for p in &opaque {
        let e = bins.entry((p[0] >> 4, p[1] >> 4, p[2] >> 4)).or_insert((0, [0; 3]));
        e.0 += 1;
        for c in 0..3 {
            e.1[c] += p[c] as u64;
        }
    }
    let (top_count, sums) = bins.values().max_by_key(|(n, _)| *n).copied().unwrap_or((0, [0; 3]));
    let share = top_count as f32 / opaque.len().max(1) as f32;
    let bg = [0, 1, 2].map(|c| sums[c] as f32 / top_count.max(1) as f32);
    let corner = crop.get_pixel(1, 1)[3] > 200 && crop.get_pixel(cw - 2, ch - 2)[3] > 200;
    // Плитка со знаком — когда кроме цвета плитки есть второй цвет (сам знак); однотонная
    // плотная форма (щит Universe) — это знак целиком, а не фон
    let glyph = coverage > 0.78 && share > 0.40 && share < 0.95;
    let full = !glyph && coverage > 0.95 && corner;
    // Однотонный знак без своей плитки (Red Giant, Maxon, RE:): у него нет перепада яркости,
    // и выравнивание уровней увело бы его в чёрное — такой знак рисуется белым
    let spread = {
        let l: Vec<f32> = opaque.iter().map(|p| (0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32) / 255.0).collect();
        let (mn, mx) = l.iter().fold((1.0f32, 0.0f32), |(a, b), &v| (a.min(v), b.max(v)));
        mx - mn
    };
    let mark = !glyph && !full && spread < 0.12;
    // Рисунок без своей плитки ставится внутрь нашей с полями; знак — как буквы эталона
    let target = if glyph || full {
        size
    } else if mark && cw as f32 > ch as f32 * 1.6 {
        // Надпись (Flow): по ширине плитки, иначе она слишком мелкая
        (size as f32 * 0.74) as u32
    } else if mark {
        (size as f32 * 0.64) as u32
    } else {
        (size as f32 * 0.76) as u32
    };
    let scale = target as f32 / cw.max(ch) as f32;
    let (tw, th) = (((cw as f32 * scale).round() as u32).max(1), ((ch as f32 * scale).round() as u32).max(1));
    let small = image::imageops::resize(&crop, tw, th, image::imageops::FilterType::Lanczos3);
    // Уровни яркости рисунка: самое тёмное → почти чёрное, самое светлое → белое
    let lum = |p: &image::Rgba<u8>| (0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32) / 255.0;
    let mut lums: Vec<f32> = small.pixels().filter(|p| p[3] > 200).map(lum).collect();
    lums.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let pick = |q: f32| lums.get(((lums.len() as f32 - 1.0) * q) as usize).copied().unwrap_or(0.0);
    let (lo, hi) = (pick(0.02), pick(0.98).max(pick(0.02) + 0.05));
    // Знак на плитке: прозрачность — доля пути от цвета плитки к цвету знака. Порог от
    // разницы этих цветов, а не постоянный: так сглаженный край букв остаётся сглаженным
    let dist = |p: &image::Rgba<u8>| ((p[0] as f32 - bg[0]).powi(2) + (p[1] as f32 - bg[1]).powi(2) + (p[2] as f32 - bg[2]).powi(2)).sqrt() / 441.7;
    let glyph_d = if glyph {
        let mut ds: Vec<f32> = small.pixels().filter(|p| p[3] > 200).map(dist).filter(|d| *d > 0.06).collect();
        ds.sort_by(|a, b| a.partial_cmp(b).unwrap());
        ds.get(ds.len() * 9 / 10).copied().unwrap_or(0.3).max(0.12)
    } else {
        0.3
    };
    let mut pixmap = Pixmap::new(tw, th)?;
    for (i, p) in small.pixels().enumerate() {
        let a = p[3] as f32 / 255.0;
        let (v, alpha) = if glyph {
            (1.0, smoothstep(0.12 * glyph_d, 0.85 * glyph_d, dist(p)) * a)
        } else if mark {
            (1.0, a)
        } else {
            (((lum(p) - lo) / (hi - lo)).clamp(0.0, 1.0) * 0.92 + 0.06, a)
        };
        let px = (v * alpha * 255.0).round() as u8;
        let pa = (alpha * 255.0).round() as u8;
        pixmap.pixels_mut()[i] = tiny_skia::PremultipliedColorU8::from_rgba(px.min(pa), px.min(pa), px.min(pa), pa).unwrap();
    }
    // Знак светится как буквы на плитке
    Some(PreparedIcon { pixmap, glyph: glyph || mark, full })
}
