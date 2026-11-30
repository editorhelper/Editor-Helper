//! EditorHelperUpdater.exe --job <updater-job.json>
//!
//! Запускается приложением из копии в папке данных пользователя (сам себя установщик
//! не перезаписывает). Окна нет: ход и итог пишутся в журнал и файл итога.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use eh_shared::update_job::UpdaterJob;
use eh_updater::{Launched, Platform, Updater};

fn user_data() -> PathBuf {
    std::env::var("EDITORHELPER_USER_DATA")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::var("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|_| std::env::temp_dir()).join("EditorHelper"))
}

fn log_line(_dir: &Path, text: &str) {
    eh_shared::diagnostics::info("updater", text);
}

fn exit_with_logs(code: i32) -> ! {
    eh_shared::diagnostics::log(if code == 0 { eh_shared::diagnostics::Level::Info } else { eh_shared::diagnostics::Level::Error }, "updater.exit", &format!("Завершение обновлятора: {code}"));
    let _ = eh_shared::diagnostics::flush(Duration::from_secs(2));
    std::process::exit(code)
}

struct System;

struct App(Child);

impl Launched for App {
    fn exited(&mut self) -> bool {
        !matches!(self.0.try_wait(), Ok(None))
    }
    fn kill(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Platform for System {
    fn wait_exit(&self, pid: u32, timeout: Duration) -> bool {
        wait_pid(pid, timeout)
    }

    fn run_installer(&self, installer: &Path, install_dir: &Path, timeout: Duration) -> Result<i32, String> {
        let dir = install_dir.display().to_string();
        let mut child = Command::new(installer)
            .args(["--update", "--no-launch", "--install-dir", dir.trim_end_matches(['\\', '/'])])
            .current_dir(installer.parent().unwrap_or(Path::new(".")))
            .spawn()
            .map_err(|e| e.to_string())?;
        let started = Instant::now();
        loop {
            if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                return Ok(status.code().unwrap_or(-1));
            }
            if started.elapsed() > timeout {
                let _ = child.kill();
                return Err("установщик не завершился вовремя".into());
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    }

    fn launch(&self, exe: &Path) -> Result<Box<dyn Launched>, String> {
        let child = Command::new(exe).current_dir(exe.parent().unwrap_or(Path::new("."))).spawn().map_err(|e| e.to_string())?;
        Ok(Box::new(App(child)))
    }

    fn set_registered_version(&self, version: &str) {
        #[cfg(windows)]
        {
            use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};
            // Тот же ключ, что у установщика (и тот же тестовый ключ на стенде)
            let key = std::env::var("EH_SETUP_REGISTRY_KEY")
                .ok()
                .filter(|k| k.starts_with(r"Software\EditorHelperTests\") && !k.contains(".."))
                .unwrap_or_else(|| r"Software\Microsoft\Windows\CurrentVersion\Uninstall\EditorHelper".into());
            if let Ok(k) = winreg::RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(&key, KEY_SET_VALUE) {
                let _ = k.set_value("DisplayVersion", &version.to_string());
            }
        }
        #[cfg(not(windows))]
        let _ = version;
    }

    fn free_space(&self, path: &Path) -> Option<u64> {
        free_space(path)
    }

    fn sleep(&self, d: Duration) {
        std::thread::sleep(d);
    }

    fn now(&self) -> i64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
    }
}

#[cfg(windows)]
fn wait_pid(pid: u32, timeout: Duration) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};
    // SAFETY: дескриптор проверяется и закрывается в этой же функции
    unsafe {
        let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if h.is_null() {
            return true; // процесса уже нет
        }
        let r = WaitForSingleObject(h, timeout.as_millis().min(u32::MAX as u128) as u32);
        CloseHandle(h);
        r == WAIT_OBJECT_0
    }
}

#[cfg(not(windows))]
fn wait_pid(_pid: u32, _timeout: Duration) -> bool {
    true
}

#[cfg(windows)]
fn free_space(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut free = 0u64;
    // SAFETY: строка с нулём живёт до конца вызова, указатели на локальные переменные
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
    (ok != 0).then_some(free)
}

#[cfg(not(windows))]
fn free_space(_path: &Path) -> Option<u64> {
    None
}

/// Один обновлятор за раз: второй экземпляр сразу выходит.
struct Lock(PathBuf);

impl Lock {
    fn take(dir: &Path) -> Option<Lock> {
        let path = dir.join("updater").join("updater.lock");
        let _ = std::fs::create_dir_all(path.parent()?);
        // Замок старше получаса — от упавшего обновлятора
        if std::fs::metadata(&path).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e > Duration::from_secs(1800))) {
            let _ = std::fs::remove_file(&path);
        }
        std::fs::OpenOptions::new().write(true).create_new(true).open(&path).ok().map(|_| Lock(path))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn main() {
    eh_shared::diagnostics::init("updater.log");
    eh_shared::diagnostics::install_panic_hook("updater.panic");
    let args: Vec<String> = std::env::args().skip(1).collect();
    let data = user_data();
    let Some(job_path) = args.windows(2).find(|w| w[0] == "--job").map(|w| PathBuf::from(&w[1])) else {
        eprintln!("использование: EditorHelperUpdater --job <updater-job.json>");
        exit_with_logs(2);
    };
    let Some(_lock) = Lock::take(&data) else {
        log_line(&data, "другой обновлятор уже работает");
        exit_with_logs(3);
    };
    let job: UpdaterJob = match std::fs::read_to_string(&job_path).ok().and_then(|t| serde_json::from_str(t.trim_start_matches('\u{feff}')).ok()) {
        Some(j) => j,
        None => {
            log_line(&data, &format!("задание {} не читается", job_path.display()));
            exit_with_logs(2);
        }
    };
    let log_dir = data.clone();
    let updater = Updater {
        user_data: data,
        trusted_keys: eh_shared::update_signature::TRUSTED_UPDATE_KEYS.iter().map(|s| s.to_string()).collect(),
        platform: &System,
        log: Box::new(move |t| log_line(&log_dir, t)),
    };
    let result = updater.run(&job);
    exit_with_logs(if result.status == "succeeded" { 0 } else { 1 });
}
