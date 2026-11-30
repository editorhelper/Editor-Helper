//! Известные папки через SHGetKnownFolderPath: «Документы», рабочий стол и меню «Пуск»
//! могут быть перенесены (OneDrive, другой диск), поэтому путь не собирается из %USERPROFILE%.

use std::path::PathBuf;

#[cfg(windows)]
fn known(id: &windows_sys::core::GUID) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    let mut raw: *mut u16 = std::ptr::null_mut();
    // SAFETY: GUID — константа Windows; raw заполняется системой и освобождается ниже
    let hr = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT as _, std::ptr::null_mut(), &mut raw) };
    if raw.is_null() {
        return None;
    }
    let path = (hr >= 0).then(|| {
        // SAFETY: raw — строка, завершённая нулём, выделенная системой
        let len = (0..).take_while(|&i| unsafe { *raw.add(i) } != 0).count();
        // SAFETY: len символов внутри выделенного буфера
        PathBuf::from(std::ffi::OsString::from_wide(unsafe { std::slice::from_raw_parts(raw, len) }))
    });
    // SAFETY: освобождаем буфер, выделенный SHGetKnownFolderPath (и при ошибке тоже)
    unsafe { CoTaskMemFree(raw as _) };
    path.filter(|p| !p.as_os_str().is_empty())
}

#[cfg(windows)]
macro_rules! folders {
    ($($(#[$doc:meta])* $name:ident => $id:ident),* $(,)?) => {$(
        $(#[$doc])*
        pub fn $name() -> Option<PathBuf> {
            known(&windows_sys::Win32::UI::Shell::$id)
        }
    )*};
}

#[cfg(not(windows))]
macro_rules! folders {
    ($($(#[$doc:meta])* $name:ident => $id:ident),* $(,)?) => {$(
        $(#[$doc])*
        pub fn $name() -> Option<PathBuf> {
            None
        }
    )*};
}

folders! {
    documents => FOLDERID_Documents,
    desktop => FOLDERID_Desktop,
    /// Общий рабочий стол (C:\Users\Public\Desktop)
    public_desktop => FOLDERID_PublicDesktop,
    /// «Пуск» → «Программы» пользователя
    programs => FOLDERID_Programs,
    /// «Пуск» → «Программы» для всех пользователей
    common_programs => FOLDERID_CommonPrograms,
    start_menu => FOLDERID_StartMenu,
    common_start_menu => FOLDERID_CommonStartMenu,
    downloads => FOLDERID_Downloads,
    pictures => FOLDERID_Pictures,
    videos => FOLDERID_Videos,
    music => FOLDERID_Music,
    profile => FOLDERID_Profile,
    public => FOLDERID_Public,
    roaming_app_data => FOLDERID_RoamingAppData,
    local_app_data => FOLDERID_LocalAppData,
    /// %LOCALAPPDATA%\Programs — сюда ставятся программы «для одного пользователя»
    user_program_files => FOLDERID_UserProgramFiles,
    program_data => FOLDERID_ProgramData,
    program_files => FOLDERID_ProgramFiles,
    program_files_x86 => FOLDERID_ProgramFilesX86,
    program_files_common => FOLDERID_ProgramFilesCommon,
    program_files_common_x86 => FOLDERID_ProgramFilesCommonX86,
    windows => FOLDERID_Windows,
    system => FOLDERID_System,
}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn real_folders_resolve() {
        for (name, p) in [("desktop", super::desktop()), ("programs", super::programs()), ("windows", super::windows()), ("program_files", super::program_files())] {
            let p = p.unwrap_or_else(|| panic!("{name}"));
            assert!(p.is_absolute() && p.is_dir(), "{name}: {}", p.display());
        }
    }
}
