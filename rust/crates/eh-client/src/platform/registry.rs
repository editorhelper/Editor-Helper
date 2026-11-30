//! Реестр, версия файла и переменные окружения в путях.

use std::path::Path;

/// Запись «Установленных приложений» — остаток удалённой программы: указаны абсолютные
/// пути (папка установки, деинсталлятор, значок), и ни одного из них нет на диске.
/// Если путей нет или они относительные (MsiExec.exe /X{…}) — судить не по чему, запись верна.
pub fn is_stale_entry(install_location: Option<&str>, uninstall: Option<&str>, icon: Option<&str>, exists: &dyn Fn(&Path) -> bool) -> bool {
    let clean = |s: &str| -> Option<std::path::PathBuf> {
        let s = expand_env(s.trim());
        // «"C:\App\uninst.exe" /S», «C:\App\setup.exe -uninstall», «C:\App\app.exe,0»
        let s = match s.strip_prefix('"') {
            Some(rest) => rest.split('"').next().unwrap_or("").to_string(),
            None => s,
        };
        let s = match s.to_lowercase().find(".exe") {
            Some(i) => s[..i + 4].to_string(),
            None => s.split(',').next().unwrap_or("").trim().to_string(),
        };
        let p = std::path::PathBuf::from(s.trim());
        (p.is_absolute() && p.components().count() > 2).then_some(p)
    };
    let candidates: Vec<std::path::PathBuf> = [install_location, uninstall, icon].into_iter().flatten().filter_map(clean).collect();
    !candidates.is_empty() && !candidates.iter().any(|p| exists(p))
}

#[cfg(windows)]
pub fn uninstall_entries() -> Vec<(String, Option<String>)> {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY};
    let mut out = vec![];
    for hive in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
            let root = winreg::RegKey::predef(hive);
            let Ok(uninstall) = root.open_subkey_with_flags(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall", KEY_READ | view) else { continue };
            for name in uninstall.enum_keys().flatten() {
                let Ok(key) = uninstall.open_subkey_with_flags(&name, KEY_READ | view) else { continue };
                let display: Result<String, _> = key.get_value("DisplayName");
                if let Some(d) = display.ok().map(|d| d.trim().to_string()).filter(|d| !d.is_empty()) {
                    let version: Option<String> = key.get_value("DisplayVersion").ok();
                    let text = |v: &str| key.get_value::<String, _>(v).ok();
                    // Программу удалили вручную, а запись осталась: такая запись установку не доказывает
                    if is_stale_entry(text("InstallLocation").as_deref(), text("UninstallString").as_deref(), text("DisplayIcon").as_deref(), &|p| p.exists()) {
                        continue;
                    }
                    out.push((d, version));
                }
            }
        }
    }
    out
}

#[cfg(not(windows))]
pub fn uninstall_entries() -> Vec<(String, Option<String>)> {
    vec![]
}

/// Запись «Установленных приложений» с папкой установки (если программа её указала).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UninstallEntry {
    pub name: String,
    pub version: Option<String>,
    pub location: Option<std::path::PathBuf>,
    /// Главный EXE из DisplayIcon («C:\…\AfterFX.exe,0»), если он указан
    pub icon_exe: Option<std::path::PathBuf>,
    /// Имя ключа записи (у MSI — код продукта {GUID})
    pub key: String,
    /// Команда удаления, которую программа сама записала в Windows
    pub uninstall_string: Option<String>,
    pub quiet_uninstall_string: Option<String>,
    /// Установлена через Windows Installer (MSI)
    pub windows_installer: bool,
    /// Запись пользователя (HKCU): удаление не требует прав администратора
    pub per_user: bool,
    /// Запись HKLM в 32-битном разделе (WOW6432Node). У HKCU разделы общие — всегда false.
    pub view32: bool,
}

