//! Метаданные установщика Windows (PE) без запуска и без скачивания целиком: по заголовку
//! (первые 64 КБ) находятся раздел ресурсов и блок цифровой подписи, их докачивают
//! отдельно. Из ресурсов берутся сведения о версии (компания, продукт, копирайт) и самая
//! крупная PNG-иконка, из блока подписи — имена в сертификатах (CN).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Где в файле лежат нужные части: (смещение, размер).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PeLayout {
    pub resources: Option<(u64, u64)>,
    pub certificate: Option<(u64, u64)>,
}

fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}

/// Разбор заголовка PE. None — это не PE-файл.
pub fn layout(header: &[u8]) -> Option<PeLayout> {
    if header.get(0..2)? != b"MZ" {
        return None;
    }
    let pe = u32_at(header, 0x3C)? as usize;
    if header.get(pe..pe + 4)? != b"PE\0\0" {
        return None;
    }
    let sections = u16_at(header, pe + 6)? as usize;
    let optional_size = u16_at(header, pe + 20)? as usize;
    let magic = u16_at(header, pe + 24)?;
    let dirs = pe + 24 + if magic == 0x10b { 96 } else { 112 };
    let (rsrc_rva, rsrc_size) = (u32_at(header, dirs + 16)?, u32_at(header, dirs + 20)?);
    // Каталог подписи хранит смещение в файле, а не RVA
    let (cert_off, cert_size) = (u32_at(header, dirs + 32)?, u32_at(header, dirs + 36)?);
    let table = pe + 24 + optional_size;
    let mut resources = None;
    for i in 0..sections.min(96) {
        let s = table + i * 40;
        let (vsize, va, raw_size, raw_ptr) = (u32_at(header, s + 8)?, u32_at(header, s + 12)?, u32_at(header, s + 16)?, u32_at(header, s + 20)?);
        if rsrc_size > 0 && va <= rsrc_rva && rsrc_rva < va + vsize.max(raw_size) {
            resources = Some(((raw_ptr + (rsrc_rva - va)) as u64, rsrc_size as u64));
        }
    }
    let certificate = (cert_off > 0 && cert_size > 0).then_some((cert_off as u64, cert_size as u64));
    Some(PeLayout { resources, certificate })
}

/// Строки сведений о версии (VS_VERSIONINFO) из байтов раздела ресурсов.
pub fn version_strings(resources: &[u8]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for key in ["CompanyName", "ProductName", "FileDescription", "ProductVersion", "FileVersion", "LegalCopyright", "OriginalFilename"] {
        let needle: Vec<u8> = key.encode_utf16().flat_map(|c| c.to_le_bytes()).chain([0, 0]).collect();
        let Some(i) = resources.windows(needle.len()).position(|w| w == needle.as_slice()) else { continue };
        // Значение выровнено по 4 байтам от начала структуры String (6 байт заголовка перед
        // именем), а не от начала раздела: данные ресурса не всегда лежат по кратному 4 адресу
        let Some(start) = i.checked_sub(6) else { continue };
        let mut j = start + (6 + needle.len()).div_ceil(4) * 4;
        while resources.get(j..j + 2) == Some(&[0, 0]) {
            j += 2;
        }
        let mut units = vec![];
        while let Some(c) = u16_at(resources, j) {
            if c == 0 || units.len() > 200 {
                break;
            }
            units.push(c);
            j += 2;
        }
        let value = String::from_utf16_lossy(&units).trim().to_string();
        // Соседний ключ вместо значения — значения нет
        if !value.is_empty() && value.chars().all(|c| !c.is_control()) && !value.ends_with("Name") && !value.ends_with("Description") {
            out.insert(key.to_string(), value);
        }
    }
    out
}

/// Самая крупная PNG-иконка из раздела ресурсов.
pub fn largest_png(resources: &[u8]) -> Option<Vec<u8>> {
    const SIG: &[u8] = b"\x89PNG\r\n\x1a\n";
    let mut best: Option<(u32, &[u8])> = None;
    let mut from = 0;
    while let Some(pos) = resources[from..].windows(SIG.len()).position(|w| w == SIG) {
        let start = from + pos;
        let width = resources.get(start + 16..start + 20).map(|b| u32::from_be_bytes(b.try_into().unwrap())).unwrap_or(0);
        if let Some(end) = resources[start..].windows(4).position(|w| w == b"IEND") {
            let png = &resources[start..start + end + 8];
            if best.is_none_or(|(w, _)| width > w) && width <= 4096 {
                best = Some((width, png));
            }
        }
        from = start + SIG.len();
    }
    best.map(|(_, b)| b.to_vec())
}

