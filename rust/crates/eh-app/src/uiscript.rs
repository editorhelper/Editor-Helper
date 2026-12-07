//! Сценарная проверка интерфейса (только сборка с фичей `ui-script`). Приложение само
//! выполняет шаги из файла `EH_UI_SCRIPT`: находит элементы по доступной подписи и
//! нажимает их событиями мыши внутри окна Slint — системный ввод не используется,
//! фокус у других окон не отбирается. Итог пишется в `<EH_SNAPSHOT_DIR>/script.log`.
//!
//! Шаги (по одному в строке, `#` — комментарий):
//!   page <имя>            перейти на страницу (как в snapshot.rs)
//!   wait <мс>             пауза
//!   timeout <мс>          предел ожидания для waitfor/gone (по умолчанию 8000)
//!   waitfor <подпись>     ждать видимый элемент
//!   gone <подпись>        ждать, пока элемент пропадёт
//!   expect <подпись>      элемент виден сейчас
//!   absent <подпись>      элемента сейчас нет
//!   click <подпись>       щелчок мышью по центру элемента
//!   act <подпись>         действие по умолчанию (для элементов вне видимой области)
//!   checkall <подпись>    включить все созданные переключатели с этой подписью
//!   clickin <строка> | <кнопка>  кнопка в строке списка с текстом ровно <строка>
//!   stoponfail            после первой ошибки сценарий останавливается
//!   wheel <x> <y> <dy>    колесо мыши в точке окна
//!   type <подпись> | <текст>  ввести текст в поле
//!   scroll <подпись> <dy> прокрутка колесом над элементом
//!   key <клавиша>         нажатие в окне: Escape, Enter, Tab, Up, Down, Home, End,
//!                         PageUp, PageDown или символ
//!   testmenu <n> <x> <верх> <низ>  меню выбора из n версий у кнопки (верх и низ кнопки);
//!                         выбранный пункт пишется в журнал
//!   login <имя>           вход через Development-вход локального сервера
//!   snap <имя>            снимок окна
//!   note <текст>          строка в журнал
//!   frames <имя> <кол-во> <мс> [| действие]  серия снимков с отметками времени; действие
//!                         (clickc <подпись>, hover <подпись>, key <клавиша>, page <имя>,
//!                         leave) выполняется прямо перед первым кадром, без пауз
//!   fps start | fps stop <метка>  счёт кадров окна: частота, время отрисовки, рывки
//! Подпись с `~` в начале ищется по вхождению, иначе — точное совпадение.

use std::cell::Cell;
use std::io::Write as _;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use i_slint_backend_testing::{ElementHandle, ElementRoot};
use slint::platform::PointerEventButton;
use slint::{ComponentHandle, Model};

use crate::app::{post, App};

thread_local! {
    static LOG: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
    static LOG_SCROLL: std::cell::Cell<f32> = const { std::cell::Cell::new(0.0) };
}

/// Начало сценарного замера: время и процессорное время процесса.
#[derive(Default)]
struct FrameStats {
    started: Option<Instant>,
    cpu_start: f64,
}

thread_local! {
    static FRAMES: std::cell::RefCell<FrameStats> = std::cell::RefCell::new(FrameStats::default());
}

/// Процессорное время процесса (пользователь + ядро), мс. Не зависит от видеокарты и
/// рендерера: им сравниваются варианты анимаций на одинаковых действиях.
fn cpu_ms() -> f64 {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
        let mut t = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
        // SAFETY: четыре FILETIME на стеке, псевдодескриптор текущего процесса
        let ok = unsafe { GetProcessTimes(GetCurrentProcess(), &mut t[0], &mut t[1], &mut t[2], &mut t[3]) };
        if ok != 0 {
            let v = |f: &FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 / 10_000.0;
            return v(&t[2]) + v(&t[3]);
        }
    }
    0.0
}

fn percentile(values: &[f32], p: f32) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    let mut v = values.to_vec();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[((v.len() - 1) as f32 * p).round() as usize]
}

/// События приложения (тосты) в журнал сценария — видно, что именно ответило приложение.
pub fn trace(line: &str) {
    LOG.with(|l| {
        if let Some(path) = l.borrow().as_ref() {
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = writeln!(f, "     · {line}");
            }
        }
    });
}

pub fn maybe_start(app: &Rc<App>, dir: PathBuf) -> bool {
    let Some(script) = std::env::var_os("EH_UI_SCRIPT").map(PathBuf::from) else { return false };
    LOG.with(|l| *l.borrow_mut() = Some(dir.join("script.log")));
    let text = std::fs::read_to_string(&script).unwrap_or_default();
    let text = text.trim_start_matches('\u{feff}').to_string();
    let weak = Rc::downgrade(app);
    let _ = slint::spawn_local(async move {
        let mut run = Runner { weak, dir, timeout: Duration::from_millis(8000), failed: Cell::new(0) };
        run.line("START");
        let mut stop_on_fail = false;
        for (n, raw) in text.lines().enumerate() {
            let step = raw.trim();
            if step.is_empty() || step.starts_with('#') {
                continue;
            }
            // Сценарии, которые что-то меняют: после первой ошибки дальше не идём
            if step == "stoponfail" {
                stop_on_fail = true;
                continue;
            }
            match run.step(step).await {
                Ok(()) => run.line(&format!("ok   {:>3}: {step}", n + 1)),
                Err(e) => {
                    run.failed.set(run.failed.get() + 1);
                    run.line(&format!("FAIL {:>3}: {step} — {e}", n + 1));
                    run.snap(&format!("fail-{:03}", n + 1));
                    if stop_on_fail {
                        run.line("STOP: stoponfail");
                        break;
                    }
                }
            }
        }
        let verdict = if run.failed.get() == 0 { "RESULT: PASS".to_string() } else { format!("RESULT: FAIL ({})", run.failed.get()) };
        run.line(&verdict);
        let _ = slint::quit_event_loop();
    });
    true
}

