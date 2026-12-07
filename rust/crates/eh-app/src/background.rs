//! Живой фон: дрейфующие туманности, лапки (фирменный знак, как на обложках) и мягкий
//! параллакс за курсором. Лапки живут в трёх слоях глубины: дальние мелкие, тусклые и
//! медленные, ближние крупнее, ярче, быстрее и с мягким ореолом. Каждая идёт пальцами
//! вперёд по плавно петляющему курсу, проявляется, живёт полминуты и тает, а потом
//! появляется в другом месте с новым курсом — одинаковых маршрутов нет. Изредка по фону
//! проходят тропинки следов.
//!
//! Следы рисуются tiny-skia в прозрачный растр размера окна (или видеокартой, см.
//! `gpu_background`). Туманности
//! размыты по природе, поэтому рисуются в маленький растр (1/8), который растягивается
//! видеокартой. Частота подстраивается: частота монитора, пока окно видно (с фокусом или
//! без), стоп при сворачивании, в трее и при перетаскивании края; регулятор снижает
//! частоту целыми шагами таймера, если кадры не успевают, и возвращает её, когда успевают.

use std::time::{Duration, Instant};

use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Stroke, Transform};

/// Лапка фона. Курс плавно качается вокруг базового, положение копится шагами.
#[derive(Clone, Copy, Debug)]
struct Wanderer {
    layer: usize,
    slot: u32,
    generation: u32,
    x: f64,
    y: f64,
    heading: f64,
    speed: f64,
    size: f64,
    peak: f64,
    age: f64,
    life: f64,
    /// качание курса: размах (рад), частота (рад/с), фаза
    sway: (f64, f64, f64),
    /// лёгкое «дыхание» яркости: частота, фаза
    breath: (f64, f64),
    /// лишняя после уменьшения окна: дотает и больше не появляется
    retiring: bool,
}

/// Слой глубины лапок.
struct PawLayer {
    /// логических px² окна на одну лапку и пределы их числа
    area: f64,
    count: (usize, usize),
    size: (f64, f64),
    peak: (f64, f64),
    speed: (f64, f64),
    parallax: f64,
    glow: f32,
}

const PAW_LAYERS: [PawLayer; 3] = [
    PawLayer { area: 75_000.0, count: (6, 26), size: (6.0, 7.5), peak: (0.16, 0.24), speed: (3.0, 6.0), parallax: 0.25, glow: 0.0 },
    PawLayer { area: 140_000.0, count: (3, 14), size: (8.5, 10.0), peak: (0.26, 0.36), speed: (7.0, 12.0), parallax: 0.6, glow: 0.6 },
    PawLayer { area: 300_000.0, count: (2, 7), size: (11.5, 14.0), peak: (0.38, 0.48), speed: (12.0, 19.0), parallax: 1.0, glow: 1.0 },
];
const PAW_LIFE_RANGE: (f64, f64) = (16.0, 30.0);
const PAW_FADE_IN: f64 = 2.8;
const PAW_FADE_OUT: f64 = 3.2;
/// Ушла за край дальше этого — появляется заново
const PAW_MARGIN: f64 = 40.0;

/// Ореол: радиус в единицах `PAW_PARTS` и яркость относительно лапки
pub const GLOW_RADIUS: f32 = 1.6;
pub const GLOW_ALPHA: f32 = 0.55;

