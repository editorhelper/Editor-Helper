//! Windows DPAPI (CurrentUser, без дополнительной энтропии) — тот же формат, что у
//! ProtectedData в C#-клиенте: файлы session.bin, accounts.bin и device.key, созданные
//! прежней версией, читаются новой, и наоборот. Файл, скопированный на другую машину
//! или другому пользователю Windows, не расшифровывается.

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB};

    fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 }
    }

    /// Копирует результат в Vec и освобождает буфер Windows.
    unsafe fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
        // SAFETY: Windows вернула буфер cbData байт, выделенный LocalAlloc; он освобождается ниже
        let v = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec() };
        unsafe { LocalFree(out.pbData as _) };
        v
    }

    pub fn protect(data: &[u8]) -> Result<Vec<u8>, String> {
        let input = blob(data);
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        // SAFETY: входной блоб указывает на живой срез, выходной заполняет Windows
        let ok = unsafe { CryptProtectData(&input, std::ptr::null(), std::ptr::null(), std::ptr::null(), std::ptr::null(), 0, &mut out) };
        if ok == 0 {
            return Err(format!("DPAPI: CryptProtectData не удалась ({})", std::io::Error::last_os_error()));
        }
        Ok(unsafe { take(out) })
    }

    pub fn unprotect(data: &[u8]) -> Result<Vec<u8>, String> {
        let input = blob(data);
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        // SAFETY: как выше
        let ok = unsafe { CryptUnprotectData(&input, std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null(), 0, &mut out) };
        if ok == 0 {
            return Err(format!("DPAPI: CryptUnprotectData не удалась ({})", std::io::Error::last_os_error()));
        }
        Ok(unsafe { take(out) })
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn protect(_data: &[u8]) -> Result<Vec<u8>, String> {
        Err("DPAPI доступен только в Windows".into())
    }
    pub fn unprotect(_data: &[u8]) -> Result<Vec<u8>, String> {
        Err("DPAPI доступен только в Windows".into())
    }
}

pub use imp::{protect, unprotect};

/// Затирает чувствительные данные в памяти после использования.
pub fn zero(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        // SAFETY: запись по валидной ссылке; volatile не даёт компилятору выбросить затирание
        unsafe { std::ptr::write_volatile(b, 0) };
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let secret = b"token-123";
        let sealed = protect(secret).unwrap();
        assert_ne!(sealed.as_slice(), secret.as_slice());
        assert_eq!(unprotect(&sealed).unwrap(), secret);
        assert!(unprotect(b"garbage").is_err());
    }
}