#[cfg(windows)]
pub fn uninstall_details() -> Vec<UninstallEntry> {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY};
    let mut out = vec![];
    for hive in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
            let root = winreg::RegKey::predef(hive);
            let Ok(uninstall) = root.open_subkey_with_flags(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall", KEY_READ | view) else { continue };
            for name in uninstall.enum_keys().flatten() {
                let Ok(key) = uninstall.open_subkey_with_flags(&name, KEY_READ | view) else { continue };
                let text = |v: &str| key.get_value::<String, _>(v).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
                let Some(display) = text("DisplayName") else { continue };
                if is_stale_entry(text("InstallLocation").as_deref(), text("UninstallString").as_deref(), text("DisplayIcon").as_deref(), &|p| p.exists()) {
                    continue;
                }
                let location = text("InstallLocation").map(|l| std::path::PathBuf::from(expand_env(l.trim_matches('"'))));
                let icon_exe = text("DisplayIcon").and_then(|i| {
                    let i = expand_env(i.trim_matches('"'));
                    let i = i.split(',').next().unwrap_or("").trim().trim_matches('"').to_string();
                    i.to_lowercase().ends_with(".exe").then(|| std::path::PathBuf::from(i))
                });
                let msi: u32 = key.get_value("WindowsInstaller").unwrap_or(0);
                let entry = UninstallEntry {
                    name: display,
                    version: text("DisplayVersion"),
                    location,
                    icon_exe,
                    key: name.clone(),
                    uninstall_string: text("UninstallString"),
                    quiet_uninstall_string: text("QuietUninstallString"),
                    windows_installer: msi == 1,
                    per_user: hive == HKEY_CURRENT_USER,
                    view32: hive == HKEY_LOCAL_MACHINE && view == KEY_WOW64_32KEY,
                };
                if !out.contains(&entry) {
                    out.push(entry);
                }
            }
        }
    }
    out
}

#[cfg(not(windows))]
pub fn uninstall_details() -> Vec<UninstallEntry> {
    vec![]
}

/// Путь EXE из App Paths («AfterFX.exe» → полный путь): так программа находится и в
/// нестандартной папке, без обхода дисков.
#[cfg(windows)]
pub fn app_paths(exe: &str) -> Vec<std::path::PathBuf> {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY};
    let mut out: Vec<std::path::PathBuf> = vec![];
    for hive in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
            let path = format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{exe}");
            let Ok(key) = winreg::RegKey::predef(hive).open_subkey_with_flags(&path, KEY_READ | view) else { continue };
            if let Ok(v) = key.get_value::<String, _>("") {
                let p = std::path::PathBuf::from(expand_env(v.trim().trim_matches('"')));
                if !out.contains(&p) {
                    out.push(p);
                }
            }
        }
    }
    out
}

#[cfg(not(windows))]
pub fn app_paths(_exe: &str) -> Vec<std::path::PathBuf> {
    vec![]
}

#[cfg(windows)]
pub fn key_exists(full: &str, value: Option<&str>) -> bool {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY};
    let Some((hive, rest)) = full.split_once('\\') else { return false };
    let hive = match hive.to_uppercase().as_str() {
        "HKLM" | "HKEY_LOCAL_MACHINE" => HKEY_LOCAL_MACHINE,
        "HKCU" | "HKEY_CURRENT_USER" => HKEY_CURRENT_USER,
        _ => return false,
    };
    for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
        if let Ok(key) = winreg::RegKey::predef(hive).open_subkey_with_flags(rest, KEY_READ | view) {
            if value.is_none_or(|v| key.get_raw_value(v).is_ok()) {
                return true;
            }
        }
    }
    false
}

#[cfg(not(windows))]
pub fn key_exists(_full: &str, _value: Option<&str>) -> bool {
    false
}

