//! Запуск установщика через оболочку Windows (UAC, SmartScreen и Defender работают как
//! при двойном щелчке) и снимок дерева процессов для ожидания установки.

use std::collections::HashMap;
use std::path::Path;

#[derive(Debug)]
pub struct Launched {
    pub pid: u32,
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[derive(Debug)]
pub enum LaunchError {
    UacCancelled,
    Failed(String),
}

impl std::fmt::Display for LaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LaunchError::UacCancelled => f.write_str(crate::lang::t(
                "Запуск установщика отменён в окне контроля учётных записей (UAC).",
                "Launching the installer was cancelled in the User Account Control (UAC) window.",
            )),
            LaunchError::Failed(m) => f.write_str(&crate::tf!("Windows не запустила установщик: {}", "Windows did not start the installer: {}", m)),
        }
    }
}

impl std::error::Error for LaunchError {}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, GetProcessId, WaitForSingleObject};
    use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    /// Запуск установщика; `args` — параметры из карточки (передаются как есть, без оболочки).
    pub fn start(installer: &Path, args: Option<&str>) -> Result<Launched, LaunchError> {
        let is_msi = installer.extension().is_some_and(|e| e.eq_ignore_ascii_case("msi"));
        let extra = args.map(str::trim).filter(|a| !a.is_empty());
        let (file, params) = if is_msi {
            let p = format!("/i \"{}\"{}", installer.display(), extra.map(|a| format!(" {a}")).unwrap_or_default());
            (wide(std::ffi::OsStr::new("msiexec.exe")), Some(wide(std::ffi::OsStr::new(&p))))
        } else {
            (wide(installer.as_os_str()), extra.map(|a| wide(std::ffi::OsStr::new(a))))
        };
        shell_execute(file, params, installer.parent(), "open")
    }

    /// Команда удаления, записанная программой в Windows: EXE и его параметры как есть,
    /// без командной оболочки. Права — как попросит сам деинсталлятор (UAC по манифесту).
    pub fn start_command(exe: &Path, params: &str) -> Result<Launched, LaunchError> {
        let p = params.trim();
        shell_execute(wide(exe.as_os_str()), (!p.is_empty()).then(|| wide(std::ffi::OsStr::new(p))), exe.parent(), "open")
    }

    /// Полные пути EXE всех процессов, которые можно прочитать без прав администратора.
    pub fn running_images() -> Vec<std::path::PathBuf> {
        use windows_sys::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
        let mut out = vec![];
        for pid in snapshot().into_keys() {
            if pid == 0 {
                continue;
            }
            // SAFETY: открываем процесс только для чтения пути; дескриптор закрывается ниже
            let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            if h.is_null() {
                continue;
            }
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            // SAFETY: буфер и его длина переданы корректно
            if unsafe { QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) } != 0 {
                out.push(std::path::PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])));
            }
            // SAFETY: свой дескриптор
            unsafe { CloseHandle(h) };
        }
        out
    }

    /// Свой exe с правами администратора (окно UAC) и аргументами.
    pub fn start_elevated(exe: &Path, args: &[&str]) -> Result<Launched, LaunchError> {
        let params: Vec<String> = args.iter().map(|a| format!("\"{}\"", a.replace('"', ""))).collect();
        shell_execute(wide(exe.as_os_str()), Some(wide(std::ffi::OsStr::new(&params.join(" ")))), exe.parent(), "runas")
    }

    fn shell_execute(file: Vec<u16>, params: Option<Vec<u16>>, dir: Option<&Path>, verb: &str) -> Result<Launched, LaunchError> {
        let dir = dir.map(|d| wide(d.as_os_str()));
        let verb = wide(std::ffi::OsStr::new(verb));
        // SAFETY: структура обнулена и заполнена указателями на живые буферы до конца вызова
        let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = params.as_ref().map(|p| p.as_ptr()).unwrap_or(std::ptr::null());
        info.lpDirectory = dir.as_ref().map(|d| d.as_ptr()).unwrap_or(std::ptr::null());
        info.nShow = SW_SHOWNORMAL;
        // SAFETY: info валидна, см. выше
        let ok = unsafe { ShellExecuteExW(&mut info) };
        if ok == 0 {
            // SAFETY: чтение кода последней ошибки потока
            let code = unsafe { GetLastError() };
            if code == 1223 {
                return Err(LaunchError::UacCancelled);
            }
            return Err(LaunchError::Failed(std::io::Error::from_raw_os_error(code as i32).to_string()));
        }
        if info.hProcess.is_null() {
            return Err(LaunchError::Failed(crate::lang::t("процесс не создан", "the process was not created").into()));
        }
        // SAFETY: hProcess — действительный дескриптор процесса, возвращённый ShellExecuteExW
        let pid = unsafe { GetProcessId(info.hProcess) };
        Ok(Launched { pid, handle: info.hProcess })
    }

    impl Launched {
        pub fn exit_code(&self) -> Option<i32> {
            let mut code: u32 = 0;
            // SAFETY: handle принадлежит нам до Drop
            let exited = unsafe { WaitForSingleObject(self.handle, 0) } == 0;
            if !exited {
                return None;
            }
            // SAFETY: как выше
            (unsafe { GetExitCodeProcess(self.handle, &mut code) } != 0).then_some(code as i32)
        }
    }

    impl Drop for Launched {
        fn drop(&mut self) {
            // SAFETY: дескриптор закрывается ровно один раз
            unsafe { CloseHandle(self.handle) };
        }
    }

    unsafe impl Send for Launched {}

    pub fn snapshot() -> HashMap<u32, u32> {
        let mut out = HashMap::new();
        // SAFETY: Toolhelp-снимок всех процессов; дескриптор закрывается ниже
        let snap: HANDLE = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snap.is_null() || snap == (-1isize) as HANDLE {
            return out;
        }
        // SAFETY: структура обнулена, размер задан, как требует API
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        // SAFETY: snap и entry валидны
        if unsafe { Process32FirstW(snap, &mut entry) } != 0 {
            loop {
                out.insert(entry.th32ProcessID, entry.th32ParentProcessID);
                // SAFETY: как выше
                if unsafe { Process32NextW(snap, &mut entry) } == 0 {
                    break;
                }
            }
        }
        // SAFETY: закрываем свой дескриптор
        unsafe { CloseHandle(snap) };
        out
    }
}