fn smooth(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl Wanderer {
    /// Новая лапка слоя; `scatter` — сразу в середине жизни (первый кадр без общего проявления).
    fn spawn(layer: usize, slot: u32, generation: u32, (w, h): (f64, f64), scatter: bool) -> Wanderer {
        let seed = 7_331_i32.wrapping_add((slot as i32).wrapping_mul(7919)).wrapping_add((generation as i32).wrapping_mul(104_729));
        let mut r = NetRandom::new(seed);
        let l = &PAW_LAYERS[layer];
        let span = |r: &mut NetRandom, (a, b): (f64, f64)| a + r.next_double() * (b - a);
        let tau = std::f64::consts::TAU;
        let life = span(&mut r, PAW_LIFE_RANGE);
        Wanderer {
            layer,
            slot,
            generation,
            x: r.next_double() * w,
            y: r.next_double() * h,
            heading: r.next_double() * tau,
            speed: span(&mut r, l.speed),
            size: span(&mut r, l.size),
            peak: span(&mut r, l.peak),
            age: if scatter { r.next_double() * life } else { 0.0 },
            life,
            sway: (span(&mut r, (0.25, 0.6)), span(&mut r, (0.15, 0.45)), r.next_double() * tau),
            breath: (span(&mut r, (0.4, 0.9)), r.next_double() * tau),
            retiring: false,
        }
    }

    /// Плавно тает за PAW_FADE_OUT (или быстрее, если уже тает).
    fn retire(&mut self) {
        self.retiring = true;
        self.life = self.life.min(self.age + PAW_FADE_OUT);
    }

    fn course(&self) -> f64 {
        self.heading + self.sway.0 * (self.age * self.sway.1 + self.sway.2).sin()
    }

    fn opacity(&self) -> f64 {
        let breath = 0.9 + 0.1 * (self.age * self.breath.0 + self.breath.1).sin();
        self.peak * smooth(self.age / PAW_FADE_IN) * smooth((self.life - self.age) / PAW_FADE_OUT) * breath
    }

    /// Шаг; false — лапка ушла насовсем.
    fn advance(&mut self, dt: f64, (w, h): (f64, f64)) -> bool {
        self.age += dt;
        let c = self.course();
        self.x += c.sin() * self.speed * dt;
        self.y -= c.cos() * self.speed * dt;
        let outside = self.x < -PAW_MARGIN || self.y < -PAW_MARGIN || self.x > w + PAW_MARGIN || self.y > h + PAW_MARGIN;
        if self.age >= self.life || outside {
            if self.retiring {
                return false;
            }
            *self = Wanderer::spawn(self.layer, self.slot, self.generation + 1, (w, h), false);
        }
        true
    }
}

struct Nebula {
    cx: f64,
    cy: f64,
    radius: f64,
    drift_x: f64,
    drift_y: f64,
    period: f64,
    phase: f64,
    gray: u8,
    alpha: f64,
}

const NEBULA_SCALE: f64 = 8.0;

// Тропинки следов: две дорожки со сдвигом в полпериода, каждая раз в TRAIL_PERIOD с проходит по фону
// TRAIL_STEPS шагами; шаг проступает за PAW_IN, держится и гаснет к PAW_LIFE.
const TRAIL_LANES: [f64; 2] = [2.5, 14.5];
const TRAIL_PERIOD: f64 = 24.0;
const TRAIL_STEPS: usize = 7;
const STEP_EVERY: f64 = 0.62;
const PAW_IN: f64 = 0.3;
const PAW_HOLD: f64 = 1.3;
const PAW_LIFE: f64 = 4.2;
/// Размер следа: логических px на единицу `eh_cover::PAW_PARTS` (след ~13 px в длину)
const PAW_UNIT: f64 = 10.5;
const PAW_STRIDE: f64 = 32.0;
const PAW_PEAK: f64 = 0.36;
const TRAIL_GLOW: f32 = 0.6;

/// System.Random .NET с тем же алгоритмом (Knuth subtractive), чтобы звёздное небо
/// совпадало с C#-версией при том же размере окна.
struct NetRandom {
    seed_array: [i32; 56],
    inext: usize,
    inextp: usize,
}

impl NetRandom {
    fn new(seed: i32) -> NetRandom {
        let mut seed_array = [0i32; 56];
        let subtraction = if seed == i32::MIN { i32::MAX } else { seed.abs() };
        let mut mj = 161803398 - subtraction;
        seed_array[55] = mj;
        let mut mk = 1;
        for i in 1..55 {
            let ii = (21 * i) % 55;
            seed_array[ii] = mk;
            mk = mj - mk;
            if mk < 0 {
                mk += i32::MAX;
            }
            mj = seed_array[ii];
        }
        for _ in 1..5 {
            for i in 1..56 {
                seed_array[i] = seed_array[i].wrapping_sub(seed_array[1 + (i + 30) % 55]);
                if seed_array[i] < 0 {
                    seed_array[i] += i32::MAX;
                }
            }
        }
        NetRandom { seed_array, inext: 0, inextp: 21 }
    }

    fn internal_sample(&mut self) -> i32 {
        let mut loc_inext = self.inext + 1;
        if loc_inext >= 56 {
            loc_inext = 1;
        }
        let mut loc_inextp = self.inextp + 1;
        if loc_inextp >= 56 {
            loc_inextp = 1;
        }
        let mut ret = self.seed_array[loc_inext].wrapping_sub(self.seed_array[loc_inextp]);
        if ret == i32::MAX {
            ret -= 1;
        }
        if ret < 0 {
            ret += i32::MAX;
        }
        self.seed_array[loc_inext] = ret;
        self.inext = loc_inext;
        self.inextp = loc_inextp;
        ret
    }

    fn next_double(&mut self) -> f64 {
        self.internal_sample() as f64 * (1.0 / i32::MAX as f64)
    }
}

pub struct SpaceBackground {
    paws: Vec<Wanderer>,
    next_slot: u32,
    nebulas: Vec<Nebula>,
    width: u32,
    height: u32,
    scale: f32,
    /// Время анимации, с: копится шагами `step`, поэтому стоит, пока окно свёрнуто, и после
    /// восстановления туманности не перескакивают на всё прошедшее время
    elapsed: f64,
    last_step: Option<Instant>,
    parallax: (f64, f64),
    parallax_target: (f64, f64),
    stars: Option<Pixmap>,
    nebula: Option<Pixmap>,
    // Регулятор частоты
    governor_level: usize,
    governor_frames: u32,
    governor_lateness: f64,
    healthy_windows: u32,
    pub frame_cost: Duration,
    /// Описание кадра, переиспользуемое между кадрами (без выделений памяти)
    scratch: Frame,
}

/// Ступени регулятора — целые кадры таймера (60, 30, 20, 15 кадров/с). Дробные ступени
/// (1.6 кадра) таймер всё равно округлял вверх, и фактический интервал выходил на 25%
/// длиннее заказанного: регулятор считал такие кадры опоздавшими и не возвращался на 60.
const GOVERNOR_STEPS: [f64; 4] = [1.0, 2.0, 3.0, 4.0];

impl Default for SpaceBackground {
    fn default() -> Self {
        Self::new()
    }
}

impl SpaceBackground {
    pub fn new() -> SpaceBackground {
        SpaceBackground {
            paws: vec![],
            next_slot: 0,
            nebulas: vec![],
            width: 0,
            height: 0,
            scale: 1.0,
            elapsed: 0.0,
            last_step: None,
            parallax: (0.0, 0.0),
            parallax_target: (0.0, 0.0),
            stars: None,
            nebula: None,
            governor_level: 0,
            governor_frames: 0,
            governor_lateness: 0.0,
            healthy_windows: 0,
            frame_cost: Duration::ZERO,
            scratch: Frame::default(),
        }
    }

    /// Логический размер (px без масштаба) и масштаб экрана. Лапки при этом не
    /// перескакивают: идут дальше, недостающие проявляются, лишние тают.
    pub fn resize(&mut self, width: f64, height: f64, scale: f32) {
        let (pw, ph) = ((width * scale as f64).round().max(1.0) as u32, (height * scale as f64).round().max(1.0) as u32);
        if pw == self.width && ph == self.height && (scale - self.scale).abs() < f32::EPSILON && !self.paws.is_empty() {
            return;
        }
        self.width = pw;
        self.height = ph;
        self.scale = scale;
        self.build_paws(width, height);
        self.build_nebulas();
        self.stars = Pixmap::new(pw, ph);
        self.nebula = Pixmap::new(((width / NEBULA_SCALE).ceil() as u32).max(1), ((height / NEBULA_SCALE).ceil() as u32).max(1));
    }

    pub fn logical_size(&self) -> (f64, f64) {
        (self.width as f64 / self.scale as f64, self.height as f64 / self.scale as f64)
    }

    fn build_paws(&mut self, w: f64, h: f64) {
        // первое небо сразу живое, без общего проявления
        let scatter = self.paws.is_empty();
        for (layer, l) in PAW_LAYERS.iter().enumerate() {
            let want = ((w * h / l.area) as usize).clamp(l.count.0, l.count.1);
            let mut active = self.paws.iter_mut().filter(|p| p.layer == layer && !p.retiring);
            for p in active.by_ref().skip(want) {
                p.retire();
            }
            let have = self.paws.iter().filter(|p| p.layer == layer && !p.retiring).count();
            for _ in have..want {
                self.paws.push(Wanderer::spawn(layer, self.next_slot, 0, (w, h), scatter));
                self.next_slot += 1;
            }
        }
    }


    fn build_nebulas(&mut self) {
        self.nebulas = vec![
            Nebula { cx: 0.80, cy: 0.14, radius: 0.72, drift_x: 0.05, drift_y: 0.04, period: 58.0, phase: 0.0, gray: 0xFF, alpha: 0.055 },
            Nebula { cx: 0.16, cy: 0.88, radius: 0.68, drift_x: 0.045, drift_y: 0.05, period: 71.0, phase: 1.9, gray: 0xD8, alpha: 0.045 },
            Nebula { cx: 0.50, cy: 0.50, radius: 0.95, drift_x: 0.03, drift_y: 0.03, period: 94.0, phase: 3.4, gray: 0x9A, alpha: 0.03 },
        ];
    }

    /// Точка, за которой следует параллакс: координаты курсора в окне.
    pub fn pointer(&mut self, x: f64, y: f64) {
        let (w, h) = self.logical_size();
        if w > 0.0 && h > 0.0 {
            self.parallax_target = ((x / w - 0.5) * 2.0, (y / h - 0.5) * 2.0);
        }
    }

    /// Интервал кадра с учётом регулятора.
    pub fn interval(&self, base: Duration) -> Duration {
        base.mul_f64(GOVERNOR_STEPS[self.governor_level])
    }

    /// Сравнивает фактический интервал с желаемым: кадры опаздывают — частота вниз, а вверх
    /// только после нескольких спокойных окон подряд, чтобы фон не дёргался.
    pub fn govern(&mut self, actual: Duration, wanted: Duration) {
        if wanted.is_zero() {
            return;
        }
        self.governor_lateness += actual.as_secs_f64() / wanted.as_secs_f64();
        self.governor_frames += 1;
        if self.governor_frames < 24 {
            return;
        }
        let ratio = self.governor_lateness / self.governor_frames as f64;
        self.governor_frames = 0;
        self.governor_lateness = 0.0;
        if ratio > 1.6 && self.governor_level < GOVERNOR_STEPS.len() - 1 {
            self.governor_level += 1;
            self.healthy_windows = 0;
        } else if ratio < 1.25 && self.governor_level > 0 {
            self.healthy_windows += 1;
            if self.healthy_windows >= 3 {
                self.governor_level -= 1;
                self.healthy_windows = 0;
            }
        } else {
            self.healthy_windows = 0;
        }
    }

    /// Сдвиг частиц по реальному времени; после паузы шаг ограничен 0.2 с.
    pub fn step(&mut self) {
        let now = Instant::now();
        let dt = self.last_step.map(|t| (now - t).as_secs_f64()).unwrap_or(0.0).min(0.2);
        self.last_step = Some(now);
        if dt <= 0.0 {
            return;
        }
        self.advance(dt);
    }

    fn advance(&mut self, dt: f64) {
        self.elapsed += dt;
        let size = self.logical_size();
        let follow = 1.0 - (-dt * 2.2).exp();
        self.parallax.0 += (self.parallax_target.0 - self.parallax.0) * follow;
        self.parallax.1 += (self.parallax_target.1 - self.parallax.1) * follow;
        self.paws.retain_mut(|p| p.advance(dt, size));
    }

    /// Пауза (свёрнуто, перетаскивание): после возврата частицы не «телепортируются».
    pub fn pause(&mut self) {
        self.last_step = None;
    }

    fn time(&self) -> f64 {
        self.elapsed
    }

    /// Размеры растров частиц и туманностей в пикселях (для буферов `render_into`).
    pub fn raster_sizes(&self) -> Option<((u32, u32), (u32, u32))> {
        let (s, n) = (self.stars.as_ref()?, self.nebula.as_ref()?);
        Some(((s.width(), s.height()), (n.width(), n.height())))
    }

    /// Рисует кадр прямо в буферы вызывающего (RGBA с премультипликацией, обнулённые —
    /// очистка не нужна). Так кадр не копируется ещё раз: замер на 1416×899 — 0.7 мс
    /// копии на кадр, при 1.5× масштабе 1.6 мс, при 60 кадрах/с 4–9% ядра впустую.
    pub fn render_into(&mut self, stars: &mut [u8], nebula: &mut [u8]) -> bool {
        let Some(((sw, sh), (nw, nh))) = self.raster_sizes() else { return false };
        let (Some(stars), Some(nebula)) = (tiny_skia::PixmapMut::from_bytes(stars, sw, sh), tiny_skia::PixmapMut::from_bytes(nebula, nw, nh)) else {
            return false;
        };
        self.draw(stars, nebula);
        true
    }

    /// Рисует кадр во внутренние растры; возвращает (частицы, туманности) как RGBA с
    /// премультипликацией.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn render(&mut self) -> Option<(&Pixmap, &Pixmap)> {
        let mut stars = self.stars.take()?;
        let Some(mut nebula) = self.nebula.take() else {
            self.stars = Some(stars);
            return None;
        };
        stars.fill(Color::TRANSPARENT);
        nebula.fill(Color::TRANSPARENT);
        self.draw(stars.as_mut(), nebula.as_mut());
        self.stars = Some(stars);
        self.nebula = Some(nebula);
        Some((self.stars.as_ref()?, self.nebula.as_ref()?))
    }

    /// Кадр как набор фигур в логических пикселях окна: его рисуют и процессор (tiny-skia,
    /// `draw`), и видеокарта (`gpu_background`). Расчёт один — картинка одна.
    pub fn describe(&self, frame: &mut Frame) {
        let time = self.time();
        let (w, h) = self.logical_size();
        let (px, py) = self.parallax;
        frame.size = (w as f32, h as f32);
        frame.nebulas.clear();
        frame.dots.clear();
        frame.links.clear();
        frame.paws.clear();
        for n in &self.nebulas {
            let t = time / n.period * std::f64::consts::PI * 2.0 + n.phase;
            let mut cx = w * n.cx + t.cos() * w * n.drift_x;
            let mut cy = h * n.cy + (t * 0.8).sin() * h * n.drift_y;
            let radius = w.min(h) * n.radius * (1.0 + (t * 0.6).sin() * 0.08);
            let breath = 0.82 + (t * 1.3).sin() * 0.18;
            let step = (((breath - 0.6) / 0.4 * 11.0) + 0.5).floor().clamp(0.0, 11.0);
            let opacity = 0.6 + 0.4 * step / 11.0;
            cx += px * 10.0;
            cy += py * 8.0;
            frame.nebulas.push(NebulaShape {
                cx: cx as f32,
                cy: cy as f32,
                rx: radius as f32,
                ry: (radius * 0.86) as f32,
                gray: n.gray as f32 / 255.0,
                alpha: (n.alpha * opacity).clamp(0.0, 1.0) as f32,
            });
        }
        for p in &self.paws {
            let l = &PAW_LAYERS[p.layer];
            frame.paws.push(PawMark {
                x: (p.x + px * 16.0 * l.parallax) as f32,
                y: (p.y + py * 12.0 * l.parallax) as f32,
                size: p.size as f32,
                angle: p.course() as f32,
                opacity: p.opacity().clamp(0.0, 1.0) as f32,
                glow: l.glow,
            });
        }
        for (lane, delay) in TRAIL_LANES.iter().enumerate() {
            push_trail(&mut frame.paws, time - delay, lane, (w, h), (px * 16.0 * 0.8, py * 12.0 * 0.8));
        }
    }

    fn draw(&mut self, mut stars_px: tiny_skia::PixmapMut<'_>, mut nebula_px: tiny_skia::PixmapMut<'_>) {
        let started = Instant::now();
        let mut frame = std::mem::take(&mut self.scratch);
        self.describe(&mut frame);
        let scale = self.scale;
        {
            let nebula = &mut nebula_px;
            let k = (1.0 / NEBULA_SCALE) as f32;
            for n in &frame.nebulas {
                draw_nebula(nebula, (n.cx * k) as f64, (n.cy * k) as f64, (n.rx * k) as f64, (n.ry * k) as f64, n.gray, n.alpha as f64);
            }
        }
        {
            let stars = &mut stars_px;
            let t = Transform::from_scale(scale, scale);
            let mut paint = Paint { anti_alias: true, ..Paint::default() };

            // Частицы: группируем по квантованной прозрачности, как кисти в C# (14 ступеней)
            let mut buckets: Vec<PathBuilder> = (0..14).map(|_| PathBuilder::new()).collect();
            for d in &frame.dots {
                buckets[bucket(d.opacity as f64)].push_circle(d.x, d.y, d.r);
            }
            for (i, pb) in buckets.into_iter().enumerate() {
                if let Some(path) = pb.finish() {
                    paint.set_color(Color::from_rgba(1.0, 1.0, 1.0, bucket_opacity(i)).unwrap());
                    stars.fill_path(&path, &paint, FillRule::Winding, t, None);
                }
            }

            // Связи
            let mut links: Vec<PathBuilder> = (0..14).map(|_| PathBuilder::new()).collect();
            for l in &frame.links {
                let pb = &mut links[bucket(l.opacity as f64)];
                pb.move_to(l.x1, l.y1);
                pb.line_to(l.x2, l.y2);
            }
            let stroke = Stroke { width: LINK_WIDTH, ..Stroke::default() };
            for (i, pb) in links.into_iter().enumerate() {
                if let Some(path) = pb.finish() {
                    paint.set_color(Color::from_rgba(1.0, 1.0, 1.0, bucket_opacity(i)).unwrap());
                    stars.stroke_path(&path, &paint, &stroke, t, None);
                }
            }

            // Следы: сначала мягкий ореол, поверх — сама лапка
            for p in &frame.paws {
                if p.glow > 0.0 && p.opacity > 0.0 {
                    draw_glow(stars, p, t);
                }
                let place = Transform::from_translate(p.x, p.y).pre_rotate(p.angle.to_degrees()).pre_scale(p.size, p.size);
                if let (Some(path), Some(color)) = (eh_cover::paw_path(place), Color::from_rgba(1.0, 1.0, 1.0, p.opacity.clamp(0.0, 1.0))) {
                    paint.set_color(color);
                    stars.fill_path(&path, &paint, FillRule::Winding, t, None);
                }
            }
        }
        self.scratch = frame;
        self.frame_cost = started.elapsed();
    }
}

