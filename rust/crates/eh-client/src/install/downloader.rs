//! Скачивание файлов пакета (перенос PackageDownloader.cs): поток в «имя.part» без
//! загрузки в память, докачка с последнего байта (Range), повторы при сбоях сети,
//! сверка размера. Уже скачанный целиком файл повторно не качается.

use crate::lang::t;
use crate::tf;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::cancel::CancelFlag;
use futures_util::StreamExt;
use tokio::io::AsyncWriteExt;

use crate::model::PackageFileInfo;

#[derive(Debug, Clone, PartialEq)]
pub struct DownloadProgress {
    pub file_index: usize,
    pub file_count: usize,
    pub file_name: String,
    pub file_bytes: i64,
    pub file_size: i64,
    pub total_bytes: i64,
    pub total_size: i64,
    pub bytes_per_second: f64,
}

#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    /// Окончательная ошибка: повтор не поможет, текст — для пользователя.
    #[error("{0}")]
    Fatal(String),
    #[error("{}", crate::lang::t("Отменено.", "Cancelled."))]
    Cancelled,
    /// Временная (сеть, 5xx): повторяется автоматически.
    #[error("{0}")]
    Transient(String),
}

/// Имя файла без путей и запрещённых символов Windows.
pub fn safe_name(name: &str) -> String {
    let last = name.replace('\\', "/").rsplit('/').next().unwrap_or("").trim().to_string();
    let clean: String =
        last.chars().map(|c| if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '/' | '\\') { '_' } else { c }).collect();
    match clean.as_str() {
        "" | "." | ".." => "file".into(),
        _ => clean,
    }
}

/// Скорость по последним трём секундам: честнее средней при обрывах.
struct SpeedMeter {
    window: VecDeque<(Instant, u64)>,
    bytes: u64,
}

impl SpeedMeter {
    fn new() -> Self {
        SpeedMeter { window: VecDeque::new(), bytes: 0 }
    }
    fn add(&mut self, n: u64) {
        let now = Instant::now();
        self.window.push_back((now, n));
        self.bytes += n;
        while let Some((t, b)) = self.window.front() {
            if now.duration_since(*t) > Duration::from_secs(3) {
                self.bytes -= b;
                self.window.pop_front();
            } else {
                break;
            }
        }
    }
    fn per_second(&self) -> f64 {
        if self.window.len() < 2 {
            return 0.0;
        }
        let secs = self.window.front().map(|(t, _)| t.elapsed().as_secs_f64()).unwrap_or(0.0);
        if secs > 0.05 {
            self.bytes as f64 / secs
        } else {
            0.0
        }
    }
}

/// Свободное место: нужно столько плюс 200 МБ запаса. Ошибка определения места не мешает.
pub fn require_space(folder: &Path, bytes: i64, purpose: &str) -> Result<(), DownloadError> {
    if bytes <= 0 {
        return Ok(());
    }
    if let Some(free) = crate::platform::disk::free_space(folder) {
        let reserve: i64 = 200 * 1024 * 1024;
        if (free as i64) < bytes + reserve {
            let root = folder.components().next().map(|c| c.as_os_str().to_string_lossy().into_owned()).unwrap_or_default();
            return Err(DownloadError::Fatal(tf!(
                "Недостаточно места на диске {} для {purpose}: нужно {}, свободно {}.",
                "Not enough space on drive {} for {purpose}: {} needed, {} free.",
                root.trim_end_matches('\\'),
                crate::format::file_size(bytes + reserve),
                crate::format::file_size(free as i64)
            )));
        }
    }
    Ok(())
}

pub struct Downloader {
    http: reqwest::Client,
    authorize: std::sync::Arc<dyn Fn(reqwest::RequestBuilder) -> reqwest::RequestBuilder + Send + Sync>,
    pub max_attempts: u32,
    pub retry_base: Duration,
}

fn existing_bytes(target: &Path, size: i64) -> i64 {
    if std::fs::metadata(target).map(|m| m.len() as i64 == size).unwrap_or(false) {
        return size;
    }
    std::fs::metadata(part_of(target)).map(|m| m.len() as i64).unwrap_or(0)
}

fn part_of(target: &Path) -> PathBuf {
    PathBuf::from(format!("{}.part", target.display()))
}

