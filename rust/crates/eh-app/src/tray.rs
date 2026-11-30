//! Значок в области уведомлений, его меню и прогресс на кнопке панели задач (ITaskbarList3).
//! Значок виден всё время, пока приложение работает: окно можно закрыть в трей, а
//! проверки обновлений и скачивания продолжаются. Левая кнопка — открыть окно, правая —
//! меню (открыть, что сейчас происходит, проверить обновления, выход). Уведомления
//! значка (balloon) — запасной путь, если системные уведомления (`notify`) недоступны.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskbarState {
    None,
    Indeterminate,
    Normal,
    Paused,
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::cell::RefCell;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::UI::Shell::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    const CALLBACK_MESSAGE: u32 = WM_APP + 0x42;
    const NIN_SELECT: u32 = 0x400;
    const NIN_KEYSELECT: u32 = 0x401;
    const NIN_BALLOONUSERCLICK: u32 = 0x405;
    const WM_CONTEXTMENU: u32 = 0x007B;

    thread_local! {
        static HANDLERS: RefCell<Option<Handlers>> = const { RefCell::new(None) };
    }

    struct Handlers {
        on_icon: Box<dyn Fn()>,
        /// Пункты меню (id, текст, доступен) и обработчик выбора
        menu: Vec<MenuEntry>,
        on_menu: Option<Box<dyn Fn(&str)>>,
        on_notification: Option<Box<dyn Fn()>>,
        taskbar_created: u32,
        visible: bool,
        tip: String,
        hwnd: HWND,
        small: HICON,
        large: HICON,
    }

    /// Пункт меню значка; пустой id — разделитель.
    #[derive(Clone)]
    pub struct MenuEntry {
        pub id: String,
        pub text: String,
        pub enabled: bool,
    }

    pub struct Tray {
        hwnd: HWND,
        taskbar: *mut std::ffi::c_void,
        owner: isize,
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn copy_trim(dst: &mut [u16], text: &str) {
        let max = dst.len() - 1;
        let mut units: Vec<u16> = text.encode_utf16().collect();
        if units.len() > max {
            units.truncate(max - 1);
            units.push('…' as u16);
        }
        dst[..units.len()].copy_from_slice(&units);
        dst[units.len()] = 0;
    }

    fn data(h: &Handlers, flags: u32) -> NOTIFYICONDATAW {
        // SAFETY: NOTIFYICONDATAW — POD, нули допустимы
        let mut d: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        d.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        d.hWnd = h.hwnd;
        d.uID = 1;
        d.uFlags = flags;
        d.uCallbackMessage = CALLBACK_MESSAGE;
        d.hIcon = h.small;
        copy_trim(&mut d.szTip, &h.tip);
        d
    }

    fn show(h: &mut Handlers) {
        if h.visible {
            return;
        }
        let mut d = data(h, NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP);
        // SAFETY: структура заполнена, окно наше
        if unsafe { Shell_NotifyIconW(NIM_ADD, &d) } == 0 {
            return;
        }
        d.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        unsafe { Shell_NotifyIconW(NIM_SETVERSION, &d) };
        h.visible = true;
    }

    fn hide(h: &mut Handlers) {
        if !h.visible {
            return;
        }
        let d = data(h, 0);
        unsafe { Shell_NotifyIconW(NIM_DELETE, &d) };
        h.visible = false;
        h.on_notification = None;
    }

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let mut action: Option<Box<dyn Fn()>> = None;
        let mut icon_click = false;
        let mut context: Option<(i32, i32)> = None;
        HANDLERS.with(|cell| {
            let mut guard = cell.borrow_mut();
            let Some(h) = guard.as_mut() else { return };
            if msg == h.taskbar_created && h.visible {
                // Проводник перезапустился: значок добавляется заново
                h.visible = false;
                show(h);
            } else if msg == CALLBACK_MESSAGE {
                match (lparam & 0xFFFF) as u32 {
                    NIN_BALLOONUSERCLICK => {
                        action = h.on_notification.take();
                        if action.is_none() {
                            icon_click = true;
                        }
                    }
                    NIN_SELECT | NIN_KEYSELECT | WM_LBUTTONUP => icon_click = true,
                    // NOTIFYICON_VERSION_4: координаты меню — в wParam
                    WM_CONTEXTMENU => context = Some(((wparam & 0xFFFF) as i16 as i32, ((wparam >> 16) & 0xFFFF) as i16 as i32)),
                    _ => {}
                }
            }
        });
        // Обработчики вызываются вне заимствования: они могут снова обратиться к значку
        if let Some(a) = action {
            a();
        }
        if icon_click {
            HANDLERS.with(|cell| {
                if let Some(h) = cell.borrow().as_ref() {
                    (h.on_icon)();
                }
            });
        }
        if let Some((x, y)) = context {
            show_menu(hwnd, x, y);
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    /// Меню значка: системное всплывающее меню у курсора. Выбор возвращается сразу
    /// (TPM_RETURNCMD) и передаётся обработчику вне заимствования.
    fn show_menu(hwnd: HWND, x: i32, y: i32) {
        let entries = HANDLERS.with(|c| c.borrow().as_ref().map(|h| h.menu.clone()).unwrap_or_default());
        if entries.is_empty() {
            return;
        }
        // SAFETY: меню создаётся и уничтожается здесь же; окно значка — наше
        let chosen = unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return;
            }
            for (i, e) in entries.iter().enumerate() {
                if e.id.is_empty() {
                    AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
                } else {
                    let text = wide(&e.text);
                    AppendMenuW(menu, MF_STRING | if e.enabled { MF_ENABLED } else { MF_GRAYED }, i + 1, text.as_ptr());
                }
            }
            // Без этого меню не закрывается кликом мимо (известная особенность значков)
            SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY | TPM_BOTTOMALIGN, x, y, 0, hwnd, std::ptr::null());
            PostMessageW(hwnd, WM_NULL, 0, 0);
            DestroyMenu(menu);
            cmd
        };
        if chosen <= 0 {
            return;
        }
        let Some(entry) = entries.get(chosen as usize - 1) else { return };
        let id = entry.id.clone();
        // Обработчик — вне заимствования: он может снова обратиться к значку
        let handler = HANDLERS.with(|c| c.borrow_mut().as_mut().and_then(|h| h.on_menu.take()));
        if let Some(f) = handler {
            f(&id);
            HANDLERS.with(|c| {
                if let Some(h) = c.borrow_mut().as_mut() {
                    if h.on_menu.is_none() {
                        h.on_menu = Some(f);
                    }
                }
            });
        }
    }

    impl Tray {
        /// owner — HWND главного окна (для прогресса на панели задач).
        pub fn new(owner: isize, on_icon: Box<dyn Fn()>) -> Option<Tray> {
            let class = wide("EditorHelperTray");
            // SAFETY: регистрация класса и создание невидимого окна текущего потока
            unsafe {
                let instance = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null());
                let wc = WNDCLASSW {
                    style: 0,
                    lpfnWndProc: Some(wndproc),
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hInstance: instance,
                    hIcon: std::ptr::null_mut(),
                    hCursor: std::ptr::null_mut(),
                    hbrBackground: std::ptr::null_mut(),
                    lpszMenuName: std::ptr::null(),
                    lpszClassName: class.as_ptr(),
                };
                RegisterClassW(&wc);
                // Не message-only: такому окну нужен широковещательный TaskbarCreated
                let hwnd =
                    CreateWindowExW(0, class.as_ptr(), class.as_ptr(), 0, 0, 0, 0, 0, std::ptr::null_mut(), std::ptr::null_mut(), instance, std::ptr::null());
                if hwnd.is_null() {
                    return None;
                }
                let mut exe = [0u16; 1024];
                let n = windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW(std::ptr::null_mut(), exe.as_mut_ptr(), exe.len() as u32);
                let (mut large, mut small): (HICON, HICON) = (std::ptr::null_mut(), std::ptr::null_mut());
                if n > 0 {
                    ExtractIconExW(exe.as_ptr(), 0, &mut large, &mut small, 1);
                }
                let taskbar_created = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
                HANDLERS.with(|cell| {
                    *cell.borrow_mut() = Some(Handlers {
                        on_icon,
                        menu: vec![],
                        on_menu: None,
                        on_notification: None,
                        taskbar_created,
                        visible: false,
                        tip: "Editor Helper".into(),
                        hwnd,
                        small,
                        large,
                    });
                });
                Some(Tray { hwnd, taskbar: taskbar_list(), owner })
            }
        }

        pub fn show(&self) {
            HANDLERS.with(|c| {
                if let Some(h) = c.borrow_mut().as_mut() {
                    show(h)
                }
            });
        }

        /// Пункты меню значка (правая кнопка) и обработчик выбора.
        pub fn set_menu(&self, entries: Vec<MenuEntry>, on_menu: Box<dyn Fn(&str)>) {
            HANDLERS.with(|c| {
                if let Some(h) = c.borrow_mut().as_mut() {
                    h.menu = entries;
                    h.on_menu = Some(on_menu);
                }
            });
        }

        /// Только пункты (обработчик прежний): строка состояния меняется вместе с задачами.
        pub fn set_menu_entries(&self, entries: Vec<MenuEntry>) {
            HANDLERS.with(|c| {
                if let Some(h) = c.borrow_mut().as_mut() {
                    h.menu = entries;
                }
            });
        }

        pub fn set_tooltip(&self, tip: &str) {
            HANDLERS.with(|c| {
                if let Some(h) = c.borrow_mut().as_mut() {
                    h.tip = if tip.trim().is_empty() { "Editor Helper".into() } else { tip.to_string() };
                    if h.visible {
                        let d = data(h, NIF_TIP | NIF_SHOWTIP);
                        unsafe { Shell_NotifyIconW(NIM_MODIFY, &d) };
                    }
                }
            });
        }

        /// Уведомление Windows; false — система его не приняла.
        pub fn notify(&self, title: &str, text: &str, kind: Kind, on_click: Option<Box<dyn Fn()>>) -> bool {
            HANDLERS.with(|c| {
                let mut guard = c.borrow_mut();
                let Some(h) = guard.as_mut() else { return false };
                show(h);
                if !h.visible {
                    return false;
                }
                let mut d = data(h, NIF_INFO);
                copy_trim(&mut d.szInfoTitle, title);
                copy_trim(&mut d.szInfo, text);
                d.dwInfoFlags = NIIF_RESPECT_QUIET_TIME
                    | match kind {
                        Kind::Error => NIIF_ERROR,
                        Kind::Warning => NIIF_WARNING,
                        Kind::Info if !h.large.is_null() => NIIF_USER | NIIF_LARGE_ICON,
                        Kind::Info => NIIF_INFO,
                    };
                if kind == Kind::Info && !h.large.is_null() {
                    d.hBalloonIcon = h.large;
                }
                h.on_notification = on_click;
                unsafe { Shell_NotifyIconW(NIM_MODIFY, &d) != 0 }
            })
        }

        /// Прогресс на кнопке панели задач.
        pub fn taskbar(&self, state: TaskbarState, value: f64) {
            if self.taskbar.is_null() {
                return;
            }
            let flag: u32 = match state {
                TaskbarState::None => 0,
                TaskbarState::Indeterminate => 1,
                TaskbarState::Normal => 2,
                TaskbarState::Paused => 8,
            };
            // SAFETY: vtable ITaskbarList3: 9 — SetProgressValue, 10 — SetProgressState
            unsafe {
                let vtbl = *(self.taskbar as *const *const usize);
                let set_state: extern "system" fn(*mut std::ffi::c_void, HWND, u32) -> i32 = std::mem::transmute(*vtbl.add(10));
                set_state(self.taskbar, self.owner as HWND, flag);
                if state == TaskbarState::Normal || state == TaskbarState::Paused {
                    let set_value: extern "system" fn(*mut std::ffi::c_void, HWND, u64, u64) -> i32 = std::mem::transmute(*vtbl.add(9));
                    set_value(self.taskbar, self.owner as HWND, (value.clamp(0.0, 1.0) * 1000.0) as u64, 1000);
                }
            }
        }
    }

    /// CoCreateInstance(CLSID_TaskbarList, IID_ITaskbarList3) и HrInit.
    fn taskbar_list() -> *mut std::ffi::c_void {
        use windows_sys::core::GUID;
        use windows_sys::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
        const CLSID_TASKBAR_LIST: GUID = GUID::from_u128(0x56fdf344_fd6d_11d0_958a_006097c9a090);
        const IID_ITASKBAR_LIST3: GUID = GUID::from_u128(0xea1afb91_9e28_4b86_90e9_9e9f8a5eefaf);
        let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        // SAFETY: стандартная инициализация COM в STA потока интерфейса
        unsafe {
            CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
            if CoCreateInstance(&CLSID_TASKBAR_LIST, std::ptr::null_mut(), CLSCTX_INPROC_SERVER, &IID_ITASKBAR_LIST3, &mut ptr) != 0 || ptr.is_null() {
                return std::ptr::null_mut();
            }
            let vtbl = *(ptr as *const *const usize);
            let hr_init: extern "system" fn(*mut std::ffi::c_void) -> i32 = std::mem::transmute(*vtbl.add(3));
            if hr_init(ptr) != 0 {
                return std::ptr::null_mut();
            }
        }
        ptr
    }

    impl Drop for Tray {
        fn drop(&mut self) {
            HANDLERS.with(|c| {
                if let Some(mut h) = c.borrow_mut().take() {
                    hide(&mut h);
                    unsafe {
                        if !h.small.is_null() {
                            DestroyIcon(h.small);
                        }
                        if !h.large.is_null() {
                            DestroyIcon(h.large);
                        }
                    }
                }
            });
            unsafe {
                DestroyWindow(self.hwnd);
                if !self.taskbar.is_null() {
                    let vtbl = *(self.taskbar as *const *const usize);
                    let release: extern "system" fn(*mut std::ffi::c_void) -> u32 = std::mem::transmute(*vtbl.add(2));
                    release(self.taskbar);
                }
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    #[derive(Clone)]
    pub struct MenuEntry {
        pub id: String,
        pub text: String,
        pub enabled: bool,
    }
    pub struct Tray;
    impl Tray {
        pub fn set_menu(&self, _e: Vec<MenuEntry>, _f: Box<dyn Fn(&str)>) {}
        pub fn set_menu_entries(&self, _e: Vec<MenuEntry>) {}
        pub fn new(_owner: isize, _on_icon: Box<dyn Fn()>) -> Option<Tray> {
            None
        }
        pub fn show(&self) {}
        pub fn set_tooltip(&self, _tip: &str) {}
        pub fn notify(&self, _t: &str, _x: &str, _k: Kind, _c: Option<Box<dyn Fn()>>) -> bool {
            false
        }
        pub fn taskbar(&self, _s: TaskbarState, _v: f64) {}
    }
}

pub use imp::{MenuEntry, Tray};