/// Туманность: эллипс с радиальным градиентом (стопы 0 → alpha, 0.42 → 0.45·alpha, 1 → 0).
#[derive(Clone, Copy, Debug)]
pub struct NebulaShape {
    pub cx: f32,
    pub cy: f32,
    pub rx: f32,
    pub ry: f32,
    pub gray: f32,
    pub alpha: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct Dot {
    pub x: f32,
    pub y: f32,
    pub r: f32,
    pub opacity: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct Segment {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
    pub opacity: f32,
}

/// След лапы: центр, размер (px на единицу `eh_cover::PAW_PARTS`), курс в радианах по
/// часовой (0 — пальцы вверх).
#[derive(Clone, Copy, Debug)]
pub struct PawMark {
    pub x: f32,
    pub y: f32,
    pub size: f32,
    pub angle: f32,
    pub opacity: f32,
    /// сила ореола 0..1 (0 — без ореола)
    pub glow: f32,
}

/// Описание кадра фона в логических пикселях (`size` — логический размер окна).
#[derive(Default, Debug)]
pub struct Frame {
    pub size: (f32, f32),
    pub nebulas: Vec<NebulaShape>,
    pub dots: Vec<Dot>,
    pub links: Vec<Segment>,
    pub paws: Vec<PawMark>,
}

/// Толщина связей (логические пиксели)
pub const LINK_WIDTH: f32 = 0.6;

/// Следы одной тропинки в момент `t` (с от начала дорожки). Тропинка — чистая функция
/// времени: номер прохода задаёт сид, поэтому кадры процессора и видеокарты совпадают.
fn push_trail(out: &mut Vec<PawMark>, t: f64, lane: usize, (w, h): (f64, f64), (sx, sy): (f64, f64)) {
    if t < 0.0 || w <= 0.0 || h <= 0.0 {
        return;
    }
    let pass = (t / TRAIL_PERIOD).floor();
    let local = t - pass * TRAIL_PERIOD;
    if local > STEP_EVERY * (TRAIL_STEPS - 1) as f64 + PAW_LIFE {
        return;
    }
    let mut r = NetRandom::new(4049 + pass as i32 * 7 + lane as i32 * 131);
    // Старт у одного из краёв, курс — примерно к середине окна, путь слегка петляет
    let (x0, y0) = (w * (0.1 + 0.8 * r.next_double()), h * (0.12 + 0.76 * r.next_double()));
    let (tx, ty) = (w * (0.35 + 0.3 * r.next_double()), h * (0.35 + 0.3 * r.next_double()));
    let mut heading = (tx - x0).atan2(-(ty - y0)) + (r.next_double() - 0.5) * 0.5;
    let turn = (r.next_double() - 0.5) * 0.16;
    let (mut x, mut y) = (x0, y0);
    for i in 0..TRAIL_STEPS {
        let age = local - i as f64 * STEP_EVERY;
        if age < 0.0 {
            break;
        }
        let side = if i % 2 == 0 { 0.3 } else { -0.3 } * PAW_STRIDE;
        if age < PAW_LIFE {
            let fade_in = (age / PAW_IN).min(1.0);
            let fade_out = if age < PAW_HOLD { 1.0 } else { 1.0 - (age - PAW_HOLD) / (PAW_LIFE - PAW_HOLD) };
            let opacity = PAW_PEAK * fade_in * (2.0 - fade_in) * fade_out * fade_out;
            out.push(PawMark {
                x: (x + heading.cos() * side + sx) as f32,
                y: (y + heading.sin() * side + sy) as f32,
                size: PAW_UNIT as f32,
                angle: heading as f32,
                opacity: opacity as f32,
                glow: TRAIL_GLOW,
            });
        }
        x += heading.sin() * PAW_STRIDE;
        y -= heading.cos() * PAW_STRIDE;
        heading += turn;
    }
}

/// Ореол лапки: круг с радиальным градиентом (стопы 0 → a, 0.45 → 0.35a, 1 → 0), тот же,
/// что в шейдере `gpu_background`.
fn draw_glow(pixmap: &mut tiny_skia::PixmapMut<'_>, p: &PawMark, t: Transform) {
    let radius = p.size * GLOW_RADIUS;
    let a = (p.opacity * p.glow * GLOW_ALPHA).clamp(0.0, 1.0);
    let (Some(c0), Some(c1), Some(c2)) = (Color::from_rgba(1.0, 1.0, 1.0, a), Color::from_rgba(1.0, 1.0, 1.0, a * 0.35), Color::from_rgba(1.0, 1.0, 1.0, 0.0)) else { return };
    let stops = vec![tiny_skia::GradientStop::new(0.0, c0), tiny_skia::GradientStop::new(0.45, c1), tiny_skia::GradientStop::new(1.0, c2)];
    let center = tiny_skia::Point::from_xy(p.x, p.y);
    let Some(shader) = tiny_skia::RadialGradient::new(center, center, radius, stops, tiny_skia::SpreadMode::Pad, Transform::identity()) else { return };
    let paint = Paint { shader, anti_alias: true, ..Paint::default() };
    if let Some(rect) = tiny_skia::Rect::from_xywh(p.x - radius, p.y - radius, radius * 2.0, radius * 2.0) {
        pixmap.fill_rect(rect, &paint, t, None);
    }
}

fn bucket(opacity: f64) -> usize {
    ((opacity.clamp(0.0, 1.0) * 13.0).round() as usize).min(13)
}

fn bucket_opacity(i: usize) -> f32 {
    i as f32 / 13.0
}

/// Эллипс с радиальным градиентом от цвета к прозрачному (как RadialGradientBrush туманности).
fn draw_nebula(pixmap: &mut tiny_skia::PixmapMut<'_>, cx: f64, cy: f64, rx: f64, ry: f64, gray: f32, alpha: f64) {
    let g = gray;
    let a = alpha.clamp(0.0, 1.0) as f32;
    let stops = vec![
        tiny_skia::GradientStop::new(0.0, Color::from_rgba(g, g, g, a).unwrap()),
        tiny_skia::GradientStop::new(0.42, Color::from_rgba(g, g, g, a * 0.45).unwrap()),
        tiny_skia::GradientStop::new(1.0, Color::from_rgba(g, g, g, 0.0).unwrap()),
    ];
    let Some(shader) = tiny_skia::RadialGradient::new(
        tiny_skia::Point::from_xy(cx as f32, cy as f32),
        tiny_skia::Point::from_xy(cx as f32, cy as f32),
        rx as f32,
        stops,
        tiny_skia::SpreadMode::Pad,
        Transform::from_translate(cx as f32, cy as f32).pre_scale(1.0, (ry / rx) as f32).pre_translate(-cx as f32, -cy as f32),
    ) else {
        return;
    };
    let paint = Paint { shader, anti_alias: true, ..Paint::default() };
    let rect = tiny_skia::Rect::from_xywh(0.0, 0.0, pixmap.width() as f32, pixmap.height() as f32).unwrap();
    pixmap.fill_rect(rect, &paint, Transform::identity(), None);
}
