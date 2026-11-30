//! Мелкие функции Windows: буфер обмена, курсор, родитель системных диалогов.

/// Текст в буфер обмена (CF_UNICODETEXT).
#[cfg(windows)]
pub fn copy_text(text: &str, hwnd: isize) {
    let _ = try_copy_text(text, hwnd);
}

#[cfg(windows)]
pub fn try_copy_text(text: &str, hwnd: isize) -> bool {
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    const CF_UNICODETEXT: u32 = 13;
    if hwnd == 0 { return false; }
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: стандартная последовательность Win32: память передаётся системе через SetClipboardData
    unsafe {
        if OpenClipboard(hwnd as _) == 0 {
            return false;
        }
        if EmptyClipboard() == 0 { CloseClipboard(); return false; }
        let mem = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2);
        let mut copied = false;
        if !mem.is_null() {
            let ptr = GlobalLock(mem) as *mut u16;
            if !ptr.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
                GlobalUnlock(mem);
                copied = !SetClipboardData(CF_UNICODETEXT, mem).is_null();
            }
            if !copied {
                GlobalFree(mem);
            }
        }
        CloseClipboard();
        copied
    }
}

#[cfg(not(windows))]
pub fn copy_text(_text: &str, _hwnd: isize) {}

#[cfg(not(windows))]
pub fn try_copy_text(_text: &str, _hwnd: isize) -> bool {
    false
}

#[cfg(not(windows))]
pub fn cursor_in_window(_hwnd: isize, _scale: f32) -> (f32, f32) {
    (0.0, 0.0)
}

/// Родитель для системных диалогов выбора файла и папки.
pub struct DialogParent(std::num::NonZeroIsize);

impl DialogParent {
    pub fn of(hwnd: isize) -> Option<DialogParent> {
        std::num::NonZeroIsize::new(hwnd).map(DialogParent)
    }
}

impl raw_window_handle::HasWindowHandle for DialogParent {
    fn window_handle(&self) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        let raw = raw_window_handle::RawWindowHandle::Win32(raw_window_handle::Win32WindowHandle::new(self.0));
        // SAFETY: окно живо, пока открыт диалог (оно — главное окно приложения)
        Ok(unsafe { raw_window_handle::WindowHandle::borrow_raw(raw) })
    }
}

impl raw_window_handle::HasDisplayHandle for DialogParent {
    fn display_handle(&self) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError> {
        Ok(raw_window_handle::DisplayHandle::windows())
    }
}
