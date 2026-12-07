//! Безрамочное окно в духе WindowChrome из C#: системная рамка и заголовок спрятаны
//! (WM_NCCALCSIZE), но Windows видит обычное окно — работают Aero Snap, анимация
//! сворачивания, тень и скругление DWM. Перетаскивание — за верхнюю панель, размер — за
//! края (WM_NCHITTEST). Развёрнутое окно не выходит за рабочую область монитора.
//!
//! Перетаскивание и изменение размера Windows ведёт своим вложенным циклом сообщений
//! (между WM_ENTERSIZEMOVE и WM_EXITSIZEMOVE), и цикл событий winit в это время стоит:
//! таймеры и анимации Slint не тикали, и всё, кроме самого окна, замирало (замер: 0 кадров
//! за 3 с перемещения, затем рывок 250 мс). Теперь на время цикла окно заводит системный
//! таймер: его WM_TIMER Windows доставляет и внутри своего цикла, и по нему приложение
//! продвигает таймеры и анимации Slint, а перерисовка идёт обычным WM_PAINT.
//! Живой фон стоит только пока тянут за край (размер меняется каждый кадр).

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

/// Метрики разметки для hit-test (в физических пикселях): высота верхней панели и ширина
/// области кнопок справа, где клики должны доходить до Slint.
pub static TOPBAR_PX: AtomicI32 = AtomicI32::new(54);
pub static CAPTION_AREA_PX: AtomicI32 = AtomicI32::new(420);
/// Идёт системный цикл перемещения или изменения размера.
pub static SIZING: AtomicBool = AtomicBool::new(false);
/// Внутри этого цикла меняется размер (WM_SIZING), а не только положение.
pub static RESIZING: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// Что сделать на тик таймера внутри системного цикла (продвинуть таймеры Slint).
    static MODAL_TICK: std::cell::RefCell<Option<Box<dyn Fn()>>> = const { std::cell::RefCell::new(None) };
    /// Ссылка `editorhelper:` от второй копии программы (нажатие на уведомление).
    static OPEN_LINK: std::cell::RefCell<Option<Box<dyn Fn(&str)>>> = const { std::cell::RefCell::new(None) };
}

/// Действие на каждый тик внутри цикла перемещения/изменения размера (поток окна).
pub fn on_modal_tick(f: impl Fn() + 'static) {
    MODAL_TICK.with(|t| *t.borrow_mut() = Some(Box::new(f)));
}

/// Что сделать со ссылкой из уведомления, переданной второй копией (поток окна).
pub fn on_open_link(f: impl Fn(&str) + 'static) {
    OPEN_LINK.with(|t| *t.borrow_mut() = Some(Box::new(f)));
}
pub static ACTIVE: AtomicBool = AtomicBool::new(true);

/// Замеры производительности (`EH_PERF_ASSUME_ACTIVE`): окно ведёт себя как активное —
/// фон и часы анимаций идут с частотой активного окна, — но фокус у пользователя не
/// забирает (проверки идут на втором мониторе, пока на основном может быть игра).
pub fn assume_active() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("EH_PERF_ASSUME_ACTIVE").is_some_and(|v| v == "1"))
}
pub static MINIMIZED: AtomicBool = AtomicBool::new(false);
pub static MAXIMIZED: AtomicBool = AtomicBool::new(false);

#[cfg(windows)]
mod imp {
    use super::*;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    const SUBCLASS_ID: usize = 0xE4_0001;
    /// Таймер внутри системного цикла: 10 мс — минимум USER_TIMER_MINIMUM
    const MODAL_TIMER: usize = 0xE4_0002;
    /// Сценарная проверка: запустить вложенный цикл перемещения из оконной процедуры,
    /// как это делает DefWindowProc при захвате заголовка (wParam — длительность, мс)
    pub const WM_SIMULATE_MOVE: u32 = WM_APP + 0x451;

    fn is_zoomed(hwnd: HWND) -> bool {
        // SAFETY: проверка состояния собственного окна
        unsafe { IsZoomed(hwnd) != 0 }
    }

    unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, _data: usize) -> LRESULT {
        match msg {
            WM_NCCALCSIZE if wparam != 0 => {
                // Вся площадь окна — клиентская. Развёрнутое окно Windows выносит за край экрана
                // на толщину рамки: сдвигаем клиентскую область внутрь
                if is_zoomed(hwnd) {
                    // SAFETY: при wParam=TRUE lParam указывает на NCCALCSIZE_PARAMS
                    let params = unsafe { &mut *(lparam as *mut NCCALCSIZE_PARAMS) };
                    let dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForWindow(hwnd) };
                    let frame = unsafe {
                        windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CXFRAME, dpi)
                            + windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
                    };
                    let r = &mut params.rgrc[0];
                    r.left += frame;
                    r.top += frame;
                    r.right -= frame;
                    r.bottom -= frame;
                }
                0
            }
            WM_NCHITTEST => {
                let x = (lparam & 0xFFFF) as i16 as i32;
                let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
                let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
                // SAFETY: прямоугольник собственного окна
                unsafe { GetWindowRect(hwnd, &mut rect) };
                let zoomed = is_zoomed(hwnd);
                let dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForWindow(hwnd) } as i32;
                let border = 6 * dpi / 96;
                if !zoomed {
                    let left = x < rect.left + border;
                    let right = x >= rect.right - border;
                    let top = y < rect.top + border;
                    let bottom = y >= rect.bottom - border;
                    let hit = match (left, right, top, bottom) {
                        (true, _, true, _) => HTTOPLEFT,
                        (_, true, true, _) => HTTOPRIGHT,
                        (true, _, _, true) => HTBOTTOMLEFT,
                        (_, true, _, true) => HTBOTTOMRIGHT,
                        (true, _, _, _) => HTLEFT,
                        (_, true, _, _) => HTRIGHT,
                        (_, _, true, _) => HTTOP,
                        (_, _, _, true) => HTBOTTOM,
                        _ => HTCLIENT,
                    };
                    if hit != HTCLIENT {
                        return hit as LRESULT;
                    }
                }
                let mut client_top = rect.top;
                if zoomed {
                    let frame = unsafe {
                        windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CXFRAME, dpi as u32)
                            + windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi as u32)
                    };
                    client_top += frame;
                }
                let in_topbar = y < client_top + TOPBAR_PX.load(Ordering::Relaxed);
                let in_buttons = x >= rect.right - CAPTION_AREA_PX.load(Ordering::Relaxed);
                if in_topbar && !in_buttons {
                    return HTCAPTION as LRESULT;
                }
                HTCLIENT as LRESULT
            }
            WM_ENTERSIZEMOVE => {
                SIZING.store(true, Ordering::Relaxed);
                RESIZING.store(false, Ordering::Relaxed);
                // SAFETY: таймер собственного окна, снимается на WM_EXITSIZEMOVE
                unsafe { SetTimer(hwnd, MODAL_TIMER, 10, None) };
                unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
            }
            WM_SIZING => {
                RESIZING.store(true, Ordering::Relaxed);
                unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
            }
            #[cfg(feature = "ui-script")]
            WM_SYSCOMMAND if (wparam & 0xFFF0) == SC_MINIMIZE as usize => {
                crate::uiscript::trace(&format!("системная команда «Свернуть»; активно: {}", foreground_description()));
                unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
            }
            WM_COPYDATA if lparam != 0 => {
                // SAFETY: при WM_COPYDATA lParam указывает на COPYDATASTRUCT, данные живут до возврата
                let cds = unsafe { &*(lparam as *const windows_sys::Win32::System::DataExchange::COPYDATASTRUCT) };
                if cds.dwData != crate::notify::COPYDATA_OPEN || cds.lpData.is_null() || cds.cbData == 0 || cds.cbData > 4096 {
                    return unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
                }
                // SAFETY: cbData байт UTF-16 по адресу lpData (размер проверен выше)
                let units = unsafe { std::slice::from_raw_parts(cds.lpData as *const u16, cds.cbData as usize / 2) };
                let uri = String::from_utf16_lossy(units);
                let handled = OPEN_LINK.with(|t| match t.borrow().as_ref() {
                    Some(f) => {
                        f(&uri);
                        true
                    }
                    None => false,
                });
                handled as LRESULT
            }
            WM_SIMULATE_MOVE => {
                simulate_move_loop(hwnd as isize, std::time::Duration::from_millis(wparam as u64), lparam != 0);
                0
            }
            WM_TIMER if wparam == MODAL_TIMER => {
                MODAL_TICK.with(|t| {
                    if let Some(f) = t.borrow().as_ref() {
                        f();
                    }
                });
                0
            }
            WM_EXITSIZEMOVE => {
                // SAFETY: тот же таймер, что заведён на WM_ENTERSIZEMOVE
                unsafe { KillTimer(hwnd, MODAL_TIMER) };
                SIZING.store(false, Ordering::Relaxed);
                RESIZING.store(false, Ordering::Relaxed);
                unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
            }
            WM_ACTIVATE => {
                #[cfg(feature = "ui-script")]
                if ((wparam & 0xFFFF) != 0) != ACTIVE.load(Ordering::Relaxed) {
                    crate::uiscript::trace(&format!("окно {}; {}", if (wparam & 0xFFFF) != 0 { "активировано (снаружи сценария)" } else { "неактивно" }, foreground_description()));
                }
                ACTIVE.store((wparam & 0xFFFF) != 0 || super::assume_active(), Ordering::Relaxed);
                unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
            }
            WM_SIZE => {
                // Сценарные проверки: кто свернул окно (активное окно в этот момент)
                #[cfg(feature = "ui-script")]
                if wparam == SIZE_MINIMIZED as usize && !MINIMIZED.load(Ordering::Relaxed) {
                    crate::uiscript::trace(&format!("окно свёрнуто; активно: {}", foreground_description()));
                }
                MINIMIZED.store(wparam == SIZE_MINIMIZED as usize, Ordering::Relaxed);
                MAXIMIZED.store(wparam == SIZE_MAXIMIZED as usize, Ordering::Relaxed);
                unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
            }
            _ => unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) },
        }
    }

    /// «Заголовок» (pid) активного окна — для записи в журнал сценария.
    #[cfg(feature = "ui-script")]
    fn foreground_description() -> String {
        // SAFETY: чтение заголовка и процесса чужого окна без изменений
        unsafe {
            let fg = GetForegroundWindow();
            let mut buf = [0u16; 256];
            let n = windows_sys::Win32::UI::WindowsAndMessaging::GetWindowTextW(fg, buf.as_mut_ptr(), buf.len() as i32);
            let mut pid = 0u32;
            windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(fg, &mut pid);
            let mut pt = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
            GetCursorPos(&mut pt);
            let left = windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(0x01) as u16 & 0x8000 != 0;
            format!(
                "«{}» pid {pid} (своё {}); курсор {},{}{}",
                String::from_utf16_lossy(&buf[..n.max(0) as usize]),
                std::process::id(),
                pt.x,
                pt.y,
                if left { ", левая кнопка нажата" } else { "" }
            )
        }
    }

    /// Подкласс безрамочного окна; false — Windows его не принял.
    pub fn install(hwnd: isize) -> bool {
        let hwnd = hwnd as HWND;
        // SAFETY: собственное окно этого потока; подкласс живёт столько же, сколько окно
        unsafe {
            if SetWindowSubclass(hwnd, Some(proc), SUBCLASS_ID, 0) == 0 {
                return false;
            }
            // Скругление углов Windows 11 и тёмная рамка DWM
            let round: u32 = 2; // DWMWCP_ROUND
            DwmSetWindowAttribute(hwnd, 33, &round as *const u32 as *const _, 4);
            let dark: u32 = 1;
            DwmSetWindowAttribute(hwnd, 20, &dark as *const u32 as *const _, 4);
            // Пересчитать неклиентскую область с новым обработчиком
            SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
        }
        MAXIMIZED.store(is_zoomed(hwnd), Ordering::Relaxed);
        // Окно, открытое без активации, не получит WM_ACTIVATE: состояние берём у системы,
        // иначе фон считал бы его активным и рисовал с частотой монитора
        // SAFETY: чтение текущего активного окна
        ACTIVE.store(unsafe { GetForegroundWindow() } == hwnd || super::assume_active(), Ordering::Relaxed);
        true
    }

    /// Геометрия окна по данным Windows: (окно w×h, клиентская область w×h, dpi, развёрнуто),
    /// физические пиксели.
    pub fn geometry(hwnd: isize) -> Option<((i32, i32), (i32, i32), u32, bool)> {
        let hwnd = hwnd as HWND;
        let mut w = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        let mut c = w;
        // SAFETY: чтение прямоугольников собственного окна
        let ok = unsafe { GetWindowRect(hwnd, &mut w) != 0 && GetClientRect(hwnd, &mut c) != 0 };
        let dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForWindow(hwnd) };
        ok.then_some(((w.right - w.left, w.bottom - w.top), (c.right - c.left, c.bottom - c.top), dpi, is_zoomed(hwnd)))
    }

    /// Рабочая область монитора (x, y, w, h в физических пикселях) и его масштаб:
    /// монитор под `point`, без него — под курсором.
    pub fn work_area(point: Option<(i32, i32)>) -> Option<((i32, i32, i32, i32), f64)> {
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST};
        use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
        let mut pt = POINT { x: 0, y: 0 };
        match point {
            Some((x, y)) => pt = POINT { x, y },
            // SAFETY: запись позиции курсора в локальную структуру
            None => unsafe {
                GetCursorPos(&mut pt);
            },
        }
        // SAFETY: чтение сведений о мониторе в локальные структуры с верным cbSize
        unsafe {
            let monitor = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(monitor, &mut info) == 0 {
                return None;
            }
            let (mut dpi, mut dpi_y) = (96u32, 96u32);
            if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y) != 0 || dpi == 0 {
                dpi = 96;
            }
            let r = info.rcWork;
            Some(((r.left, r.top, r.right - r.left, r.bottom - r.top), dpi as f64 / 96.0))
        }
    }

    /// Мигание кнопки на панели задач, пока окно не в фокусе (установке нужно внимание).
    pub fn flash(hwnd: isize, on: bool) {
        let info = FLASHWINFO {
            cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
            hwnd: hwnd as HWND,
            dwFlags: if on { FLASHW_TRAY | FLASHW_TIMERNOFG } else { FLASHW_STOP },
            uCount: if on { 8 } else { 0 },
            dwTimeout: 0,
        };
        // SAFETY: структура заполнена полностью, окно своё
        unsafe { FlashWindowEx(&info) };
    }

    /// Системное «уменьшить анимацию» (SPI_GETCLIENTAREAANIMATION).
    pub fn prefers_reduced_motion() -> bool {
        let mut value: i32 = 1;
        // SAFETY: SPI_GETCLIENTAREAANIMATION пишет BOOL в переданный указатель
        unsafe { SystemParametersInfoW(0x1042, 0, &mut value as *mut i32 as *mut _, 0) };
        value == 0
    }

    /// Частота текущего монитора (для частоты кадров фона).
    pub fn refresh_rate() -> u32 {
        use windows_sys::Win32::Graphics::Gdi::{EnumDisplaySettingsW, DEVMODEW, ENUM_CURRENT_SETTINGS};
        let mut mode: DEVMODEW = unsafe { std::mem::zeroed() };
        mode.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
        // SAFETY: null — основной дисплей, структура с верным размером
        if unsafe { EnumDisplaySettingsW(std::ptr::null(), ENUM_CURRENT_SETTINGS, &mut mode) } != 0 && mode.dmDisplayFrequency > 1 {
            mode.dmDisplayFrequency.clamp(30, 360)
        } else {
            60
        }
    }

    /// Сценарий: попросить окно повторить системное перемещение (см. WM_SIMULATE_MOVE).
    #[cfg(feature = "ui-script")]
    pub fn request_simulated_move(hwnd: isize, duration: std::time::Duration, resize: bool) {
        // SAFETY: сообщение собственному окну
        unsafe { PostMessageW(hwnd as HWND, WM_SIMULATE_MOVE, duration.as_millis() as usize, resize as isize) };
    }

    /// Воспроизведение модального цикла перетаскивания (для сценарных замеров): то же,
    /// что делает Windows, когда окно тащат за заголовок, но без мыши и без активации.
    pub fn simulate_move_loop(hwnd: isize, duration: std::time::Duration, resize: bool) {
        let hwnd = hwnd as HWND;
        let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY: собственное окно; вложенный цикл на потоке окна, как у DefWindowProc
        unsafe {
            GetWindowRect(hwnd, &mut rect);
            SendMessageW(hwnd, WM_ENTERSIZEMOVE, 0, 0);
            let timer = SetTimer(std::ptr::null_mut(), 0, 15, None);
            let start = std::time::Instant::now();
            let mut msg: MSG = std::mem::zeroed();
            while start.elapsed() < duration {
                if PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) == 0 {
                    // Как у системного цикла: ждём следующее сообщение
                    MsgWaitForMultipleObjects(0, std::ptr::null(), 0, 15, QS_ALLINPUT);
                    continue;
                }
                if msg.message == WM_TIMER && msg.hwnd.is_null() && msg.wParam == timer {
                    // Окно ходит влево-вправо на 60 px, как под рукой
                    let t = start.elapsed().as_secs_f32();
                    let dx = ((t * 2.0).sin() * 60.0) as i32;
                    if resize {
                        // Правый край ходит на ±60 px, как при перетаскивании рамки
                        let mut r = RECT { left: rect.left, top: rect.top, right: rect.right + dx, bottom: rect.bottom };
                        SendMessageW(hwnd, WM_SIZING, WMSZ_RIGHT as usize, &mut r as *mut RECT as isize);
                        SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, r.right - r.left, r.bottom - r.top, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
                    } else {
                        SetWindowPos(hwnd, std::ptr::null_mut(), rect.left + dx, rect.top, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                    }
                    continue;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            KillTimer(std::ptr::null_mut(), timer);
            SetWindowPos(hwnd, std::ptr::null_mut(), rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top, SWP_NOZORDER | SWP_NOACTIVATE);
            SendMessageW(hwnd, WM_EXITSIZEMOVE, 0, 0);
        }
    }

    /// Окно на передний план (вторая копия приложения, клик по уведомлению).
    pub fn bring_to_front(hwnd: isize) {
        // SAFETY: собственное окно
        unsafe {
            if IsIconic(hwnd as HWND) != 0 {
                ShowWindow(hwnd as HWND, SW_RESTORE);
            }
            SetForegroundWindow(hwnd as HWND);
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn install(_hwnd: isize) -> bool {
        false
    }
    pub fn geometry(_hwnd: isize) -> Option<((i32, i32), (i32, i32), u32, bool)> {
        None
    }
    pub fn work_area(_point: Option<(i32, i32)>) -> Option<((i32, i32, i32, i32), f64)> {
        None
    }
    pub fn flash(_hwnd: isize, _on: bool) {}
    pub fn prefers_reduced_motion() -> bool {
        false
    }
    pub fn refresh_rate() -> u32 {
        60
    }
    pub fn bring_to_front(_hwnd: isize) {}
}

pub use imp::*;

/// Начальное окно: желаемый размер, ужатый до рабочей области (с полями), но не меньше
/// минимального, и его позиция по центру области. Размер логический, позиция физическая.
pub fn fit_initial(preferred: (f64, f64), min: (f64, f64), work: (i32, i32, i32, i32), scale: f64) -> ((f64, f64), (i32, i32)) {
    // поля, чтобы окно не упиралось в края экрана и панель задач
    const SHARE: f64 = 0.94;
    let fit = |want: f64, least: f64, room: i32| (want.min(room as f64 / scale * SHARE)).max(least).floor();
    let size = (fit(preferred.0, min.0, work.2), fit(preferred.1, min.1, work.3));
    let place = |origin: i32, room: i32, len: f64| origin + ((room as f64 - len * scale) / 2.0).max(0.0).round() as i32;
    (size, (place(work.0, work.2, size.0), place(work.1, work.3, size.1)))
}


/// HWND окна Slint.
pub fn hwnd_of(window: &slint::Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = window.window_handle();
    match handle.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}