struct Runner {
    weak: std::rc::Weak<App>,
    dir: PathBuf,
    timeout: Duration,
    failed: Cell<u32>,
}

impl Runner {
    fn app(&self) -> Result<Rc<App>, String> {
        self.weak.upgrade().ok_or_else(|| "приложение закрыто".to_string())
    }

    fn line(&self, s: &str) {
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(self.dir.join("script.log")) {
            let _ = writeln!(f, "{s}");
        }
    }

    fn snap(&self, name: &str) {
        let Ok(app) = self.app() else { return };
        if let Ok(buf) = app.ui().window().take_snapshot() {
            let _ = image::save_buffer(self.dir.join(format!("{name}.png")), buf.as_bytes(), buf.width(), buf.height(), image::ColorType::Rgba8);
        }
    }

    /// Видимые элементы с подписью: ненулевой размер, не прозрачны, центр внутри окна.
    fn find(&self, label: &str) -> Result<Vec<ElementHandle>, String> {
        let app = self.app()?;
        let ui = app.ui();
        let size = ui.window().size().to_logical(ui.window().scale_factor());
        let all: Vec<ElementHandle> = if let Some(part) = label.strip_prefix('~') {
            let part = part.to_string();
            ui.root_element().query_descendants().match_predicate(move |e| e.accessible_label().is_some_and(|l| l.contains(part.as_str()))).find_all()
        } else {
            ElementHandle::find_by_accessible_label(&ui, label).collect()
        };
        Ok(all
            .into_iter()
            .filter(|e| {
                let s = e.size();
                let p = e.absolute_position();
                let (cx, cy) = (p.x + s.width / 2.0, p.y + s.height / 2.0);
                s.width > 0.5 && s.height > 0.5 && e.computed_opacity() > 0.05 && cx >= 0.0 && cy >= 0.0 && cx <= size.width && cy <= size.height
            })
            .collect())
    }

    /// Из одинаковых подписей — верхний по отрисовке (последний в дереве): то, что видит и
    /// нажимает человек, например «Закрыть» в оверлее, а не кнопка закрытия окна.
    fn first(&self, label: &str) -> Result<ElementHandle, String> {
        self.find(label)?.into_iter().last().ok_or_else(|| format!("не найден видимый элемент «{label}»"))
    }

    async fn wait_until(&self, label: &str, present: bool) -> Result<(), String> {
        let start = Instant::now();
        loop {
            let found = !self.find(label)?.is_empty();
            if found == present {
                return Ok(());
            }
            if start.elapsed() > self.timeout {
                return Err(format!("за {} мс {}", self.timeout.as_millis(), if present { "не появился" } else { "не исчез" }));
            }
            sleep(Duration::from_millis(100)).await;
        }
    }