#[cfg(windows)]
pub use imp::{running_images, snapshot, start, start_command, start_elevated};

#[cfg(not(windows))]
pub fn start_command(_exe: &Path, _params: &str) -> Result<Launched, LaunchError> {
    Err(LaunchError::Failed("только Windows".into()))
}

#[cfg(not(windows))]
pub fn running_images() -> Vec<std::path::PathBuf> {
    vec![]
}

#[cfg(not(windows))]
pub fn start(_installer: &Path, _args: Option<&str>) -> Result<Launched, LaunchError> {
    Err(LaunchError::Failed("только Windows".into()))
}

#[cfg(not(windows))]
pub fn start_elevated(_exe: &Path, _args: &[&str]) -> Result<Launched, LaunchError> {
    Err(LaunchError::Failed("только Windows".into()))
}

#[cfg(not(windows))]
pub fn snapshot() -> HashMap<u32, u32> {
    HashMap::new()
}

#[cfg(not(windows))]
impl Launched {
    pub fn exit_code(&self) -> Option<i32> {
        None
    }
}

/// Открыть ссылку или папку в оболочке (только http(s) и существующие пути).
#[cfg(windows)]
pub fn shell_open(target: &str) -> bool {
    use std::os::windows::ffi::OsStrExt;
    let w: Vec<u16> = std::ffi::OsStr::new(target).encode_wide().chain(std::iter::once(0)).collect();
    let verb: Vec<u16> = std::ffi::OsStr::new("open").encode_wide().chain(std::iter::once(0)).collect();
    // SAFETY: строки завершены нулём и живут до конца вызова
    let r = unsafe { windows_sys::Win32::UI::Shell::ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), w.as_ptr(), std::ptr::null(), std::ptr::null(), 1) };
    r as isize > 32
}

#[cfg(not(windows))]
pub fn shell_open(_target: &str) -> bool {
    false
}