impl Downloader {
    pub fn new(http: reqwest::Client, authorize: std::sync::Arc<dyn Fn(reqwest::RequestBuilder) -> reqwest::RequestBuilder + Send + Sync>) -> Downloader {
        Downloader { http, authorize, max_attempts: 6, retry_base: Duration::from_secs(1) }
    }

    /// Та же авторизация для других запросов к серверу (скачивание файла карточки).
    pub fn authorize(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        (self.authorize)(request)
    }

    pub async fn download_all(
        &self,
        files: &[PackageFileInfo],
        folder: &Path,
        progress: &(dyn Fn(DownloadProgress) + Send + Sync),
        cancel: &CancelFlag,
    ) -> Result<Vec<PathBuf>, DownloadError> {
        std::fs::create_dir_all(folder).map_err(|e| DownloadError::Fatal(tf!("Ошибка диска: {e}", "Disk error: {e}")))?;
        let total: i64 = files.iter().map(|f| f.size_bytes).sum();
        let remaining: i64 = files.iter().map(|f| (f.size_bytes - existing_bytes(&folder.join(safe_name(&f.name)), f.size_bytes)).max(0)).sum();
        require_space(folder, remaining, t("скачивания", "the download"))?;
        let mut paths = vec![];
        let mut done_before = 0;
        for (i, f) in files.iter().enumerate() {
            let target = folder.join(safe_name(&f.name));
            self.download_one(f, &target, i, files.len(), done_before, total, progress, cancel).await?;
            done_before += f.size_bytes;
            paths.push(target);
        }
        Ok(paths)
    }

    #[allow(clippy::too_many_arguments)]
    async fn download_one(
        &self,
        file: &PackageFileInfo,
        target: &Path,
        index: usize,
        count: usize,
        done_before: i64,
        total: i64,
        progress: &(dyn Fn(DownloadProgress) + Send + Sync),
        cancel: &CancelFlag,
    ) -> Result<(), DownloadError> {
        let report = |have: i64, speed: f64| {
            progress(DownloadProgress {
                file_index: index,
                file_count: count,
                file_name: file.name.clone(),
                file_bytes: have,
                file_size: file.size_bytes,
                total_bytes: done_before + have,
                total_size: total,
                bytes_per_second: speed,
            })
        };
        if std::fs::metadata(target).map(|m| m.len() as i64 == file.size_bytes).unwrap_or(false) {
            report(file.size_bytes, 0.0);
            return Ok(());
        }
        let _ = std::fs::remove_file(target); // другого размера: старый или чужой файл
        let part = part_of(target);
        let mut speed = SpeedMeter::new();
        let mut attempt = 1;
        loop {
            if cancel.is_cancelled() {
                return Err(DownloadError::Cancelled);
            }
            let mut have = std::fs::metadata(&part).map(|m| m.len() as i64).unwrap_or(0);
            if have > file.size_bytes {
                let _ = std::fs::remove_file(&part);
                have = 0;
            }
            let result = async {
                if have < file.size_bytes || file.size_bytes == 0 {
                    self.transfer(file, &part, have, &mut speed, &report, cancel).await?;
                }
                let length = std::fs::metadata(&part).map(|m| m.len() as i64).unwrap_or(0);
                if length != file.size_bytes {
                    if length < file.size_bytes {
                        return Err(DownloadError::Transient(
                            t("соединение оборвалось до конца файла", "the connection dropped before the end of the file").into(),
                        ));
                    }
                    let _ = std::fs::remove_file(&part);
                    return Err(DownloadError::Fatal(tf!(
                        "Файл «{}» повреждён: получено {length} байт вместо {}.",
                        "The file “{}” is damaged: {length} bytes received instead of {}.",
                        file.name,
                        file.size_bytes
                    )));
                }
                std::fs::rename(&part, target).map_err(|e| DownloadError::Fatal(tf!("Ошибка диска: {e}", "Disk error: {e}")))?;
                Ok(())
            }
            .await;
            match result {
                Ok(()) => return Ok(()),
                Err(DownloadError::Transient(_)) if attempt < self.max_attempts && !cancel.is_cancelled() => {
                    // Сеть моргнула: ждём и докачиваем с того же места. Разброс до +25%, чтобы
                    // клиенты после общего сбоя сервера не возвращались все в одну секунду
                    let base = self.retry_base * (1u32 << (attempt - 1).min(5));
                    let delay = base + base.mul_f64(rand::random::<f64>() * 0.25);
                    let until = Instant::now() + delay;
                    while Instant::now() < until {
                        if cancel.is_cancelled() {
                            return Err(DownloadError::Cancelled);
                        }
                        tokio::time::sleep(Duration::from_millis(50).min(delay)).await;
                    }
                    attempt += 1;
                }
                Err(DownloadError::Transient(_)) if !cancel.is_cancelled() => {
                    return Err(DownloadError::Fatal(tf!(
                        "Не удалось скачать «{}»: сеть недоступна. Повторите позже, скачанное сохранится.",
                        "Could not download “{}”: the network is unavailable. Try again later, what was downloaded will be kept.",
                        file.name
                    )));
                }
                Err(DownloadError::Transient(_)) => return Err(DownloadError::Cancelled),
                Err(e) => return Err(e),
            }
        }
    }

