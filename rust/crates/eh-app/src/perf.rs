//! Время отрисовки кадров. Один подписчик на отрисовку окна на всё приложение: сводка
//! в журнал раз в минуту и сценарные замеры (команда fps в ui-script). Качество по
//! замерам не снижается: эффекты не выключаются из-за медленных кадров.

use std::cell::RefCell;
use std::time::Instant;

static STARTED: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
/// Relative monotonic times; no account, URL or machine data. Shared by release QA.
pub fn startup_stage(stage: &str) {
    let elapsed = STARTED.get_or_init(Instant::now).elapsed().as_secs_f64() * 1000.0;
    eh_shared::diagnostics::info("startup.stage", &format!("{stage}: {elapsed:.3} ms"));
}

#[derive(Default)]
pub struct Frames {
    pub render_start: Option<Instant>,
    pub last_frame: Option<Instant>,
    /// Для сценарных замеров: пока recording, копятся все кадры.
    pub recording: bool,
    pub renders: Vec<f32>,
    pub intervals: Vec<f32>,
    /// Время отрисовки за последнюю минуту: сводка в журнал (render.stats)
    minute: Vec<f32>,
    minute_since: Option<Instant>,
}

thread_local! {
    pub static FRAMES: RefCell<Frames> = RefCell::new(Frames::default());
}

/// Подписка на отрисовку. `on_render` — на каждом этапе отрисовки с доступом к
/// графическому API (фон на видеокарте рисуется в BeforeRendering). Подписчик у окна
/// может быть только один.
pub fn install(window: &slint::Window, mut on_render: impl FnMut(&slint::RenderingState, &slint::GraphicsAPI) + 'static) {
    let mut first_frame = true;
    let result = window.set_rendering_notifier(move |state, api| {
        on_render(&state, api);
        let now = Instant::now();
        FRAMES.with(|f| {
            let mut f = f.borrow_mut();
            match state {
                slint::RenderingState::BeforeRendering => f.render_start = Some(now),
                slint::RenderingState::AfterRendering => {
                    if first_frame {
                        first_frame = false;
                        startup_stage("first_frame");
                        crate::app::post(|app| app.log_geometry("first frame"));
                        let _ = slint::invoke_from_event_loop(|| startup_stage("interactive_event_loop"));
                    }
                    let Some(start) = f.render_start.take() else { return };
                    let render = now.duration_since(start).as_secs_f32() * 1000.0;
                    let interval = f.last_frame.map(|l| now.duration_since(l).as_secs_f32() * 1000.0);
                    f.last_frame = Some(now);
                    minute_stats(&mut *f, render, now);
                    if f.recording {
                        #[cfg(feature = "ui-script")]
                        if render > 25.0 || interval.is_some_and(|i| i > 50.0) {
                            crate::uiscript::trace(&format!("кадр {render:.0} мс, интервал {:.0} мс", interval.unwrap_or(0.0)));
                        }
                        f.renders.push(render);
                        if let Some(i) = interval {
                            f.intervals.push(i);
                        }
                    }
                }
                _ => {}
            }
        });
    });
    if let Err(e) = result {
        eprintln!("Подписка на отрисовку недоступна: {e:?}");
    }
}

/// Шаг сердцебиения потока интерфейса.
const BEAT: std::time::Duration = std::time::Duration::from_millis(100);
/// Задержка таймера сверх шага, которую человек уже замечает как подтормаживание.
const STALL: std::time::Duration = std::time::Duration::from_millis(150);
/// Больше — это не работа приложения, а сон/гибернация компьютера.
const SUSPEND: std::time::Duration = std::time::Duration::from_secs(120);

/// Насколько опоздал таймер сердцебиения сверх шага, если это заметное подвисание (не меньше
/// STALL) и не сон компьютера (не больше SUSPEND).
fn stall(gap: std::time::Duration) -> Option<std::time::Duration> {
    let late = gap.saturating_sub(BEAT);
    (STALL..=SUSPEND).contains(&late).then_some(late)
}