/// %VAR% в пути (как Environment.ExpandEnvironmentVariables: неизвестные остаются как есть).
pub fn expand_env(path: &str) -> String {
    let mut out = String::new();
    let mut rest = path;
    while let Some(start) = rest.find('%') {
        let (before, after) = rest.split_at(start);
        out.push_str(before);
        match after[1..].find('%') {
            Some(end) => {
                let name = &after[1..1 + end];
                match std::env::var(name) {
                    Ok(v) if !name.is_empty() => out.push_str(&v),
                    _ => out.push_str(&after[..end + 2]),
                }
                rest = &after[end + 2..];
            }
            None => {
                out.push_str(after);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// ProductVersion, иначе FileVersion из ресурсов версии файла.
#[cfg(windows)]
pub fn file_version(path: &Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    // SAFETY: путь завершён нулём; буфер версии выделен нужного размера и живёт, пока читаем из него
    unsafe {
        let mut handle = 0u32;
        let size = GetFileVersionInfoSizeW(wide.as_ptr(), &mut handle);
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        if GetFileVersionInfoW(wide.as_ptr(), 0, size, buf.as_mut_ptr() as _) == 0 {
            return None;
        }
        // Первая пара язык/кодировка из \VarFileInfo\Translation
        let mut ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut len = 0u32;
        let tr: Vec<u16> = "\\VarFileInfo\\Translation\0".encode_utf16().collect();
        let mut lang = (0x0409u16, 0x04B0u16);
        if VerQueryValueW(buf.as_ptr() as _, tr.as_ptr(), &mut ptr, &mut len) != 0 && len >= 4 {
            let p = ptr as *const u16;
            lang = (*p, *p.add(1));
        }
        for name in ["ProductVersion", "FileVersion"] {
            let q: Vec<u16> = format!("\\StringFileInfo\\{:04x}{:04x}\\{name}\0", lang.0, lang.1).encode_utf16().collect();
            if VerQueryValueW(buf.as_ptr() as _, q.as_ptr(), &mut ptr, &mut len) != 0 && len > 0 {
                let s = std::slice::from_raw_parts(ptr as *const u16, len as usize);
                let text = String::from_utf16_lossy(s).trim_end_matches('\0').trim().to_string();
                if !text.is_empty() {
                    return Some(text);
                }
            }
        }
        None
    }
}

#[cfg(not(windows))]
pub fn file_version(_path: &Path) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn expands_known_variables_only() {
        std::env::set_var("EH_TEST_DIR", "C:\\Prog");
        assert_eq!(super::expand_env("%EH_TEST_DIR%\\App\\a.exe"), "C:\\Prog\\App\\a.exe");
        assert_eq!(super::expand_env("%NO_SUCH_VAR_EH%\\a"), "%NO_SUCH_VAR_EH%\\a");
        assert_eq!(super::expand_env("100%"), "100%");
    }

    #[test]
    fn stale_uninstall_entries() {
        use std::path::Path;
        let have = |list: &'static [&'static str]| move |p: &Path| list.iter().any(|x| Path::new(x) == p);
        // Flowframes как на настоящем компьютере: запись есть, папки и деинсталлятора нет
        let none = have(&[]);
        assert!(super::is_stale_entry(
            Some(r"C:\Users\u\AppData\Local\Flowframes"),
            Some(r"C:\Users\u\AppData\Local\Flowframes\setup.exe -uninstall"),
            None,
            &none
        ));
        let ok = have(&[r"C:\Users\u\AppData\Local\Flowframes"]);
        assert!(!super::is_stale_entry(Some(r"C:\Users\u\AppData\Local\Flowframes"), None, None, &ok));
        let icon = have(&[r"C:\Program Files\HandBrake\HandBrake.exe"]);
        assert!(!super::is_stale_entry(None, None, Some(r"C:\Program Files\HandBrake\HandBrake.exe,0"), &icon));
        let un = have(&[r"C:\Program Files\App\uninst.exe"]);
        assert!(!super::is_stale_entry(None, Some(r#""C:\Program Files\App\uninst.exe" /S"#), None, &un));
        // MSI без путей — судить не по чему
        assert!(!super::is_stale_entry(None, Some("MsiExec.exe /X{1225EE9A-3F50-4C75-ACBD-B00996C151F8}"), None, &none));
        assert!(!super::is_stale_entry(None, None, None, &none));
    }

    #[cfg(windows)]
    #[test]
    fn reads_real_system_data() {
        assert!(!super::uninstall_entries().is_empty(), "в Windows всегда есть установленные программы");
        let v = super::file_version(std::path::Path::new(r"C:\Windows\System32\notepad.exe"));
        assert!(v.is_some_and(|v| v.starts_with("10.") || v.starts_with("11.")));
        assert!(super::key_exists(r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion", Some("ProgramFilesDir")));
    }
}