    async fn transfer(
        &self,
        file: &PackageFileInfo,
        part: &Path,
        mut have: i64,
        speed: &mut SpeedMeter,
        report: &(dyn Fn(i64, f64) + Sync),
        cancel: &CancelFlag,
    ) -> Result<(), DownloadError> {
        let mut request = (self.authorize)(self.http.get(&file.url));
        if have > 0 {
            request = request.header(reqwest::header::RANGE, format!("bytes={have}-"));
        }
        let response = request.send().await.map_err(|e| DownloadError::Transient(e.to_string()))?;
        let status = response.status().as_u16();
        match status {
            401 => return Err(DownloadError::Fatal(t("Войдите в аккаунт, чтобы скачать программу.", "Sign in to download the program.").into())),
            404 => {
                return Err(DownloadError::Fatal(tf!(
                    "Файл «{}» не найден на сервере. Возможно, карточку обновили: откройте её заново.",
                    "The file “{}” was not found on the server. The card may have been updated: open it again.",
                    file.name
                )))
            }
            416 => {
                // Сервер считает, что файл короче: начинаем заново
                let _ = std::fs::remove_file(part);
                return Err(DownloadError::Transient(t("сервер не принял докачку", "the server did not accept resuming the download").into()));
            }
            408 | 429 => return Err(DownloadError::Transient(tf!("сервер ответил {status}", "the server responded {status}"))),
            s if s >= 500 => return Err(DownloadError::Transient(tf!("сервер ответил {s}", "the server responded {s}"))),
            s if !(200..300).contains(&s) => {
                return Err(DownloadError::Fatal(tf!("Сервер отказал в скачивании «{}» ({s}).", "The server refused to download “{}” ({s}).", file.name)))
            }
            _ => {}
        }
        // Сервер проигнорировал Range и прислал файл целиком: пишем с нуля
        let append = have > 0 && status == 206;
        if !append {
            have = 0;
        }
        let mut out = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .append(append)
            .truncate(!append)
            .open(part)
            .await
            .map_err(|e| DownloadError::Fatal(tf!("Ошибка диска: {e}", "Disk error: {e}")))?;
        let mut stream = response.bytes_stream();
        let mut last = Instant::now();
        let result = async {
            while let Some(chunk) = stream.next().await {
                if cancel.is_cancelled() {
                    return Err(DownloadError::Cancelled);
                }
                let chunk = chunk.map_err(|e| DownloadError::Transient(e.to_string()))?;
                out.write_all(&chunk).await.map_err(|e| {
                    if crate::platform::disk::is_disk_full(&e) {
                        DownloadError::Fatal(t("На диске закончилось место во время скачивания.", "The disk ran out of space during the download.").into())
                    } else {
                        DownloadError::Transient(e.to_string())
                    }
                })?;
                have += chunk.len() as i64;
                speed.add(chunk.len() as u64);
                if last.elapsed() >= Duration::from_millis(200) {
                    last = Instant::now();
                    report(have, speed.per_second());
                }
            }
            Ok(())
        }
        .await;
        // Полученное обязательно доходит до диска и при обрыве: иначе докачка начиналась бы с нуля
        let flushed = out.flush().await;
        drop(out);
        result?;
        flushed.map_err(|e| DownloadError::Transient(e.to_string()))?;
        report(have, speed.per_second());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(safe_name("a\\b/c:d.rar"), "c_d.rar");
        assert_eq!(safe_name(".."), "file");
        assert_eq!(safe_name("Adobe After Effects 2020.exe"), "Adobe After Effects 2020.exe");
    }
}