/// Наблюдение за отзывчивостью: таймер на потоке интерфейса измеряет, насколько он
/// опоздал (поток был занят — интерфейс не реагировал), и пишет WARN `ui.stall` с
/// длительностью; отдельный поток замечает полное зависание дольше 3 с (`ui.hang`).
/// Нагрузка — 10 пробуждений в секунду без перерисовок. Не больше 20 записей в минуту.
pub fn start_stall_watch() {
    use std::sync::atomic::{AtomicU64, Ordering};
    static HEARTBEAT_MS: AtomicU64 = AtomicU64::new(0);
    let origin = *STARTED.get_or_init(Instant::now);
    let last = std::cell::Cell::new(Instant::now());
    let budget = std::cell::Cell::new((Instant::now(), 0u32));
    let timer = Box::leak(Box::new(slint::Timer::default()));
    timer.start(slint::TimerMode::Repeated, BEAT, move || {
        let now = Instant::now();
        let gap = now.duration_since(last.get());
        last.set(now);
        HEARTBEAT_MS.store(now.duration_since(origin).as_millis() as u64, Ordering::Relaxed);
        let Some(late) = stall(gap) else { return };
        let (since, count) = budget.get();
        let (since, count) = if now.duration_since(since).as_secs() >= 60 { (now, 0) } else { (since, count) };
        if count < 20 {
            eh_shared::diagnostics::warn("ui.stall", &format!("Interface thread was busy for {} ms", late.as_millis()));
        }
        budget.set((since, count + 1));
    });
    let _ = std::thread::Builder::new().name("ui-watchdog".into()).spawn(move || {
        let mut reported = false;
        let mut tick = Instant::now();
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let now = Instant::now();
            // Сам сторож проспал дольше обычного — компьютер спал, поток интерфейса не виноват
            let overslept = now.duration_since(tick) > std::time::Duration::from_secs(3);
            tick = now;
            let beat = HEARTBEAT_MS.load(Ordering::Relaxed);
            let silent = (now.duration_since(origin).as_millis() as u64).saturating_sub(beat);
            if beat > 0 && silent > 3000 && !overslept {
                if !reported {
                    eh_shared::diagnostics::warn("ui.hang", "Interface is not responding for more than 3 s");
                    reported = true;
                }
            } else if silent <= 3000 {
                if reported {
                    eh_shared::diagnostics::info("ui.hang", "Interface is responding again");
                }
                reported = false;
            }
        }
    });
}

/// Раз в минуту — сводка времени отрисовки кадра (медиана, p95, максимум): по журналу
/// у пользователя видно, тянет ли его видеокарта интерфейс, без отдельных замеров.
fn minute_stats(f: &mut Frames, render: f32, now: Instant) {
    let since = *f.minute_since.get_or_insert(now);
    if f.minute.len() < 20_000 {
        f.minute.push(render);
    }
    if now.duration_since(since).as_secs() < 60 {
        return;
    }
    let mut v = std::mem::take(&mut f.minute);
    f.minute_since = Some(now);
    if v.len() < 30 {
        return;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    let at = |q: f32| v[((v.len() - 1) as f32 * q) as usize];
    eh_shared::diagnostics::debug(
        "render.stats",
        &format!("{} frames/min, render median {:.1} ms, p95 {:.1} ms, max {:.1} ms", v.len(), at(0.5), at(0.95), at(1.0)),
    );
}

/// Начать сценарный замер: журнал кадров очищается.
#[cfg(feature = "ui-script")]
pub fn start_recording() {
    FRAMES.with(|f| {
        let mut f = f.borrow_mut();
        f.recording = true;
        f.renders.clear();
        f.intervals.clear();
    });
}

/// Закончить замер: (время отрисовки, интервалы между кадрами), мс.
#[cfg(feature = "ui-script")]
pub fn stop_recording() -> (Vec<f32>, Vec<f32>) {
    FRAMES.with(|f| {
        let mut f = f.borrow_mut();
        f.recording = false;
        (std::mem::take(&mut f.renders), std::mem::take(&mut f.intervals))
    })
}
