//! Системные операции Windows для установщика: реестр «Программ и компонентов» (HKCU),
//! ярлыки (IShellLinkW), известные папки, закрытие и запуск приложения, место на диске,
//! версия ОС, мьютекс единственного экземпляра. На других ОС — заглушки (установщик
//! только для Windows; заглушки нужны, чтобы рабочее пространство собиралось на Linux).

use eh_shared::tf;
use std::path::{Path, PathBuf};

pub const APP_NAME: &str = "Editor Helper";
pub const PUBLISHER: &str = "Editor Helper";
pub const DEFAULT_REGISTRY_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\EditorHelper";

/// Запись «Программ и компонентов».
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registered {
    pub folder: PathBuf,
    pub version: String,
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::core::GUID;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    use windows_sys::Win32::System::Threading::{
        CreateMutexW, OpenProcess, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        PROCESS_TERMINATE,
    };
    use windows_sys::Win32::UI::Shell::{
        FOLDERID_Desktop, FOLDERID_LocalAppData, FOLDERID_ProgramFiles, FOLDERID_Programs, SHGetKnownFolderPath, ShellExecuteW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, SW_SHOWNORMAL, WM_CLOSE,
    };
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    use winreg::RegKey;

    pub fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn wide_path(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    }

    // ------------------------------------------------------------------ реестр

    pub fn register_uninstall(key_path: &str, target: &Path, version: &str) -> Result<(), String> {
        let size_kb = folder_size(target) / 1024;
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(key_path)
            .map_err(|e| tf!("Не удалось создать запись в реестре: {e}", "Could not create the registry entry: {e}"))?;
        let exe = target.join("EditorHelper.exe");
        let uninstaller = target.join("uninstall").join("EditorHelperSetup.exe");
        let set = |name: &str, value: &str| key.set_value(name, &value).map_err(|e| e.to_string());
        set("DisplayName", &format!("{APP_NAME} {version}"))?;
        set("DisplayVersion", version)?;
        set("DisplayIcon", &format!("{},0", exe.display()))?;
        set("InstallLocation", &target.display().to_string())?;
        set("Publisher", PUBLISHER)?;
        set("UninstallString", &format!("\"{}\" --uninstall", uninstaller.display()))?;
        key.set_value("EstimatedSize", &(size_kb.min(u32::MAX as u64) as u32)).map_err(|e| e.to_string())?;
        key.set_value("NoModify", &1u32).map_err(|e| e.to_string())?;
        key.set_value("NoRepair", &1u32).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn find_registered(key_path: &str) -> Option<Registered> {
        let key = RegKey::predef(HKEY_CURRENT_USER).open_subkey(key_path).ok()?;
        let folder: String = key.get_value("InstallLocation").ok()?;
        let version: String = key.get_value("DisplayVersion").unwrap_or_default();
        let folder = PathBuf::from(folder);
        folder.is_dir().then_some(Registered { folder, version })
    }

    pub fn registered_version(key_path: &str) -> Option<String> {
        RegKey::predef(HKEY_CURRENT_USER).open_subkey(key_path).ok()?.get_value("DisplayVersion").ok()
    }

    pub fn delete_registration(key_path: &str) {
        let _ = RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(key_path);
    }

    /// Ссылки `editorhelper:` и название уведомлений: их пишет само приложение при первом
    /// запуске (HKCU\Software\Classes). Снимаются, только если ссылка ведёт в удаляемую
    /// папку: другую установленную копию не ломаем.
    pub fn delete_app_links(folder: &Path) {
        delete_app_links_in(r"Software\Classes", folder);
    }

    /// `classes` — ветка HKCU с классами (в проверках — песочница, а не настоящая).
    pub fn delete_app_links_in(classes: &str, folder: &Path) -> bool {
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let command: Option<String> = hkcu.open_subkey(format!(r"{classes}\editorhelper\shell\open\command")).ok().and_then(|k| k.get_value("").ok());
        let exe = folder.join("EditorHelper.exe").display().to_string().to_lowercase();
        if !command.is_some_and(|c| c.to_lowercase().contains(&exe)) {
            return false;
        }
        let _ = hkcu.delete_subkey_all(format!(r"{classes}\editorhelper"));
        let _ = hkcu.delete_subkey_all(format!(r"{classes}\AppUserModelId\EditorHelper.Desktop"));
        true
    }

    /// (сборка, мажорная версия) Windows из реестра: GetVersionEx врёт без манифеста.
    pub fn os_build() -> Option<(u32, u32)> {
        let key = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion").ok()?;
        let build: String = key.get_value("CurrentBuildNumber").ok()?;
        let major: u32 = key.get_value("CurrentMajorVersionNumber").unwrap_or(6);
        Some((build.trim().parse().ok()?, major))
    }

    fn folder_size(dir: &Path) -> u64 {
        let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
        rd.flatten()
            .map(|e| match e.file_type() {
                Ok(t) if t.is_dir() => folder_size(&e.path()),
                _ => e.metadata().map(|m| m.len()).unwrap_or(0),
            })
            .sum()
    }

    // ------------------------------------------------------------------ папки

    fn known_folder(id: &GUID) -> Option<PathBuf> {
        let mut raw: windows_sys::core::PWSTR = std::ptr::null_mut();
        // SAFETY: SHGetKnownFolderPath выделяет строку, освобождаем CoTaskMemFree
        unsafe {
            if SHGetKnownFolderPath(id, 0, std::ptr::null_mut(), &mut raw) != 0 || raw.is_null() {
                return None;
            }
            let len = (0..).take_while(|&i| *raw.add(i) != 0).count();
            let path = std::ffi::OsString::from_wide(std::slice::from_raw_parts(raw, len));
            CoTaskMemFree(raw as *const c_void);
            Some(PathBuf::from(path))
        }
    }

    pub fn desktop_dir() -> PathBuf {
        known_folder(&FOLDERID_Desktop).unwrap_or_else(|| PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default()).join("Desktop"))
    }

    pub fn programs_dir() -> PathBuf {
        known_folder(&FOLDERID_Programs)
            .unwrap_or_else(|| PathBuf::from(std::env::var("APPDATA").unwrap_or_default()).join(r"Microsoft\Windows\Start Menu\Programs"))
    }

    pub fn program_files() -> PathBuf {
        known_folder(&FOLDERID_ProgramFiles).unwrap_or_else(|| PathBuf::from(std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into())))
    }

    pub fn local_app_data() -> PathBuf {
        known_folder(&FOLDERID_LocalAppData).unwrap_or_else(|| PathBuf::from(std::env::var("LOCALAPPDATA").unwrap_or_default()))
    }

    pub fn free_space(path: &Path) -> Option<u64> {
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let mut probe = path.to_path_buf();
        while !probe.exists() {
            probe = probe.parent()?.to_path_buf();
        }
        let mut free = 0u64;
        // SAFETY: путь — строка с нулём, указатели на локальные переменные
        let ok = unsafe { GetDiskFreeSpaceExW(wide_path(&probe).as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
        (ok != 0).then_some(free)
    }

    // ------------------------------------------------------------------ ярлыки

    const CLSID_SHELL_LINK: GUID = GUID::from_u128(0x00021401_0000_0000_c000_000000000046);
    const IID_ISHELL_LINK_W: GUID = GUID::from_u128(0x000214f9_0000_0000_c000_000000000046);
    const IID_IPERSIST_FILE: GUID = GUID::from_u128(0x0000010b_0000_0000_c000_000000000046);

    type Fn1 = unsafe extern "system" fn(*mut c_void, *const u16) -> i32;

    #[repr(C)]
    struct UnknownVtbl {
        query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32,
        add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
    }

    #[repr(C)]
    struct ShellLinkVtbl {
        base: UnknownVtbl,
        get_path: unsafe extern "system" fn(*mut c_void, *mut u16, i32, *mut c_void, u32) -> i32,
        _get_id_list: usize,
        _set_id_list: usize,
        _get_description: usize,
        set_description: Fn1,
        _get_working_directory: usize,
        set_working_directory: Fn1,
        _get_arguments: usize,
        set_arguments: Fn1,
        _get_hotkey: usize,
        _set_hotkey: usize,
        _get_show_cmd: usize,
        _set_show_cmd: usize,
        _get_icon_location: usize,
        set_icon_location: unsafe extern "system" fn(*mut c_void, *const u16, i32) -> i32,
        _set_relative_path: usize,
        _resolve: usize,
        set_path: Fn1,
    }

    #[repr(C)]
    struct PersistFileVtbl {
        base: UnknownVtbl,
        _get_class_id: usize,
        _is_dirty: usize,
        load: unsafe extern "system" fn(*mut c_void, *const u16, u32) -> i32,
        save: unsafe extern "system" fn(*mut c_void, *const u16, i32) -> i32,
        _save_completed: usize,
        _get_cur_file: usize,
    }

    /// COM на время операции: инициализация в этом потоке и освобождение объектов.
    struct Com(bool);
    impl Com {
        fn init() -> Com {
            // SAFETY: инициализация COM текущего потока; S_OK/S_FALSE требуют парного CoUninitialize
            let hr = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
            Com(hr >= 0)
        }
    }
    impl Drop for Com {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: парный вызов к успешному CoInitializeEx этого потока
                unsafe { CoUninitialize() };
            }
        }
    }

    unsafe fn vtbl<T>(obj: *mut c_void) -> &'static T {
        // SAFETY: первый указатель COM-объекта — его таблица методов
        unsafe { &**(obj as *mut *const T) }
    }

    fn shell_link() -> Result<(*mut c_void, *mut c_void), String> {
        let mut link: *mut c_void = std::ptr::null_mut();
        // SAFETY: создание ShellLink и запрос IPersistFile; указатели проверяются
        unsafe {
            let hr = CoCreateInstance(&CLSID_SHELL_LINK, std::ptr::null_mut(), CLSCTX_INPROC_SERVER, &IID_ISHELL_LINK_W, &mut link);
            if hr < 0 || link.is_null() {
                return Err(tf!("ShellLink недоступен (0x{hr:08X})", "ShellLink is unavailable (0x{hr:08X})"));
            }
            let mut persist: *mut c_void = std::ptr::null_mut();
            let hr = (vtbl::<UnknownVtbl>(link).query_interface)(link, &IID_IPERSIST_FILE, &mut persist);
            if hr < 0 || persist.is_null() {
                (vtbl::<UnknownVtbl>(link).release)(link);
                return Err(tf!("IPersistFile недоступен (0x{hr:08X})", "IPersistFile is unavailable (0x{hr:08X})"));
            }
            Ok((link, persist))
        }
    }

    pub fn create_shortcut(lnk: &Path, target: &Path, working_dir: &Path, arguments: &str, description: &str) -> Result<(), String> {
        let _com = Com::init();
        let (link, persist) = shell_link()?;
        // SAFETY: вызовы методов живых COM-объектов со строками, оканчивающимися нулём
        let hr = unsafe {
            let l = vtbl::<ShellLinkVtbl>(link);
            (l.set_path)(link, wide_path(target).as_ptr());
            (l.set_working_directory)(link, wide_path(working_dir).as_ptr());
            (l.set_arguments)(link, wide(arguments).as_ptr());
            (l.set_icon_location)(link, wide_path(target).as_ptr(), 0);
            (l.set_description)(link, wide(description).as_ptr());
            let hr = (vtbl::<PersistFileVtbl>(persist).save)(persist, wide_path(lnk).as_ptr(), 1);
            (vtbl::<UnknownVtbl>(persist).release)(persist);
            (l.base.release)(link);
            hr
        };
        if hr < 0 {
            return Err(tf!("ярлык не сохранён (0x{hr:08X})", "the shortcut was not saved (0x{hr:08X})"));
        }
        Ok(())
    }

    /// Цель ярлыка (для проверок).
    pub fn shortcut_target(lnk: &Path) -> Option<PathBuf> {
        let _com = Com::init();
        let (link, persist) = shell_link().ok()?;
        let mut buf = vec![0u16; 1024];
        // SAFETY: см. create_shortcut; буфер на 1024 символа
        let ok = unsafe {
            let loaded = (vtbl::<PersistFileVtbl>(persist).load)(persist, wide_path(lnk).as_ptr(), 0) >= 0;
            let got = loaded && (vtbl::<ShellLinkVtbl>(link).get_path)(link, buf.as_mut_ptr(), buf.len() as i32, std::ptr::null_mut(), 0) >= 0;
            (vtbl::<UnknownVtbl>(persist).release)(persist);
            (vtbl::<UnknownVtbl>(link).release)(link);
            got
        };
        let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
        (ok && len > 0).then(|| PathBuf::from(std::ffi::OsString::from_wide(&buf[..len])))
    }

    // ------------------------------------------------------------------ процессы

    struct Handle(HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: собственный открытый дескриптор
            unsafe { CloseHandle(self.0) };
        }
    }

    fn image_path(h: HANDLE) -> Option<PathBuf> {
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        // SAFETY: буфер и длина согласованы
        let ok = unsafe { QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) };
        (ok != 0).then(|| PathBuf::from(std::ffi::OsString::from_wide(&buf[..len as usize])))
    }

    /// Процессы, запущенные из этого exe.
    fn processes_of(exe: &Path) -> Vec<(u32, Handle)> {
        let want = exe.to_string_lossy().to_lowercase();
        let file = exe.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        let mut found = vec![];
        // SAFETY: снимок процессов; структура с правильным dwSize
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap.is_null() || snap as isize == -1 {
                return found;
            }
            let snap = Handle(snap);
            let mut e: PROCESSENTRY32W = std::mem::zeroed();
            e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut ok = Process32FirstW(snap.0, &mut e) != 0;
            while ok {
                let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
                let name = String::from_utf16_lossy(&e.szExeFile[..len]).to_lowercase();
                if name == file && e.th32ProcessID != std::process::id() {
                    let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, e.th32ProcessID);
                    if !h.is_null() {
                        let h = Handle(h);
                        if image_path(h.0).is_some_and(|p| p.to_string_lossy().to_lowercase() == want) {
                            found.push((e.th32ProcessID, h));
                        }
                    }
                }
                ok = Process32NextW(snap.0, &mut e) != 0;
            }
        }
        found
    }

    /// Просьба закрыться: WM_CLOSE видимым окнам «Editor Helper» процесса.
    fn ask_to_close(pid: u32) {
        unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> i32 {
            let mut owner = 0u32;
            // SAFETY: чтение свойств чужого окна по его дескриптору
            unsafe {
                GetWindowThreadProcessId(hwnd, &mut owner);
                if owner == lparam as u32 && IsWindowVisible(hwnd) != 0 {
                    let mut title = [0u16; 64];
                    let n = GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32);
                    if String::from_utf16_lossy(&title[..n.max(0) as usize]) == APP_NAME {
                        PostMessageW(hwnd, WM_CLOSE, 0, 0);
                    }
                }
            }
            1
        }
        // SAFETY: обратный вызов не сохраняет указатели
        unsafe { EnumWindows(Some(each), pid as LPARAM) };
    }

    /// Закрывает приложение из папки: сначала просит (сохранит состояние), потом
    /// завершает. false — процесс остался жив, менять файлы нельзя.
    pub fn close_running_app(exe: &Path, polite_ms: u32) -> bool {
        let mut all_closed = true;
        for (pid, h) in processes_of(exe) {
            ask_to_close(pid);
            // SAFETY: собственные дескрипторы с правом SYNCHRONIZE/TERMINATE
            unsafe {
                if WaitForSingleObject(h.0, polite_ms) == WAIT_TIMEOUT {
                    TerminateProcess(h.0, 1);
                    if WaitForSingleObject(h.0, 5000) != WAIT_OBJECT_0 {
                        all_closed = false;
                    }
                }
            }
        }
        all_closed
    }

    pub fn wait_for_pid(pid: u32, timeout_ms: u32) {
        // SAFETY: дескриптор только для ожидания
        unsafe {
            let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
            if !h.is_null() {
                let h = Handle(h);
                WaitForSingleObject(h.0, timeout_ms);
            }
        }
    }

    pub fn launch(exe: &Path) -> bool {
        let dir = exe.parent().map(wide_path).unwrap_or_else(|| wide(""));
        // SAFETY: строки с нулём живут до конца вызова
        let r = unsafe { ShellExecuteW(std::ptr::null_mut(), wide("open").as_ptr(), wide_path(exe).as_ptr(), std::ptr::null(), dir.as_ptr(), SW_SHOWNORMAL) };
        r as isize > 32
    }

    pub fn open_folder(path: &Path) {
        // SAFETY: см. launch
        unsafe { ShellExecuteW(std::ptr::null_mut(), wide("open").as_ptr(), wide_path(path).as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL) };
    }

    /// Единственный экземпляр установщика/деинсталлятора (то же имя, что у C#).
    pub struct SingleInstance(HANDLE);
    impl SingleInstance {
        pub fn acquire(name: &str) -> Option<SingleInstance> {
            // SAFETY: именованный мьютекс; ожидание 0 мс
            unsafe {
                let h = CreateMutexW(std::ptr::null(), 0, wide(name).as_ptr());
                if h.is_null() {
                    return None;
                }
                match WaitForSingleObject(h, 0) {
                    WAIT_OBJECT_0 | WAIT_ABANDONED => Some(SingleInstance(h)),
                    _ => {
                        CloseHandle(h);
                        None
                    }
                }
            }
        }
    }
    impl Drop for SingleInstance {
        fn drop(&mut self) {
            // SAFETY: мьютекс захвачен этим потоком
            unsafe {
                windows_sys::Win32::System::Threading::ReleaseMutex(self.0);
                CloseHandle(self.0);
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    pub fn register_uninstall(_: &str, _: &Path, _: &str) -> Result<(), String> {
        Ok(())
    }
    pub fn find_registered(_: &str) -> Option<Registered> {
        None
    }
    pub fn registered_version(_: &str) -> Option<String> {
        None
    }
    pub fn delete_registration(_: &str) {}
    pub fn delete_app_links(_: &Path) {}
    pub fn os_build() -> Option<(u32, u32)> {
        None
    }
    pub fn desktop_dir() -> PathBuf {
        PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("Desktop")
    }
    pub fn programs_dir() -> PathBuf {
        PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/share/applications")
    }
    pub fn program_files() -> PathBuf {
        PathBuf::from("/opt")
    }
    pub fn local_app_data() -> PathBuf {
        PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/share")
    }
    pub fn free_space(_: &Path) -> Option<u64> {
        None
    }
    pub fn create_shortcut(_: &Path, _: &Path, _: &Path, _: &str, _: &str) -> Result<(), String> {
        Err(eh_shared::lang::t("ярлыки только в Windows", "shortcuts are available only on Windows").into())
    }
    pub fn shortcut_target(_: &Path) -> Option<PathBuf> {
        None
    }
    pub fn close_running_app(_: &Path, _: u32) -> bool {
        true
    }
    pub fn wait_for_pid(_: u32, _: u32) {}
    pub fn launch(exe: &Path) -> bool {
        std::process::Command::new(exe).spawn().is_ok()
    }
    pub fn open_folder(_: &Path) {}
    pub struct SingleInstance;
    impl SingleInstance {
        pub fn acquire(_: &str) -> Option<SingleInstance> {
            Some(SingleInstance)
        }
    }
}

pub use imp::*;

/// Можно ли писать в папку (несуществующая проверяется по ближайшему родителю).
pub fn is_writable(folder: &Path, create_if_missing: bool) -> bool {
    if !folder.exists() {
        if !create_if_missing {
            return folder.parent().is_some_and(|p| p != folder && is_writable(p, false));
        }
        if std::fs::create_dir_all(folder).is_err() {
            return false;
        }
    }
    let probe = folder.join(format!(".write-probe-{}", std::process::id()));
    let ok = std::fs::write(&probe, b"probe").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// Отложенное удаление: cmd ждёт выхода деинсталлятора, стирает папку uninstall и
/// пустой корень, затем себя.
pub fn schedule_self_delete(uninstall_folder: &Path, root: &Path) {
    let script = std::env::temp_dir().join(format!("eh-uninstall-{}.cmd", std::process::id()));
    let body = format!(
        "@echo off\r\nping -n 4 127.0.0.1 >nul\r\nrd /s /q \"{}\"\r\ndir /b \"{}\" 2>nul | findstr /r \".*\" >nul || rd /q \"{}\"\r\ndel \"%~f0\"\r\n",
        uninstall_folder.display(),
        root.display(),
        root.display()
    );
    if std::fs::write(&script, body).is_err() {
        return;
    }
    let mut cmd = std::process::Command::new("cmd.exe");
    // Не из удаляемой папки: иначе cmd сам держит её текущим каталогом
    cmd.arg("/c")
        .arg(&script)
        .current_dir(std::env::temp_dir())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let _ = cmd.spawn();
}

#[cfg(all(test, windows))]
mod tests {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    /// Ссылки снимаются только у той копии, которую удаляют. Ветка реестра — своя
    /// песочница в HKCU\Software\EditorHelperTest, настоящие классы не трогаются.
    #[test]
    fn app_links_removed_only_for_this_copy() {
        let classes = format!(r"Software\EditorHelperTest\links-{}\Classes", std::process::id());
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let write = |exe: &str| {
            let (k, _) = hkcu.create_subkey(format!(r"{classes}\editorhelper\shell\open\command")).unwrap();
            k.set_value("", &format!("\"{exe}\" --eh-open \"%1\"")).unwrap();
            let (k, _) = hkcu.create_subkey(format!(r"{classes}\AppUserModelId\EditorHelper.Desktop")).unwrap();
            k.set_value("DisplayName", &"Editor Helper").unwrap();
        };
        let mine = std::path::Path::new(r"C:\Test\Editor Helper");
        write(r"D:\Other copy\EditorHelper.exe");
        assert!(!super::imp::delete_app_links_in(&classes, mine), "чужая копия");
        assert!(hkcu.open_subkey(format!(r"{classes}\editorhelper")).is_ok());
        write(r"c:\test\editor helper\EditorHelper.exe");
        assert!(super::imp::delete_app_links_in(&classes, mine));
        assert!(hkcu.open_subkey(format!(r"{classes}\editorhelper")).is_err());
        assert!(hkcu.open_subkey(format!(r"{classes}\AppUserModelId\EditorHelper.Desktop")).is_err());
        let _ = hkcu.delete_subkey_all(classes.trim_end_matches(r"\Classes"));
    }
}
