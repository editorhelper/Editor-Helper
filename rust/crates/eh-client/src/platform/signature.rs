//! Проверка цифровой подписи установщика средствами Windows (WinVerifyTrust, как в
//! свойствах файла). Ничего не обходит: результат только показывается перед запуском.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SignatureState {
    Trusted,
    #[default]
    Unsigned,
    Invalid,
}

#[cfg(windows)]
pub fn check(path: &std::path::Path) -> SignatureState {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::core::GUID;
    use windows_sys::Win32::Security::WinTrust::{
        WinVerifyTrust, WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0, WINTRUST_FILE_INFO, WTD_CACHE_ONLY_URL_RETRIEVAL, WTD_CHOICE_FILE,
        WTD_REVOKE_NONE, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE,
    };
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    // SAFETY: структуры обнулены и заполнены указателями на живые буферы; после проверки
    // состояние закрывается вторым вызовом (WTD_STATEACTION_CLOSE), утечки нет
    unsafe {
        let mut file: WINTRUST_FILE_INFO = std::mem::zeroed();
        file.cbStruct = std::mem::size_of::<WINTRUST_FILE_INFO>() as u32;
        file.pcwszFilePath = wide.as_ptr();
        let mut data: WINTRUST_DATA = std::mem::zeroed();
        data.cbStruct = std::mem::size_of::<WINTRUST_DATA>() as u32;
        data.dwUIChoice = WTD_UI_NONE;
        // Без проверки отзыва по сети: офлайн проверка не должна зависать
        data.fdwRevocationChecks = WTD_REVOKE_NONE;
        data.dwUnionChoice = WTD_CHOICE_FILE;
        data.Anonymous = WINTRUST_DATA_0 { pFile: &mut file };
        data.dwStateAction = WTD_STATEACTION_VERIFY;
        data.dwProvFlags = WTD_CACHE_ONLY_URL_RETRIEVAL;
        let mut action: GUID = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        let status = WinVerifyTrust(std::ptr::null_mut(), &mut action, &mut data as *mut _ as *mut _);
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(std::ptr::null_mut(), &mut action, &mut data as *mut _ as *mut _);
        match status as u32 {
            0 => SignatureState::Trusted,
            // TRUST_E_NOSIGNATURE и родственные: файл просто не подписан
            0x800B0100 | 0x800B0003 | 0x800B0001 => SignatureState::Unsigned,
            _ => SignatureState::Invalid,
        }
    }
}

#[cfg(not(windows))]
pub fn check(_path: &std::path::Path) -> SignatureState {
    SignatureState::Unsigned
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn system_files_are_trusted_and_random_files_unsigned() {
        let notepad = std::path::Path::new(r"C:\Windows\System32\notepad.exe");
        if notepad.exists() {
            // notepad подписан каталогом Windows: Trusted или (на некоторых сборках) Unsigned по встроенной подписи
            assert_ne!(check(notepad), SignatureState::Invalid);
        }
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("fake.exe");
        std::fs::write(&fake, b"MZ not really a program").unwrap();
        assert_eq!(check(&fake), SignatureState::Unsigned);
    }
}