/// Имена (CN) из сертификатов блока подписи: подписант, центр сертификации, метка времени.
pub fn certificate_names(certificate: &[u8]) -> Vec<String> {
    // OID 2.5.4.3 (commonName) = 06 03 55 04 03, затем строковый тип и длина
    let mut out: Vec<String> = vec![];
    let mut i = 0;
    while i + 7 < certificate.len() {
        if certificate[i..i + 5] == [0x06, 0x03, 0x55, 0x04, 0x03] && matches!(certificate[i + 5], 0x0C | 0x13 | 0x14 | 0x1E) {
            let len = certificate[i + 6] as usize;
            if let Some(raw) = certificate.get(i + 7..i + 7 + len) {
                let name = if certificate[i + 5] == 0x1E {
                    String::from_utf16_lossy(&raw.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect::<Vec<_>>())
                } else {
                    String::from_utf8_lossy(raw).into_owned()
                };
                if !name.trim().is_empty() && !out.contains(&name) {
                    out.push(name);
                }
            }
            i += 7 + len;
        } else {
            i += 1;
        }
    }
    out
}

/// Подписант — сертификат, не являющийся центром сертификации или службой времени.
pub fn signer(names: &[String]) -> Option<String> {
    names
        .iter()
        .find(|n| {
            let l = n.to_lowercase();
            !(l.contains(" ca") || l.ends_with("ca") || l.contains("root") || l.contains("timestamp") || l.contains("time stamp") || l.contains("certification") || l.contains("trusted network"))
        })
        .cloned()
}

/// Что известно об установщике из его метаданных. Хранится в пакете, чтобы не докачивать
/// заголовки повторно; в определении сборки служит дополнительным доказательством.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct InstallerMeta {
    /// Имя и размер файла, с которого сняты сведения: сменился файл — сведения устарели.
    pub file: String,
    pub size_bytes: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub company: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub product: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub copyright: Option<String>,
    /// Имя в сертификате подписи. Сама подпись здесь не проверяется — это делает
    /// клиент на компьютере пользователя перед запуском.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signer: Option<String>,
}

impl InstallerMeta {
    pub fn new(file: &str, size: i64, strings: &BTreeMap<String, String>, certificate_names: &[String]) -> InstallerMeta {
        let get = |k: &str| strings.get(k).cloned();
        InstallerMeta {
            file: file.to_string(),
            size_bytes: size,
            company: get("CompanyName"),
            product: get("ProductName"),
            description: get("FileDescription"),
            version: get("ProductVersion").or_else(|| get("FileVersion")),
            copyright: get("LegalCopyright"),
            signer: signer(certificate_names),
        }
    }

    /// Владелец авторских прав: «© 2023 KpoJIuK. All rights reserved.» → «KpoJIuK».
    pub fn copyright_holder(&self) -> Option<String> {
        let raw = self.copyright.as_deref()?;
        let mut s = raw.replace('©', " ").replace("(c)", " ").replace("(C)", " ");
        for w in ["Copyright", "copyright", "All rights reserved", "all rights reserved", "Inc.", "Ltd."] {
            s = s.replace(w, " ");
        }
        let words: Vec<&str> = s
            .split(|c: char| c.is_whitespace() || c == ',' || c == '.')
            .filter(|w| !w.is_empty() && !w.chars().all(|c| c.is_ascii_digit() || c == '-'))
            .collect();
        (!words.is_empty()).then(|| words.join(" "))
    }

