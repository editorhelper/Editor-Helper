//! Криптографический идентификатор устройства (как DeviceIdentity.cs): 256 бит
//! случайности в base64url, хранится под DPAPI в `device.key`. Серверу уходит только
//! его SHA-256, сам идентификатор устройство не покидает.

use std::sync::OnceLock;

use base64::Engine;
use rand::RngCore;

use crate::platform::dpapi;

static CACHED: OnceLock<String> = OnceLock::new();

fn key_file() -> std::path::PathBuf {
    crate::paths::user_data().join("device.key")
}

pub fn device_id() -> String {
    CACHED.get_or_init(|| load().unwrap_or_else(create)).clone()
}

fn load() -> Option<String> {
    let sealed = std::fs::read(key_file()).ok()?;
    let mut clear = dpapi::unprotect(&sealed).ok()?;
    let id = String::from_utf8_lossy(&clear).trim().to_string();
    dpapi::zero(&mut clear);
    (16..=128).contains(&id.len()).then_some(id)
}

fn create() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let id = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    // Не записалось — идентификатор живёт в памяти процесса, привязка на сервере всё равно будет
    if let Ok(sealed) = dpapi::protect(id.as_bytes()) {
        let _ = std::fs::write(key_file(), sealed);
    }
    id
}

/// Метка устройства для бота: «ИМЯ-ПК · Windows 10.0» (как Environment.OSVersion в .NET).
pub fn device_label() -> String {
    let machine = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".into());
    format!("{machine} · Windows {}", os_version())
}

/// Версия Windows для поддержки: «10.0, сборка 26200» (по сборке видно Windows 10 или 11).
#[cfg(windows)]
pub fn windows_version() -> String {
    use winreg::enums::HKEY_LOCAL_MACHINE;
    let build = winreg::RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
        .ok()
        .and_then(|k| k.get_value::<String, _>("CurrentBuild").ok())
        .filter(|b| b.chars().all(|c| c.is_ascii_digit()));
    match build {
        Some(b) => format!("{}, сборка {b}", os_version()),
        None => os_version(),
    }
}

#[cfg(not(windows))]
pub fn windows_version() -> String {
    os_version()
}

#[cfg(windows)]
fn os_version() -> String {
    use winreg::enums::HKEY_LOCAL_MACHINE;
    let key = winreg::RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    if let Ok(k) = key {
        let major: Result<u32, _> = k.get_value("CurrentMajorVersionNumber");
        let minor: Result<u32, _> = k.get_value("CurrentMinorVersionNumber");
        if let (Ok(a), Ok(b)) = (major, minor) {
            return format!("{a}.{b}");
        }
    }
    "10.0".into()
}

#[cfg(not(windows))]
fn os_version() -> String {
    "10.0".into()
}