    async fn step(&mut self, step: &str) -> Result<(), String> {
        let (cmd, arg) = step.split_once(char::is_whitespace).map(|(c, a)| (c, a.trim())).unwrap_or((step, ""));
        match cmd {
            "headerlong" => {
                let app = self.app()?;
                app.ui().set_account_text("Long account display name for header layout validation only".into());
                app.ui().set_signed_in(true);
                app.ui().set_account_role("CUSTOM ROLE WITH A LONG LABEL".into());
                Ok(())
            }
            "logfixture" => {
                eh_shared::diagnostics::info("catalog", "Catalog fixture ready");
                eh_shared::diagnostics::warn("install.extract.multi-volume", &"Long diagnostic message with a readable continuation. ".repeat(30));
                eh_shared::diagnostics::error("fixture", "Safe diagnostic error fixture; no operation was performed");
                eh_shared::diagnostics::debug("fixture", "Safe debug fixture");
                Ok(())
            }
            "coversready" => {
                let expected: usize = arg.trim().parse().map_err(|_| "coversready <minimum card count>")?;
                let start = Instant::now();
                loop {
                    let app = self.app()?;
                    let mut count = 0;
                    let mut ready = 0;
                    for model in app.row_models.borrow().iter() {
                        for index in 0..model.row_count() {
                            if let Some(card) = model.row_data(index) {
                                count += 1;
                                if card.has_cover {
                                    ready += 1;
                                }
                            }
                        }
                    }
                    if count >= expected && ready == count && !app.ui().get_catalog_loading() {
                        self.line(&format!("COVERS_READY cards={count} elapsed_ms={:.3}", start.elapsed().as_secs_f64() * 1000.));
                        return Ok(());
                    }
                    if start.elapsed() > self.timeout {
                        return Err(format!("covers ready {ready}/{count}, expected >= {expected}"));
                    }
                    sleep(Duration::from_millis(10)).await;
                }
            }
            "artready" => {
                let maximum: usize = arg.trim().parse().map_err(|_| "artready <maximum cached scenes>")?;
                let started = Instant::now();
                loop {
                    let app = self.app()?;
                    let count = app.cover_art.borrow().values().filter(|value| value.is_some()).count();
                    if count > maximum {
                        return Err(format!("too many eagerly prepared scenes: {count}"));
                    }
                    if count > 0 {
                        self.line(&format!("SCENES_CACHED {count}"));
                        return Ok(());
                    }
                    if started.elapsed() > self.timeout {
                        return Err("active cover scene not prepared".into());
                    }
                    sleep(Duration::from_millis(10)).await;
                }
            }
            "headercheck" => {
                let mut boxes = Vec::new();
                for label in [crate::strings::l("Logs"), crate::strings::l("Support"), "Telegram".to_string()] {
                    let button = self
                        .find(&label)?
                        .into_iter()
                        .find(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Button))
                        .ok_or("header action missing")?;
                    let p = button.absolute_position();
                    let size = button.size();
                    boxes.push((p.x, p.y, size.width, size.height));
                }
                for pair in boxes.windows(2) {
                    if (pair[0].1 - pair[1].1).abs() > 0.5
                        || (pair[0].2 - pair[1].2).abs() > 0.5
                        || (pair[0].3 - pair[1].3).abs() > 0.5
                        || pair[0].0 + pair[0].2 > pair[1].0 + 0.5
                    {
                        return Err(format!("header geometry: {boxes:?}"));
                    }
                }
                self.line(&format!("HEADER: {boxes:?}"));
                Ok(())
            }
            "tooltipcheck" => {
                let items = self.find(arg)?;
                let button =
                    items.iter().find(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Button)).ok_or("tooltip button missing")?;
                let tip = items.iter().find(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Text)).ok_or("tooltip missing")?;
                let b = button.absolute_position();
                let bs = button.size();
                let t = tip.absolute_position();
                let ts = tip.size();
                if t.y < b.y + bs.height || (t.x + ts.width / 2.0 - b.x - bs.width / 2.0).abs() > 1.0 {
                    return Err("tooltip not anchored to button".into());
                }
                self.line(&format!("TOOLTIP {arg}: {t:?} {ts:?}"));
                Ok(())
            }
            "logburst" => {
                let n: usize = arg.parse().map_err(|_| "logburst: count")?;
                if n > 100_000 {
                    return Err("logburst: maximum 100000".into());
                }
                self.app()?.rt.spawn_blocking(move || {
                    for i in 0..n {
                        eh_shared::diagnostics::debug("ui-load-test", &format!("diagnostic event {i}"));
                    }
                    eh_shared::diagnostics::info("ui-load-test", "burst complete");
                });
                Ok(())
            }
            "logscroll" => {
                let ui = self.app()?.ui();
                let current = ui.get_logs_scroll_offset();
                match arg.trim() {
                    "save" => LOG_SCROLL.with(|s| s.set(current)),
                    "moved" => {
                        if LOG_SCROLL.with(|s| (s.get() - current).abs()) < 10.0 {
                            return Err("log viewport did not scroll".into());
                        }
                    }
                    "paused" => {
                        if ui.get_logs_follow() {
                            return Err("log follow still enabled".into());
                        }
                    }
                    _ => return Err("logscroll save|moved|paused".into()),
                }
                self.line(&format!("LOGSCROLL {arg}: {current}"));
                Ok(())
            }
            "logcheck" => {
                let logger = eh_shared::diagnostics::global().ok_or("logger not initialized")?;
                let (_, rows, _, _) = logger.snapshot();
                if rows.len() > 2000 {
                    return Err("unbounded log history".into());
                }
                if rows.iter().any(|e| e.message.contains("Bearer test-secret")) {
                    return Err("unmasked log".into());
                }
                let app = self.app()?;
                let ui = app.ui();
                let query = ui.get_logs_query().to_lowercase();
                for row in ui.get_logs_rows().iter() {
                    let allowed = match row.level.as_str() {
                        "INFO" => ui.get_logs_info(),
                        "WARN" => ui.get_logs_warn(),
                        "ERROR" => ui.get_logs_error(),
                        "DEBUG" => ui.get_logs_debug(),
                        _ => false,
                    };
                    if !allowed {
                        return Err("disabled level visible".into());
                    }
                    if !query.is_empty() && !format!("{} {} {} {}", row.time, row.level, row.component, row.message).to_lowercase().contains(&query) {
                        return Err("search mismatch".into());
                    }
                }
                self.line(&format!("---- log memory: {} / 2000", rows.len()));
                Ok(())
            }
            "logcount" => {
                let expected: usize = arg.parse().map_err(|_| "logcount: count")?;
                let count = self.app()?.ui().get_logs_rows().row_count();
                if count != expected {
                    return Err(format!("logcount: expected {expected}, got {count}"));
                }
                Ok(())
            }
            "page" => {
                crate::snapshot::navigate(&self.app()?, arg);
                Ok(())
            }
            // замер перехода: tab <страница> <мс наблюдения> <подпись, которая должна появиться>
            "tab" => {
                let mut parts = arg.splitn(3, ' ');
                let page = parts.next().ok_or("tab <страница> <мс> <подпись>")?.to_string();
                let settle: u64 = parts.next().and_then(|v| v.parse().ok()).ok_or("мс — число")?;
                let label = parts.next().ok_or("нет подписи")?.trim().to_string();
                let app = self.app()?;
                crate::perf::start_recording();
                let started = Instant::now();
                crate::snapshot::navigate(&app, &page);
                let call = started.elapsed().as_secs_f32() * 1000.0;
                let mut shown = None;
                while started.elapsed() < Duration::from_millis(settle) {
                    if shown.is_none() && !self.find(&label)?.is_empty() {
                        shown = Some(started.elapsed().as_secs_f32() * 1000.0);
                    }
                    sleep(Duration::from_millis(16)).await;
                }
                let (renders, intervals) = crate::perf::stop_recording();
                let long = intervals.iter().filter(|i| **i > 33.4).count();
                self.line(&format!(
                    "TAB {page}: вызов {call:.1} мс; «{label}» через {}; кадров {}, отрисовка макс {:.1} мс; интервал макс {:.1} мс, p95 {:.1}; дольше 33 мс: {long}",
                    shown.map(|s| format!("{s:.0} мс")).unwrap_or_else(|| "—".into()),
                    renders.len(),
                    percentile(&renders, 1.0),
                    percentile(&intervals, 1.0),
                    percentile(&intervals, 0.95),
                ));
                shown.map(|_| ()).ok_or_else(|| format!("«{label}» не появился"))
            }
            "wait" => {
                sleep(Duration::from_millis(arg.parse().map_err(|_| "нужно число мс")?)).await;
                Ok(())
            }
            "timeout" => {
                self.timeout = Duration::from_millis(arg.parse().map_err(|_| "нужно число мс")?);
                Ok(())
            }
            "waitfor" => self.wait_until(arg, true).await,
            "gone" => self.wait_until(arg, false).await,
            "expect" => self.first(arg).map(|_| ()),
            // Перерисовать страницу программы, как это делает каждый шаг задачи или наведение
            "rerender" => {
                self.app()?.render_detail();
                Ok(())
            }
            // Все элементы с подписью полностью проявлены: «opaque ~#» сразу после действия
            // ловит пересозданные теги, которые заново проходят анимацию появления
            "opaque" => {
                let app = self.app()?;
                let ui = app.ui();
                let (part, exact) = match arg.strip_prefix('~') {
                    Some(p) => (p.to_string(), false),
                    None => (arg.to_string(), true),
                };
                let all = ui
                    .root_element()
                    .query_descendants()
                    .match_predicate(move |e| e.accessible_label().is_some_and(|l| if exact { l.as_str() == part } else { l.contains(part.as_str()) }))
                    .find_all();
                let shown: Vec<f32> = all.iter().filter(|e| e.size().width > 0.5 && e.size().height > 0.5).map(|e| e.computed_opacity()).collect();
                match shown.iter().copied().fold(None, |m: Option<f32>, o| Some(m.map_or(o, |m| m.min(o)))) {
                    None => Err("элементов с такой подписью нет".into()),
                    Some(o) if o < 0.99 => Err(format!("прозрачность {o:.2} — элемент появляется заново")),
                    Some(_) => Ok(()),
                }
            }
            "absent" => match self.find(arg)?.len() {
                0 => Ok(()),
                n => Err(format!("виден ({n} шт.)")),
            },
            // английский интерфейс: на экране нет русского текста (кроме названия языка)
            "latin" => {
                let russian: Vec<String> = self
                    .find("~")?
                    .iter()
                    .filter_map(|e| e.accessible_label())
                    .map(|l| l.to_string())
                    .filter(|l| l.chars().any(|c| ('\u{0400}'..='\u{04FF}').contains(&c)) && l != "Русский")
                    .filter(|l| !arg.split('|').map(str::trim).any(|allowed| !allowed.is_empty() && l.contains(allowed)))
                    .collect();
                match russian.len() {
                    0 => Ok(()),
                    n => Err(format!("русский текст ({n}): {:?}", russian.iter().take(6).collect::<Vec<_>>())),
                }
            }
            "click" => {
                let e = self.first(arg)?;
                if e.accessible_enabled() == Some(false) {
                    return Err("элемент недоступен (disabled)".into());
                }
                let (p, s) = (e.absolute_position(), e.size());
                trace(&format!(
                    "click «{arg}» {:?} at {:.0},{:.0} {:.0}x{:.0}",
                    e.accessible_role(),
                    p.x + s.width / 2.0,
                    p.y + s.height / 2.0,
                    s.width,
                    s.height
                ));
                e.single_click(PointerEventButton::Left).await;
                // Даём отработать обработчикам и анимации нажатия
                sleep(Duration::from_millis(120)).await;
                Ok(())
            }
            // Тосты справа внизу перекрывают кнопки страницы ресурса (как и в C#-версии)
            "notoasts" => {
                let start = Instant::now();
                while self.app()?.ui().get_toasts().row_count() > 0 {
                    if start.elapsed() > Duration::from_secs(10) {
                        return Err("тосты не исчезли за 10 с".into());
                    }
                    sleep(Duration::from_millis(100)).await;
                }
                Ok(())
            }
            // Уведомление Windows тем же путём, что у событий (toast <ключ>): показ, затем
            // повтор того же события должен быть подавлен. Итог показа — в журнале (notify).
            "toast" => {
                let key = arg.trim();
                if key.is_empty() {
                    return Err("toast <ключ>".into());
                }
                let app = self.app()?;
                let lines = vec!["Проверка уведомлений: откройте установленное.".to_string()];
                let first = app.notify_event(key, "Editor Helper", lines.clone(), Some("Открыть".into()), crate::notify::Target::Installed, crate::tray::Kind::Info);
                let repeat = app.notify_event(key, "Editor Helper", lines, None, crate::notify::Target::Installed, crate::tray::Kind::Info);
                self.line(&format!("TOAST {key}: first={first} repeat={repeat} registered={}", app.toasts_ready.get()));
                if !first || repeat {
                    return Err("повтор уведомления не подавлен или первое не отправлено".into());
                }
                Ok(())
            }
            // Щелчок или наведение в точку элемента: доли ширины и высоты (0.9 0.4 — правее
            // и ниже центра). Берётся сам элемент-кнопка, а не его текст.
            "clickat" | "hoverat" => {
                let (position, label) = self.point_in(arg)?;
                trace(&format!("{cmd} «{label}» в {:.0},{:.0}", position.x, position.y));
                let app = self.app()?;
                let ui = app.ui();
                let window = ui.window();
                window.dispatch_event(slint::platform::WindowEvent::PointerMoved { position });
                if cmd == "clickat" {
                    let button = PointerEventButton::Left;
                    window.dispatch_event(slint::platform::WindowEvent::PointerPressed { position, button });
                    window.dispatch_event(slint::platform::WindowEvent::PointerReleased { position, button });
                }
                sleep(Duration::from_millis(150)).await;
                Ok(())
            }
            // Ни одного скачивания или установки не запускалось
            // Сбросить кэш системных списков (как после установки): следующая проверка читает реестр сразу
            "invalidate" => {
                (self.app()?.installs.context().invalidate)();
                Ok(())
            }
            // Окно стенда открыто без фокуса, а от фокуса зависит, показывать ли уведомление.
            // «active on» — считать окно активным, как у пользователя, который смотрит на него
            "active" => {
                crate::window::ACTIVE.store(arg.trim() != "off", std::sync::atomic::Ordering::Relaxed);
                Ok(())
            }
            // Сейчас ничего не выполняется (завершённые задачи не в счёт)
            "idle" => {
                if self.app()?.installs.has_active_jobs() {
                    return Err("идёт задача, а не должна".into());
                }
                Ok(())
            }
            "nojobs" => {
                let n = self.app()?.job_count();
                if n == 0 {
                    Ok(())
                } else {
                    Err(format!("запущено задач: {n} — просмотр каталога не должен ничего скачивать"))
                }
            }
            "resize" => {
                let (w, h) = arg.split_once(' ').ok_or("формат: resize <ширина> <высота>")?;
                let (w, h): (f32, f32) = (w.trim().parse().map_err(|_| "ширина — число")?, h.trim().parse().map_err(|_| "высота — число")?);
                self.app()?.ui().window().set_size(slint::LogicalSize::new(w, h));
                sleep(Duration::from_millis(400)).await;
                Ok(())
            }
            "hover" => {
                let e = self.first(arg)?;
                let (p, s) = (e.absolute_position(), e.size());
                let app = self.app()?;
                let position = slint::LogicalPosition::new(p.x + s.width / 2.0, p.y + s.height / 2.0);
                app.ui().window().dispatch_event(slint::platform::WindowEvent::PointerMoved { position });
                sleep(Duration::from_millis(150)).await;
                Ok(())
            }

            // Включить все переключатели с подписью, в том числе ниже видимой области
            // (у каждой версии карточки свой «Проверено»): действие то же, что у щелчка
            "checkall" => {
                let app = self.app()?;
                let ui = app.ui();
                let toggles: Vec<ElementHandle> = ElementHandle::find_by_accessible_label(&ui, arg)
                    .filter(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Checkbox))
                    .collect();
                let mut switched = 0;
                for t in &toggles {
                    if t.accessible_checked() == Some(false) {
                        t.invoke_accessible_default_action();
                        switched += 1;
                    }
                }
                sleep(Duration::from_millis(150)).await;
                let left = toggles.iter().filter(|t| t.accessible_checked() == Some(false)).count();
                trace(&format!("checkall «{arg}»: всего {}, включено {switched}, осталось выключенных {left}", toggles.len()));
                if left > 0 {
                    return Err(format!("не включились: {left}"));
                }
                Ok(())
            }
            // Кнопка в строке списка, где есть текст ровно <строка>: из кнопок с подписью
            // берётся ближайшая по вертикали к этому тексту (в пределах высоты строки)
            "clickin" => {
                let (row, button) = arg.split_once('|').ok_or("формат: clickin <текст строки> | <подпись кнопки>")?;
                let (row, button) = (row.trim(), button.trim());
                let rows: Vec<ElementHandle> =
                    self.find(row)?.into_iter().filter(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Text)).collect();
                let anchor = match rows.as_slice() {
                    [one] => one.clone(),
                    [] => return Err(format!("не найдена строка «{row}»")),
                    many => return Err(format!("строк «{row}» несколько ({})", many.len())),
                };
                let ay = anchor.absolute_position().y + anchor.size().height / 2.0;
                let target = self
                    .find(button)?
                    .into_iter()
                    .filter(|e| e.accessible_role() != Some(i_slint_backend_testing::AccessibleRole::Text))
                    .map(|e| {
                        let cy = e.absolute_position().y + e.size().height / 2.0;
                        ((cy - ay).abs(), e)
                    })
                    .filter(|(d, _)| *d < 60.0)
                    .min_by(|a, b| a.0.total_cmp(&b.0))
                    .map(|(_, e)| e)
                    .ok_or_else(|| format!("в строке «{row}» нет кнопки «{button}»"))?;
                if target.accessible_enabled() == Some(false) {
                    return Err("кнопка недоступна (disabled)".into());
                }
                let (p, s) = (target.absolute_position(), target.size());
                trace(&format!("clickin «{row}» → «{button}» at {:.0},{:.0}", p.x + s.width / 2.0, p.y + s.height / 2.0));
                target.single_click(PointerEventButton::Left).await;
                sleep(Duration::from_millis(120)).await;
                Ok(())
            }
            "act" => {
                // Действие есть у кнопки, а не у её текста с той же подписью
                let all = self.find(arg)?;
                let target = all
                    .iter()
                    .rev()
                    .find(|e| e.accessible_role() != Some(i_slint_backend_testing::AccessibleRole::Text))
                    .or(all.last())
                    .ok_or_else(|| format!("не найден видимый элемент «{arg}»"))?;
                target.invoke_accessible_default_action();
                sleep(Duration::from_millis(120)).await;
                Ok(())
            }
            "type" => {
                let (label, text) = arg.split_once('|').ok_or("формат: type <подпись> | <текст>")?;
                // Подсказка в пустом поле имеет ту же подпись — нужно само поле ввода
                let field = self
                    .find(label.trim())?
                    .into_iter()
                    .filter(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::TextInput))
                    .last()
                    .ok_or_else(|| format!("нет поля ввода «{}»", label.trim()))?;
                field.set_accessible_value(text.strip_prefix(' ').unwrap_or(text).to_string());
                sleep(Duration::from_millis(120)).await;
                Ok(())
            }
            // Перетаскивание окна без мыши: как при захвате за заголовок, Windows шлёт
            // WM_ENTERSIZEMOVE и крутит свой вложенный цикл сообщений, пока окно двигается;
            // обычный цикл событий в это время стоит. Здесь — тот же вложенный цикл, окно
            // ходит туда-обратно и возвращается на место. Курсор и фокус не трогаются.
            #[cfg(windows)]
            "dragsim" | "resizesim" => {
                let ms: u64 = arg.trim().parse().map_err(|_| "формат: dragsim|resizesim <мс>")?;
                let app = self.app()?;
                let hwnd = crate::window::hwnd_of(app.ui().window()).ok_or("нет окна")?;
                crate::window::request_simulated_move(hwnd, Duration::from_millis(ms), cmd == "resizesim");
                // Цикл идёт из оконной процедуры; сценарий продолжится, когда он закончится
                sleep(Duration::from_millis(ms + 100)).await;
                Ok(())
            }
            // Переменная окружения процесса (наследуют запущенные установщики стенда):
            // setenv EH_DEMO_UNINSTALL cancel — тестовый деинсталлятор «нажмёт Отмена»
            "setenv" => {
                let (k, v) = arg.trim().split_once(' ').map(|(k, v)| (k.trim(), v.trim())).unwrap_or((arg.trim(), ""));
                if !k.starts_with("EH_DEMO_") {
                    return Err("setenv меняет только переменные стенда EH_DEMO_*".into());
                }
                if v.is_empty() {
                    std::env::remove_var(k);
                } else {
                    std::env::set_var(k, v);
                }
                Ok(())
            }
            // Удалить файл тестовой программы стенда (только внутри EH_DEMO_INSTALL_ROOT):
            // demorm AutoFix 1.0/uninstall.exe — «деинсталлятор пропал»
            "demorm" => {
                let root = std::env::var("EH_DEMO_INSTALL_ROOT").map_err(|_| "EH_DEMO_INSTALL_ROOT не задан")?;
                let rel = arg.trim();
                if rel.is_empty() || rel.contains("..") || std::path::Path::new(rel).is_absolute() || rel.contains(':') {
                    return Err("путь — относительный, внутри папки стенда".into());
                }
                std::fs::remove_file(std::path::Path::new(&root).join(rel)).map_err(|e| e.to_string())?;
                Ok(())
            }
            // Записать тестовый файл (подменённые редакторы): «поставить» редактор между проверками
            "setfile" => {
                let (path, text) = arg.split_once('|').ok_or("формат: setfile <путь> | <текст>")?;
                // %FAKE% — файл подменённых редакторов этого запуска; %ИМЯ%\… — папка из
                // переменной окружения стенда
                let path = match path.trim() {
                    "%FAKE%" => std::env::var("EH_FAKE_EDITORS_FILE").map_err(|_| "EH_FAKE_EDITORS_FILE не задан")?,
                    p => match p.strip_prefix('%').and_then(|rest| rest.split_once('%')) {
                        Some((name, tail)) => format!("{}{tail}", std::env::var(name).map_err(|_| format!("{name} не задан"))?),
                        None => p.to_string(),
                    },
                };
                std::fs::write(&path, text.strip_prefix(' ').unwrap_or(text)).map_err(|e| e.to_string())?;
                Ok(())
            }
            // Колесо в точке окна (логические координаты): для длинных форм, где поле,
            // над которым крутили, само уезжает из вида
            "wheel" => {
                let v: Vec<f32> = arg.split_whitespace().filter_map(|s| s.parse().ok()).collect();
                let [x, y, dy] = v.as_slice() else { return Err("формат: wheel <x> <y> <dy>".into()) };
                let app = self.app()?;
                let ui = app.ui();
                let position = slint::LogicalPosition::new(*x, *y);
                ui.window().dispatch_event(slint::platform::WindowEvent::PointerMoved { position });
                ui.window().dispatch_event(slint::platform::WindowEvent::PointerScrolled { position, delta_x: 0.0, delta_y: *dy });
                sleep(Duration::from_millis(420)).await;
                Ok(())
            }
            "scroll" => {
                let (label, dy) = arg.rsplit_once(' ').ok_or("формат: scroll <подпись> <dy>")?;
                let dy: f32 = dy.parse().map_err(|_| "dy — число")?;
                self.first(label.trim())?.scroll(0.0, dy);
                // Колесо прокручивает плавно (~280 мс): ждём, пока позиция дойдёт до цели
                sleep(Duration::from_millis(420)).await;
                Ok(())
            }
            "key" => {
                let text: slint::SharedString = match arg {
                    "Escape" => slint::platform::Key::Escape.into(),
                    "Enter" => slint::platform::Key::Return.into(),
                    "Tab" => slint::platform::Key::Tab.into(),
                    "Up" => slint::platform::Key::UpArrow.into(),
                    "Down" => slint::platform::Key::DownArrow.into(),
                    "Home" => slint::platform::Key::Home.into(),
                    "End" => slint::platform::Key::End.into(),
                    "PageUp" => slint::platform::Key::PageUp.into(),
                    "PageDown" => slint::platform::Key::PageDown.into(),
                    other => other.into(),
                };
                let app = self.app()?;
                let ui = app.ui();
                ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressed { text: text.clone() });
                ui.window().dispatch_event(slint::platform::WindowEvent::KeyReleased { text });
                sleep(Duration::from_millis(150)).await;
                Ok(())
            }
            "login" => self.login(arg).await,
            "testmenu" => {
                let v: Vec<f32> = arg.split_whitespace().filter_map(|s| s.parse().ok()).collect();
                let [n, x, top, below] = v.as_slice() else { return Err("формат: testmenu <n> <x> <верх> <низ>".into()) };
                let items: Vec<crate::MenuItem> = (1..=*n as usize)
                    .map(|i| crate::MenuItem {
                        id: format!("v{i}").into(),
                        icon: "\u{E896}".into(),
                        text: format!("Версия {i}").into(),
                        hint: if i % 3 == 0 { "установщик".into() } else { Default::default() },
                        accent: false,
                    })
                    .collect();
                self.app()?.show_menu_at("Какую версию установить?", &format!("Тест: {n} версий"), items, *x, *top, *below, |_, id| trace(&format!("выбрано {id}")));
                sleep(Duration::from_millis(450)).await;
                Ok(())
            }
            "snap" => {
                self.snap(arg);
                Ok(())
            }
            "metrics" => {
                // Область перетаскивания окна: всё в верхней панели левее кнопок справа
                let app = self.app()?;
                let ui = app.ui();
                let width = ui.window().size().to_logical(ui.window().scale_factor()).width;
                let caption = ui.get_caption_area_width();
                self.line(&format!("---- окно {width:.0}, кнопки справа {caption:.0}, перетаскивание {:.0}", width - caption));
                if caption > width / 2.0 {
                    return Err("область кнопок шире половины окна — заголовок почти не перетаскивается".into());
                }
                Ok(())
            }
            "note" => {
                self.line(&format!("---- {arg}"));
                Ok(())
            }
            // Память процесса: рабочий набор и частные байты
            #[cfg(windows)]
            "mem" => {
                use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
                use windows_sys::Win32::System::Threading::GetCurrentProcess;
                // SAFETY: структура обнулена, размер передан; дескриптор текущего процесса не закрывается
                let c = unsafe {
                    let mut c: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
                    c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
                    K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c as *mut _ as *mut _, c.cb);
                    c
                };
                let mb = |b: usize| b as f64 / 1048576.0;
                self.line(&format!(
                    "MEM {arg}: рабочий набор {:.0} МБ (пик {:.0}), частная {:.0} МБ",
                    mb(c.WorkingSetSize),
                    mb(c.PeakWorkingSetSize),
                    mb(c.PrivateUsage)
                ));
                Ok(())
            }
            "fps" => {
                let (sub, label) = arg.split_once(' ').unwrap_or((arg, ""));
                match sub {
                    "start" => {
                        FRAMES.with(|f| *f.borrow_mut() = FrameStats { started: Some(Instant::now()), cpu_start: cpu_ms() });
                        crate::perf::start_recording();
                        Ok(())
                    }
                    "stop" => {
                        let (renders, intervals) = crate::perf::stop_recording();
                        let lite = self.app()?.ui().global::<crate::Theme>().get_lite();
                        let line = FRAMES.with(|f| {
                            let f = f.borrow();
                            let secs = f.started.map(|s| s.elapsed().as_secs_f32()).unwrap_or(0.0).max(0.001);
                            let frames = renders.len();
                            let avg = if frames > 0 { renders.iter().sum::<f32>() / frames as f32 } else { 0.0 };
                            let long = intervals.iter().filter(|i| **i > 33.4).count();
                            let cpu = (cpu_ms() - f.cpu_start) / (secs as f64 * 1000.0) * 100.0;
                            format!(
                                "FPS {label}{}: ЦП {cpu:.0}% ядра; {frames} кадров за {secs:.2} с = {:.1} кадр/с; отрисовка ср {avg:.2} мс, p95 {:.2}, макс {:.2}; интервал p95 {:.1} мс, макс {:.1}; кадров дольше 33 мс: {long}",
                                if lite { " [облегчённый]" } else { "" },
                                frames as f32 / secs,
                                percentile(&renders, 0.95),
                                percentile(&renders, 1.0),
                                percentile(&intervals, 0.95),
                                percentile(&intervals, 1.0),
                            )
                        });
                        self.line(&line);
                        Ok(())
                    }
                    _ => Err("fps start | fps stop <метка>".into()),
                }
            }
            "frames" => {
                let (spec, action) = arg.split_once('|').map(|(s, a)| (s.trim(), Some(a.trim()))).unwrap_or((arg, None));
                let mut parts = spec.split_whitespace();
                let name = parts.next().ok_or("формат: frames <имя> <кол-во> <мс> [| действие]")?.to_string();
                let count: usize = parts.next().and_then(|v| v.parse().ok()).ok_or("кол-во — число")?;
                let every: u64 = parts.next().and_then(|v| v.parse().ok()).ok_or("интервал — число мс")?;
                let app = self.app()?;
                if let Some(action) = action {
                    let (verb, target) = action.split_once(' ').map(|(v, t)| (v, t.trim())).unwrap_or((action, ""));
                    let ui = app.ui();
                    let window = ui.window();
                    match verb {
                        "clickc" | "hover" => {
                            let e = self.first(target)?;
                            let (p, s) = (e.absolute_position(), e.size());
                            let position = slint::LogicalPosition::new(p.x + s.width / 2.0, p.y + s.height / 2.0);
                            window.dispatch_event(slint::platform::WindowEvent::PointerMoved { position });
                            if verb == "clickc" {
                                let button = PointerEventButton::Left;
                                window.dispatch_event(slint::platform::WindowEvent::PointerPressed { position, button });
                                window.dispatch_event(slint::platform::WindowEvent::PointerReleased { position, button });
                            }
                        }
                        "hoverat" | "clickat" => {
                            let (position, _) = self.point_in(target)?;
                            window.dispatch_event(slint::platform::WindowEvent::PointerMoved { position });
                            if verb == "clickat" {
                                let button = PointerEventButton::Left;
                                window.dispatch_event(slint::platform::WindowEvent::PointerPressed { position, button });
                                window.dispatch_event(slint::platform::WindowEvent::PointerReleased { position, button });
                            }
                        }
                        "leave" => window.dispatch_event(slint::platform::WindowEvent::PointerExited),
                        // Действие по умолчанию (как клавиатура): открытие карточки без перелёта обложки
                        "act" => {
                            let all = self.find(target)?;
                            let e = all
                                .iter()
                                .find(|e| e.accessible_role() != Some(i_slint_backend_testing::AccessibleRole::Text))
                                .ok_or_else(|| format!("нет действия у «{target}»"))?;
                            e.invoke_accessible_default_action();
                        }
                        "wheel" => {
                            let (label, dy) = target.rsplit_once(' ').ok_or("wheel <подпись> <dy>")?;
                            let dy: f32 = dy.parse().map_err(|_| "dy — число")?;
                            self.first(label.trim())?.scroll(0.0, dy);
                        }
                        "key" => {
                            let text: slint::SharedString = match target {
                                "Escape" => slint::platform::Key::Escape.into(),
                                other => other.into(),
                            };
                            window.dispatch_event(slint::platform::WindowEvent::KeyPressed { text: text.clone() });
                            window.dispatch_event(slint::platform::WindowEvent::KeyReleased { text });
                        }
                        "page" => crate::snapshot::navigate(&app, target),
                        other => return Err(format!("неизвестное действие «{other}»")),
                    }
                }
                let start = Instant::now();
                let mut shots = vec![];
                for _ in 0..count {
                    if let Ok(buf) = app.ui().window().take_snapshot() {
                        shots.push((start.elapsed().as_millis(), buf));
                    }
                    sleep(Duration::from_millis(every)).await;
                }
                let times: Vec<String> = shots.iter().map(|(ms, _)| ms.to_string()).collect();
                for (i, (_, buf)) in shots.iter().enumerate() {
                    let _ = image::save_buffer(self.dir.join(format!("{name}-{i:02}.png")), buf.as_bytes(), buf.width(), buf.height(), image::ColorType::Rgba8);
                }
                self.line(&format!("FRAMES {name}: {} кадров, мс: {}", shots.len(), times.join(" ")));
                Ok(())
            }
            other => Err(format!("неизвестный шаг «{other}»")),
        }
    }

    /// «Подпись 0.9 0.4» — точка элемента в долях его ширины и высоты. Берётся сам
    /// элемент-кнопка (карточка), а не его текст с той же подписью.
    fn point_in<'a>(&self, arg: &'a str) -> Result<(slint::LogicalPosition, &'a str), String> {
        let mut parts = arg.rsplitn(3, ' ');
        let fy: f32 = parts.next().and_then(|v| v.parse().ok()).ok_or("формат: <подпись> <доля x> <доля y>")?;
        let fx: f32 = parts.next().and_then(|v| v.parse().ok()).ok_or("формат: <подпись> <доля x> <доля y>")?;
        let label = parts.next().ok_or("нет подписи")?.trim();
        let all = self.find(label)?;
        let e = all
            .iter()
            .rev()
            .find(|e| e.accessible_role() != Some(i_slint_backend_testing::AccessibleRole::Text))
            .or(all.last())
            .cloned()
            .ok_or_else(|| format!("не найден видимый элемент «{label}»"))?;
        let (p, s) = (e.absolute_position(), e.size());
        Ok((slint::LogicalPosition::new(p.x + s.width * fx, p.y + s.height * fy), label))
    }

    /// Development-вход локального стенда; дальше — тот же путь, что после Telegram-входа.
    async fn login(&self, name: &str) -> Result<(), String> {
        let app = self.app()?;
        let session = app.session_or_create();
        let (tx, rx) = tokio::sync::oneshot::channel::<Result<(), String>>();
        let name = name.to_string();
        app.rt.spawn(async move {
            let result = async {
                let ch = session.start_development_login(&name).await.map_err(|e| e.to_string())?;
                let code = ch.code.clone().ok_or("сервер не вернул код")?;
                session.complete_development_login(&ch.request_id, &code).await.map_err(|e| e.to_string())
            }
            .await;
            post(move |app| match result {
                Ok(user) => {
                    app.on_account_changed(Some(user), true);
                    // Как после Telegram-входа: окно входа (если открыто) закрывается само
                    if app.ui().get_auth_open() {
                        app.close_auth();
                    }
                    let _ = tx.send(Ok(()));
                }
                Err(e) => {
                    let _ = tx.send(Err(e));
                }
            });
        });
        rx.await.map_err(|_| "вход прерван".to_string())?
    }
}

async fn sleep(d: Duration) {
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    slint::Timer::single_shot(d, move || {
        let _ = tx.send(());
    });
    let _ = rx.await;
}