    /// Признак самораспаковывающегося архива сборщика (SFX-модуль репака).
    pub fn is_repack_shell(&self) -> bool {
        // Фирменный самораспаковывающийся установщик, подписанный самим производителем
        // (Maxon Self-Extracting Installer), — не оболочка сборщика
        if let (Some(signer), Some(company)) = (self.signer.as_deref(), self.company.as_deref()) {
            let (s, c) = (signer.to_lowercase(), company.to_lowercase());
            if !c.trim().is_empty() && (s.contains(c.trim()) || c.contains(s.trim())) {
                return false;
            }
        }
        [&self.description, &self.product].iter().filter_map(|v| v.as_deref()).any(|v| {
            let l = v.to_lowercase();
            l.contains("sfx") || l.contains("repack") || l.contains("self-extract")
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_real_windows_executable() {
        // Системная программа Windows: есть заголовок, ресурсы и сведения о версии
        let Ok(bytes) = std::fs::read(r"C:\Windows\System32\cmd.exe") else {
            eprintln!("SKIP: нет cmd.exe (не Windows)");
            return;
        };
        let l = layout(&bytes[..65536.min(bytes.len())]).unwrap();
        let (off, size) = l.resources.unwrap();
        let v = version_strings(&bytes[off as usize..(off + size) as usize]);
        assert_eq!(v.get("CompanyName").map(String::as_str), Some("Microsoft Corporation"), "{v:?}");
        assert!(v.get("OriginalFilename").is_some_and(|f| f.to_lowercase().starts_with("cmd.exe")));
        assert!(layout(b"not a pe file").is_none());
    }

    #[test]
    fn certificate_names_and_signer() {
        // CN как в DER: 06 03 55 04 03 0C <len> <utf8>
        let mut der = vec![0x30, 0x10];
        for name in ["Certum Code Signing 2021 CA", "Open Source Developer, Scott Rae", "Certum Timestamping 2021 CA"] {
            der.extend([0x06, 0x03, 0x55, 0x04, 0x03, 0x0C, name.len() as u8]);
            der.extend(name.as_bytes());
        }
        let names = certificate_names(&der);
        assert_eq!(names.len(), 3);
        assert_eq!(signer(&names).as_deref(), Some("Open Source Developer, Scott Rae"));
    }

    #[test]
    fn repack_shell_and_holder() {
        let mut s = BTreeMap::new();
        s.insert("CompanyName".to_string(), "KpoJIuK".to_string());
        s.insert("LegalCopyright".to_string(), "© KpoJIuK".to_string());
        s.insert("FileDescription".to_string(), "SFX module".to_string());
        let m = InstallerMeta::new("AE2024.exe", 10, &s, &[]);
        assert!(m.is_repack_shell());
        assert_eq!(m.copyright_holder().as_deref(), Some("KpoJIuK"));
        s.insert("FileDescription".to_string(), "Topaz Video Enhance AI".to_string());
        s.insert("LegalCopyright".to_string(), "Copyright (C) 2021 Topaz Labs LLC. All rights reserved.".to_string());
        let m = InstallerMeta::new("veai.exe", 10, &s, &[]);
        assert!(!m.is_repack_shell());
        assert_eq!(m.copyright_holder().as_deref(), Some("Topaz Labs LLC"));
        // Фирменный SFX, подписанный тем же производителем (Maxon App в канале)
        let mut s = BTreeMap::new();
        s.insert("CompanyName".to_string(), "Maxon Computer GmbH".to_string());
        s.insert("FileDescription".to_string(), "Maxon Self-Extracting Installer".to_string());
        let m = InstallerMeta::new("Maxon_App_2026.0.0_Win.exe", 10, &s, &["Maxon Computer GmbH".to_string()]);
        assert!(!m.is_repack_shell());
        let unsigned = InstallerMeta::new("Maxon_App_2026.0.0_Win.exe", 10, &s, &[]);
        assert!(unsigned.is_repack_shell(), "без подписи производителя — SFX неизвестного сборщика");
    }

    #[test]
    fn version_value_alignment_is_relative_to_the_string_struct() {
        // String: wLength, wValueLength, wType, «CompanyName\0», выравнивание, значение
        let mut block = vec![0u8, 0, 0, 0, 1, 0];
        block.extend("CompanyName".encode_utf16().chain([0]).flat_map(|c| c.to_le_bytes()));
        while block.len() % 4 != 0 {
            block.push(0);
        }
        block.extend("Maxon".encode_utf16().chain([0]).flat_map(|c| c.to_le_bytes()));
        for shift in 0..4 {
            let mut data = vec![0xAAu8; shift * 2];
            data.extend(&block);
            assert_eq!(version_strings(&data).get("CompanyName").map(String::as_str), Some("Maxon"), "сдвиг {shift}");
        }
    }
}
