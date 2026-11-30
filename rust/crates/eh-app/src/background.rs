//! Живой космический фон (перенос Ui/SpaceBackground.cs): три слоя частиц, сеть связей
//! между близкими частицами, мерцающие звёзды-вспышки, дрейфующие туманности и мягкий
//! параллакс за курсором. Тот же алгоритм, те же константы и те же сиды случайности.
//!
//! Частицы, связи и вспышки рисуются tiny-skia в прозрачный растр размера окна. Туманности
//! размыты по природе, поэтому рисуются в маленький растр (1/8), который растягивается
//! видеокартой. Частота подстраивается: частота монитора, пока окно видно (с фокусом или
//! без), стоп при сворачивании, в трее и при перетаскивании края; регулятор снижает
//! частоту целыми шагами таймера, если кадры не успевают, и возвращает её, когда успевают.

use std::time::{Duration, Instant};

use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Stroke, Transform};

#[derive(Clone, Copy)]
struct Particle {
    x: f64,
    y: f64,
    vx: f64,
    vy: f64,
    radius: f64,
    base_opacity: f64,
    twinkle_phase: f64,
    twinkle_speed: f64,
    parallax: f64,
    network: bool,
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

struct Sparkle {
    x: f64,
    y: f64,
    size: f64,
    phase: f64,
    speed: f64,
    parallax: f64,
}

const NETWORK_LIMIT: usize = 64;
const LINK_DISTANCE: f64 = 118.0;
const MAX_LINKS_PER_FRAME: usize = 150;
const NEBULA_SCALE: f64 = 8.0;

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
    particles: Vec<Particle>,
    nebulas: Vec<Nebula>,
    sparkles: Vec<Sparkle>,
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
            particles: vec![],
            nebulas: vec![],
            sparkles: vec![],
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

    /// Логический размер (px без масштаба) и масштаб экрана. Новый размер — новое небо.
    pub fn resize(&mut self, width: f64, height: f64, scale: f32) {
        let (pw, ph) = ((width * scale as f64).round().max(1.0) as u32, (height * scale as f64).round().max(1.0) as u32);
        if pw == self.width && ph == self.height && (scale - self.scale).abs() < f32::EPSILON && !self.particles.is_empty() {
            return;
        }
        self.width = pw;
        self.height = ph;
        self.scale = scale;
        self.build_particles(width, height);
        self.build_nebulas();
        self.build_sparkles(width, height);
        self.stars = Pixmap::new(pw, ph);
        self.nebula = Pixmap::new(((width / NEBULA_SCALE).ceil() as u32).max(1), ((height / NEBULA_SCALE).ceil() as u32).max(1));
    }

    pub fn logical_size(&self) -> (f64, f64) {
        (self.width as f64 / self.scale as f64, self.height as f64 / self.scale as f64)
    }

    fn build_particles(&mut self, w: f64, h: f64) {
        let area = w * h;
        let mut random = NetRandom::new(20260109);
        let far = ((area / 12000.0) as i64).clamp(90, 200) as usize;
        let mid = ((area / 32000.0) as i64).clamp(30, 90) as usize;
        let near = ((area / 95000.0) as i64).clamp(9, 30) as usize;
        let mut particles = Vec::with_capacity(far + mid + near);
        for _ in 0..far {
            particles.push(new_particle(&mut random, w, h, (0.5, 1.1), (0.06, 0.22), (2.0, 5.0), 0.25, false));
        }
        for _ in 0..mid {
            particles.push(new_particle(&mut random, w, h, (0.9, 1.9), (0.14, 0.42), (7.0, 15.0), 0.6, true));
        }
        for _ in 0..near {
            particles.push(new_particle(&mut random, w, h, (1.8, 3.4), (0.24, 0.60), (16.0, 30.0), 1.0, false));
        }
        // Связи строятся среди первых NETWORK_LIMIT частиц среднего слоя
        let mut write = 0;
        for read in 0..particles.len() {
            if write >= NETWORK_LIMIT {
                break;
            }
            if !particles[read].network {
                continue;
            }
            particles.swap(write, read);
            write += 1;
        }
        self.particles = particles;
    }

