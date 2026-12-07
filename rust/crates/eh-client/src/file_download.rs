//! Обычное скачивание файла ресурса (скрипт, плагин) в папку загрузок (перенос
//! DownloadService.cs). Скачанный файл — ещё не установленный ресурс. Контрольная сумма
//! «sha256:hex» (также sha1, md5) проверяется, несовпавший файл удаляется.

use crate::lang::t;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::StreamExt;
use sha2::Digest;
use tokio::io::AsyncWriteExt;

use crate::cancel::CancelFlag;
use crate::model::Resource;
use crate::tf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChecksumStatus {
    NotProvided,
    Verified,
    Mismatch,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FileDownloadResult {
    pub file_path: PathBuf,
    pub checksum: ChecksumStatus,
    pub was_skipped: bool,
}

pub fn default_folder() -> PathBuf {
    let profile = std::env::var("USERPROFILE").map(PathBuf::from).unwrap_or_else(|_| std::env::temp_dir());
    profile.join("Downloads").join("EditorHelper")
}

/// Только последняя часть имени: «..\..\x» и «C:\x» не выведут запись за пределы папки.
pub fn safe_file_name(name: &str) -> Result<String, String> {
    let last = name.replace('/', "\\").trim().rsplit('\\').next().unwrap_or("").to_string();
    let clean: String = last.chars().map(|c| if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') { '_' } else { c }).collect();
    let clean = clean.trim().trim_end_matches('.').to_string();
    if clean.is_empty() || clean == "." || clean == ".." {
        return Err(t("Сервер вернул недопустимое имя файла для этого ресурса.", "The server returned an invalid file name for this resource.").into());
    }
    Ok(clean)
}

pub fn verify_checksum(path: &Path, expected: Option<&str>) -> Result<ChecksumStatus, String> {
    let Some(expected) = expected.map(str::trim).filter(|e| !e.is_empty()) else { return Ok(ChecksumStatus::NotProvided) };
    let (algorithm, value) = match expected.find(':') {
        Some(i) if i > 0 => (expected[..i].to_lowercase(), &expected[i + 1..]),
        _ => ("sha256".to_string(), expected),
    };
    let value = value.replace(' ', "").to_lowercase();
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    let actual = match algorithm.as_str() {
        "sha256" => hex::encode(sha2::Sha256::digest(&data)),
        "sha1" => hex::encode(sha1::Sha1::digest(&data)),
        "md5" => hex::encode(md5::Md5::digest(&data)),
        other => {
            return Err(tf!(
                "Алгоритм контрольной суммы «{other}» не поддерживается. Подходят sha256, sha1 и md5.",
                "Checksum algorithm “{other}” is not supported. Use sha256, sha1 or md5."
            ))
        }
    };
    Ok(if actual == value { ChecksumStatus::Verified } else { ChecksumStatus::Mismatch })
}

pub async fn download(
    resource: &Resource,
    folder: &Path,
    overwrite: bool,
    progress: &(dyn Fn(i64, i64) + Sync),
    authorize: &(dyn Fn(reqwest::RequestBuilder) -> reqwest::RequestBuilder + Sync),
    cancel: &CancelFlag,
) -> Result<FileDownloadResult, String> {
    let url = resource
        .download_url
        .clone()
        .filter(|u| !u.trim().is_empty())
        .ok_or_else(|| tf!("У «{}» не задан источник скачивания.", "“{}” has no download source configured.", resource.title))?;
    let name = safe_file_name(resource.file_name.as_deref().filter(|n| !n.trim().is_empty()).unwrap_or(&format!("{}.zip", resource.slug)))?;
    std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    let destination = folder.join(&name);
    if destination.exists() && !overwrite {
        let existing = verify_checksum(&destination, resource.checksum.as_deref())?;
        if existing != ChecksumStatus::Mismatch {
            return Ok(FileDownloadResult { file_path: destination, checksum: existing, was_skipped: true });
        }
    }
    let is_local = !url.to_lowercase().starts_with("http");
    if !is_local && !crate::session::is_secure_url(&url) {
        return Err(t(
            "Ссылка на скачивание не HTTPS, поэтому она не открыта. Попросите у автора защищённую ссылку.",
            "The download link is not HTTPS, so it was not opened. Ask the publisher for a secure link.",
        )
        .into());
    }
    if is_local {
        let source = crate::paths::root().join(&url);
        if !source.is_file() {
            return Err(tf!(
                "Файл источника не найден:\n{}\n\nПроверьте, что папка Data лежит рядом с EditorHelper.exe.",
                "Source file not found:\n{}\n\nMake sure the Data folder is next to EditorHelper.exe.",
                source.display()
            ));
        }
        progress(0, 0);
        std::fs::copy(&source, &destination).map_err(|e| e.to_string())?;
    } else {
        let http = reqwest::Client::builder().timeout(Duration::from_secs(600)).build().map_err(|e| e.to_string())?;
        let mut attempt = 1;
        loop {
            match http_download(&http, &url, &destination, resource.file_size, progress, authorize, cancel).await {
                Ok(()) => break,
                Err(e) if cancel.is_cancelled() => {
                    let _ = std::fs::remove_file(&destination);
                    return Err(e);
                }
                Err(_) if attempt < 3 => {
                    tokio::time::sleep(Duration::from_secs(attempt)).await;
                    attempt += 1;
                }
                Err(e) => return Err(e),
            }
        }
    }
    let status = verify_checksum(&destination, resource.checksum.as_deref())?;
    if status == ChecksumStatus::Mismatch {
        let _ = std::fs::remove_file(&destination);
        return Err(t(
            "Скачанный файл не совпал с контрольной суммой и удалён. Возможно, источник изменился или файл повреждён.",
            "The downloaded file does not match the expected checksum and was removed. The source may have changed or the file is corrupted.",
        )
        .into());
    }
    Ok(FileDownloadResult { file_path: destination, checksum: status, was_skipped: false })
}

async fn http_download(
    http: &reqwest::Client,
    url: &str,
    destination: &Path,
    expected: i64,
    progress: &(dyn Fn(i64, i64) + Sync),
    authorize: &(dyn Fn(reqwest::RequestBuilder) -> reqwest::RequestBuilder + Sync),
    cancel: &CancelFlag,
) -> Result<(), String> {
    // Токен добавляется только для своего сервера (SessionService::authorize сверяет адрес)
    let response = authorize(http.get(url)).send().await.map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status().as_u16()));
    }
    let total = response.content_length().map(|l| l as i64).unwrap_or(expected);
    let mut file = tokio::fs::File::create(destination).await.map_err(|e| e.to_string())?;
    let mut received: i64 = 0;
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        if cancel.is_cancelled() {
            return Err(t("Скачивание отменено", "Download cancelled").into());
        }
        let chunk = chunk.map_err(|e| e.to_string())?;
        file.write_all(&chunk).await.map_err(|e| e.to_string())?;
        received += chunk.len() as i64;
        if total > 0 {
            progress(received, total);
        }
    }
    file.flush().await.map_err(|e| e.to_string())?;
    if total > 0 && received != total {
        let _ = std::fs::remove_file(destination);
        return Err(tf!("Скачивание оборвалось: получено {received} из {total} байт.", "The download stopped early: received {received} of {total} bytes."));
    }
    Ok(())
}