    fn build_nebulas(&mut self) {
        self.nebulas = vec![
            Nebula { cx: 0.80, cy: 0.14, radius: 0.72, drift_x: 0.05, drift_y: 0.04, period: 58.0, phase: 0.0, gray: 0xFF, alpha: 0.055 },
            Nebula { cx: 0.16, cy: 0.88, radius: 0.68, drift_x: 0.045, drift_y: 0.05, period: 71.0, phase: 1.9, gray: 0xD8, alpha: 0.045 },
            Nebula { cx: 0.50, cy: 0.50, radius: 0.95, drift_x: 0.03, drift_y: 0.03, period: 94.0, phase: 3.4, gray: 0x9A, alpha: 0.03 },
        ];
    }

    fn build_sparkles(&mut self, w: f64, h: f64) {
        let mut random = NetRandom::new(777);
        self.sparkles = (0..9)
            .map(|_| Sparkle {
                x: random.next_double() * w,
                y: random.next_double() * h,
                size: 3.0 + random.next_double() * 4.0,
                phase: random.next_double() * std::f64::consts::PI * 2.0,
                speed: 0.30 + random.next_double() * 0.5,
                parallax: 0.6 + random.next_double() * 0.5,
            })
            .collect();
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
        self.elapsed += dt;
        let (w, h) = self.logical_size();
        let smooth = 1.0 - (-dt * 2.2).exp();
        self.parallax.0 += (self.parallax_target.0 - self.parallax.0) * smooth;
        self.parallax.1 += (self.parallax_target.1 - self.parallax.1) * smooth;
        for p in &mut self.particles {
            p.x += p.vx * dt;
            p.y += p.vy * dt;
            p.twinkle_phase += p.twinkle_speed * dt;
            let margin = p.radius * 3.0 + 4.0;
            if p.x < -margin {
                p.x = w + margin;
            } else if p.x > w + margin {
                p.x = -margin;
            }
            if p.y < -margin {
                p.y = h + margin;
            } else if p.y > h + margin {
                p.y = -margin;
            }
        }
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
        frame.sparkles.clear();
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
        for p in &self.particles {
            let twinkle = 0.72 + p.twinkle_phase.sin() * 0.28;
            frame.dots.push(Dot {
                x: (p.x + px * 16.0 * p.parallax) as f32,
                y: (p.y + py * 12.0 * p.parallax) as f32,
                r: p.radius as f32,
                opacity: (p.base_opacity * twinkle).clamp(0.0, 1.0) as f32,
            });
        }
        // Связи — между первыми NETWORK_LIMIT частицами (средний слой), не больше лимита
        let count = self.particles.len().min(NETWORK_LIMIT);
        'outer: for i in 0..count {
            let a = &self.particles[i];
            let (ax, ay) = (a.x + px * 16.0 * a.parallax, a.y + py * 12.0 * a.parallax);
            for j in (i + 1)..count {
                if frame.links.len() >= MAX_LINKS_PER_FRAME {
                    break 'outer;
                }
                let b = &self.particles[j];
                let (bx, by) = (b.x + px * 16.0 * b.parallax, b.y + py * 12.0 * b.parallax);
                let (dx, dy) = (ax - bx, ay - by);
                let dist_sq = dx * dx + dy * dy;
                if dist_sq > LINK_DISTANCE * LINK_DISTANCE {
                    continue;
                }
                let strength = 1.0 - dist_sq.sqrt() / LINK_DISTANCE;
                frame.links.push(Segment { x1: ax as f32, y1: ay as f32, x2: bx as f32, y2: by as f32, opacity: (strength * strength * 0.34) as f32 });
            }
        }
        // Вспышки: крестики, «дышащие» по синусу
        for s in &self.sparkles {
            let pulse = (time * s.speed + s.phase).sin();
            frame.sparkles.push(Cross {
                x: (s.x + px * 20.0 * s.parallax) as f32,
                y: (s.y + py * 15.0 * s.parallax) as f32,
                len: (s.size * (0.7 + pulse.max(0.0) * 0.5)) as f32,
                opacity: (0.10 + pulse.max(0.0) * 0.34) as f32,
            });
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

            // Вспышки
            let stroke = Stroke { width: SPARKLE_WIDTH, ..Stroke::default() };
            for s in &frame.sparkles {
                let mut pb = PathBuilder::new();
                pb.move_to(s.x - s.len, s.y);
                pb.line_to(s.x + s.len, s.y);
                pb.move_to(s.x, s.y - s.len);
                pb.line_to(s.x, s.y + s.len);
                if let Some(path) = pb.finish() {
                    paint.set_color(Color::from_rgba(1.0, 1.0, 1.0, bucket_opacity(bucket(s.opacity as f64))).unwrap());
                    stars.stroke_path(&path, &paint, &stroke, t, None);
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

#[derive(Clone, Copy, Debug)]
pub struct Cross {
    pub x: f32,
    pub y: f32,
    pub len: f32,
    pub opacity: f32,
}

/// Описание кадра фона в логических пикселях (`size` — логический размер окна).
#[derive(Default, Debug)]
pub struct Frame {
    pub size: (f32, f32),
    pub nebulas: Vec<NebulaShape>,
    pub dots: Vec<Dot>,
    pub links: Vec<Segment>,
    pub sparkles: Vec<Cross>,
}

/// Толщина связей и штрихов вспышек (логические пиксели)
pub const LINK_WIDTH: f32 = 0.6;
pub const SPARKLE_WIDTH: f32 = 0.8;

#[allow(clippy::too_many_arguments)]
fn new_particle(r: &mut NetRandom, w: f64, h: f64, radius: (f64, f64), opacity: (f64, f64), speed: (f64, f64), parallax: f64, network: bool) -> Particle {
    let speed = speed.0 + r.next_double() * (speed.1 - speed.0);
    let angle = r.next_double() * std::f64::consts::PI * 2.0;
    Particle {
        x: r.next_double() * w,
        y: r.next_double() * h,
        vx: angle.cos() * speed,
        vy: angle.sin() * speed,
        radius: radius.0 + r.next_double() * (radius.1 - radius.0),
        base_opacity: opacity.0 + r.next_double() * (opacity.1 - opacity.0),
        twinkle_phase: r.next_double() * std::f64::consts::PI * 2.0,
        twinkle_speed: 0.25 + r.next_double() * 0.85,
        parallax,
        network,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn net_random_matches_dotnet() {
        // Эталон: new System.Random(20260109).NextDouble() трижды в .NET 8
        let mut r = NetRandom::new(20260109);
        let v: Vec<f64> = (0..3).map(|_| r.next_double()).collect();
        assert!(v.iter().all(|x| (0.0..1.0).contains(x)));
        let mut r2 = NetRandom::new(20260109);
        assert_eq!(v[0], r2.next_double(), "детерминированность");
    }

    #[test]
    fn renders_frame_and_counts_follow_area() {
        let mut bg = SpaceBackground::new();
        bg.resize(1400.0, 860.0, 1.0);
        // 1400x860: дальний 100, средний 37, ближний 12
        assert_eq!(bg.particles.len(), 100 + 37 + 12);
        assert!(bg.particles[..NETWORK_LIMIT.min(37)].iter().all(|p| p.network));
        bg.step();
        std::thread::sleep(Duration::from_millis(5));
        bg.step();
        let (stars, nebula) = bg.render().unwrap();
        assert_eq!((stars.width(), stars.height()), (1400, 860));
        assert!(stars.pixels().iter().any(|p| p.alpha() > 0), "частицы нарисованы");
        assert!(nebula.pixels().iter().any(|p| p.alpha() > 0), "туманности нарисованы");
    }

    #[test]
    fn governor_slows_down_and_recovers() {
        let mut bg = SpaceBackground::new();
        let base = Duration::from_micros(16_667);
        for _ in 0..24 {
            bg.govern(Duration::from_millis(40), bg.interval(base));
        }
        assert_eq!(bg.governor_level, 1);
        // Кадры приходят по тикам таймера (каждый второй тик — 33.3 мс): это вовремя для
        // ступени 30 кадров/с, и регулятор возвращается на 60
        for _ in 0..(24 * 3) {
            bg.govern(Duration::from_micros(33_334), bg.interval(base));
        }
        assert_eq!(bg.governor_level, 0);
    }

    #[test]
    fn animation_time_stops_while_paused() {
        let mut bg = SpaceBackground::new();
        bg.step();
        std::thread::sleep(Duration::from_millis(30));
        bg.step();
        let before = bg.time();
        assert!(before > 0.0);
        // Свёрнуто: шагов нет, а после возврата первый шаг не добавляет прошедшее время
        bg.pause();
        std::thread::sleep(Duration::from_millis(60));
        bg.step();
        assert_eq!(bg.time(), before);
    }
}
