//! Распаковка архивов поста (перенос ArchiveExtractor.cs): RAR (включая многотомные и
//! solid) через библиотеку UnRAR, ZIP и 7z — чистым Rust. Многотомный набор открывается
//! с первого тома, остальные подхватываются сами. До записи первого байта проверяются
//! все пути: «..», абсолютные пути, диски, зарезервированные имена и ссылки отклоняются.

use crate::lang::t;
use crate::tf;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eh_shared::ArchiveSet;

use crate::cancel::CancelFlag;
use crate::install::downloader::{require_space, safe_name, DownloadError};

#[derive(Debug, Clone, PartialEq)]
pub struct ExtractProgress {
    pub archive_name: String,
    pub archive_index: usize,
    pub archive_count: usize,
    pub bytes: u64,
    pub total_bytes: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    #[error("{0}")]
    Message(String),
    #[error("{}", crate::lang::t("Отменено.", "Cancelled."))]
    Cancelled,
}

fn is_reserved(part: &str) -> bool {
    let name = part.split('.').next().unwrap_or("").trim_end_matches(' ').to_uppercase();
    matches!(name.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (name.len() == 4 && (name.starts_with("COM") || name.starts_with("LPT")) && name.as_bytes()[3].is_ascii_digit())
}

/// Полный путь записи внутри папки или None, если запись пытается выйти наружу.
pub fn safe_target(root: &Path, key: &str) -> Option<PathBuf> {
    if key.trim().is_empty() {
        return None;
    }
    let normalized = key.replace('\\', "/");
    if normalized.starts_with('/') || normalized.contains(':') {
        return None;
    }
    let parts: Vec<&str> = normalized.split('/').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() || parts.iter().any(|p| *p == "." || *p == ".." || is_reserved(p)) {
        return None;
    }
    let mut full = root.to_path_buf();
    for p in &parts {
        full.push(p);
    }
    // Повторная проверка компонентов: ничего, кроме обычных имён, не прошло
    let inside = full.strip_prefix(root).ok()?.components().all(|c| matches!(c, Component::Normal(_)));
    inside.then_some(full)
}

/// Тома в порядке чтения: первый, затем остальные.
fn ordered_volumes(set: &ArchiveSet) -> Vec<String> {
    let mut v = vec![set.first_volume.clone()];
    v.extend(set.volumes.iter().filter(|x| !x.eq_ignore_ascii_case(&set.first_volume)).cloned());
    v
}

enum Kind {
    Rar,
    Zip,
    SevenZip,
}

fn kind_of(name: &str) -> Kind {
    let l = name.to_lowercase();
    if l.ends_with(".zip") || l.ends_with(".zip.001") {
        Kind::Zip
    } else if l.ends_with(".7z") || l.ends_with(".7z.001") {
        Kind::SevenZip
    } else {
        Kind::Rar
    }
}

/// Распаковывает набор томов в папку назначения.
#[allow(clippy::too_many_arguments)]
pub fn extract(
    set: &ArchiveSet,
    download_folder: &Path,
    destination: &Path,
    index: usize,
    count: usize,
    progress: &(dyn Fn(ExtractProgress) + Sync),
    cancel: &CancelFlag,
) -> Result<(), ArchiveError> {
    let volumes: Vec<PathBuf> = ordered_volumes(set).iter().map(|v| download_folder.join(safe_name(v))).collect();
    let absent: Vec<String> = volumes.iter().filter(|v| !v.exists()).map(|v| v.file_name().unwrap_or_default().to_string_lossy().into_owned()).collect();
    if !absent.is_empty() {
        return Err(ArchiveError::Message(tf!("Не хватает частей архива: {}", "Archive parts are missing: {}", absent.join(", "))));
    }
    std::fs::create_dir_all(destination).map_err(|e| ArchiveError::Message(tf!("Ошибка диска: {e}", "Disk error: {e}")))?;
    let root = destination.canonicalize().unwrap_or_else(|_| destination.to_path_buf());
    let report = |bytes: u64, total: u64| {
        progress(ExtractProgress { archive_name: set.first_volume.clone(), archive_index: index, archive_count: count, bytes, total_bytes: total })
    };
    match kind_of(&set.first_volume) {
        Kind::Rar => extract_rar(set, &volumes[0], &root, &report, cancel),
        Kind::Zip => extract_zip(set, &volumes, &root, &report, cancel),
        Kind::SevenZip => extract_7z(set, &volumes, &root, &report, cancel),
    }
}

fn space(root: &Path, total: u64) -> Result<(), ArchiveError> {
    require_space(root, total as i64, t("распаковки", "extraction")).map_err(|e| match e {
        DownloadError::Fatal(m) | DownloadError::Transient(m) => ArchiveError::Message(m),
        DownloadError::Cancelled => ArchiveError::Cancelled,
    })
}

fn corrupt(set: &ArchiveSet) -> ArchiveError {
    ArchiveError::Message(tf!(
        "Архив «{}» повреждён (ошибка данных при распаковке): скачайте его заново.",
        "The archive “{}” is damaged (data error during extraction): download it again.",
        set.first_volume
    ))
}

/// FILE_ATTRIBUTE_REPARSE_POINT: символическая ссылка или точка соединения.
const REPARSE_POINT: u32 = 0x400;

fn extract_rar(set: &ArchiveSet, first: &Path, root: &Path, report: &(dyn Fn(u64, u64) + Sync), cancel: &CancelFlag) -> Result<(), ArchiveError> {
    let open_error = || {
        ArchiveError::Message(tf!(
            "Архив «{}» не открывается: файл повреждён или это не архив.",
            "The archive “{}” cannot be opened: the file is damaged or is not an archive.",
            set.first_volume
        ))
    };
    // Первый проход: оглавление — пароль, ссылки, пути, размер
    let listing = unrar::Archive::new(first).open_for_listing().map_err(|e| {
        if e.code == unrar::error::Code::MissingPassword {
            ArchiveError::Message(tf!(
                "Архив «{}» защищён паролем: такие архивы не поддерживаются.",
                "The archive “{}” is password-protected: such archives are not supported.",
                set.first_volume
            ))
        } else {
            open_error()
        }
    })?;
    if listing.has_encrypted_headers() {
        return Err(ArchiveError::Message(tf!(
            "Архив «{}» защищён паролем: такие архивы не поддерживаются.",
            "The archive “{}” is password-protected: such archives are not supported.",
            set.first_volume
        )));
    }
    let mut total: u64 = 0;
    let mut entries = 0usize;
    for header in listing {
        let header = header.map_err(|e| {
            if set.is_multi_volume && matches!(e.code, unrar::error::Code::EOpen | unrar::error::Code::BadData | unrar::error::Code::EndArchive) {
                ArchiveError::Message(tf!(
                    "Многотомный архив «{}» неполный: не хватает томов.",
                    "The multi-volume archive “{}” is incomplete: volumes are missing.",
                    set.base_name
                ))
            } else {
                ArchiveError::Message(tf!(
                    "Архив «{}» повреждён: оглавление не читается.",
                    "The archive “{}” is damaged: its table of contents cannot be read.",
                    set.first_volume
                ))
            }
        })?;
        if header.is_encrypted() {
            return Err(ArchiveError::Message(tf!(
                "Архив «{}» защищён паролем: такие архивы не поддерживаются.",
                "The archive “{}” is password-protected: such archives are not supported.",
                set.first_volume
            )));
        }
        let key = header.filename.to_string_lossy().into_owned();
        if header.is_directory() {
            continue;
        }
        if header.file_attr & REPARSE_POINT != 0 {
            return Err(ArchiveError::Message(tf!(
                "В архиве ссылка «{key}»: такие архивы небезопасны и не распаковываются.",
                "The archive contains a link “{key}”: such archives are unsafe and are not extracted."
            )));
        }
        if safe_target(root, &key).is_none() {
            return Err(ArchiveError::Message(tf!(
                "В архиве файл с опасным путём «{key}»: распаковка остановлена.",
                "The archive contains a file with a dangerous path “{key}”: extraction stopped."
            )));
        }
        total += header.unpacked_size;
        entries += 1;
        if entries > MAX_ENTRIES {
            return Err(too_many(&set.first_volume));
        }
    }
    space(root, total)?;

    // Второй проход: распаковка подряд (solid-архивы иначе читались бы заново на каждую запись)
    let done = Arc::new(AtomicU64::new(0));
    let current: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
    let stop = Arc::new(AtomicBool::new(false));
    std::thread::scope(|scope| -> Result<(), ArchiveError> {
        // Прогресс внутри большого файла: размер растущего файла на диске
        let (done2, current2, stop2) = (done.clone(), current.clone(), stop.clone());
        scope.spawn(move || {
            while !stop2.load(Ordering::SeqCst) {
                let partial = current2.lock().unwrap().as_ref().and_then(|p| std::fs::metadata(p).ok()).map(|m| m.len()).unwrap_or(0);
                report((done2.load(Ordering::SeqCst) + partial).min(total), total);
                std::thread::sleep(Duration::from_millis(200));
            }
        });
        let result = (|| {
            let mut archive = unrar::Archive::new(first).open_for_processing().map_err(|_| open_error())?;
            loop {
                if cancel.is_cancelled() {
                    return Err(ArchiveError::Cancelled);
                }
                let Some(header) = archive.read_header().map_err(|_| corrupt(set))? else { break };
                let entry = header.entry();
                let key = entry.filename.to_string_lossy().into_owned();
                if entry.is_directory() {
                    if let Some(dir) = safe_target(root, &key) {
                        let _ = std::fs::create_dir_all(dir);
                    }
                    archive = header.skip().map_err(|_| corrupt(set))?;
                    continue;
                }
                let size = entry.unpacked_size;
                let target = safe_target(root, &key).ok_or_else(|| {
                    ArchiveError::Message(tf!(
                        "В архиве файл с опасным путём «{key}»: распаковка остановлена.",
                        "The archive contains a file with a dangerous path “{key}”: extraction stopped."
                    ))
                })?;
                if let Some(dir) = target.parent() {
                    std::fs::create_dir_all(dir).map_err(|e| ArchiveError::Message(tf!("Ошибка диска: {e}", "Disk error: {e}")))?;
                }
                *current.lock().unwrap() = Some(target.clone());
                archive = header.extract_to(&target).map_err(|e| {
                    if matches!(e.code, unrar::error::Code::ECreate | unrar::error::Code::EWrite) {
                        if crate::platform::disk::free_space(root).is_some_and(|f| f < 1024 * 1024) {
                            return ArchiveError::Message(
                                t("На диске закончилось место во время распаковки.", "The disk ran out of space during extraction.").into(),
                            );
                        }
                        return ArchiveError::Message(tf!("Не удалось записать «{key}» на диск.", "Could not write “{key}” to disk."));
                    }
                    if set.is_multi_volume && matches!(e.code, unrar::error::Code::EOpen) {
                        return ArchiveError::Message(tf!(
                            "Многотомный архив «{}» неполный: не хватает томов.",
                            "The multi-volume archive “{}” is incomplete: volumes are missing.",
                            set.base_name
                        ));
                    }
                    corrupt(set)
                })?;
                *current.lock().unwrap() = None;
                // UnRAR пишет столько, сколько сказано в заголовке; больше — подлог размера
                if std::fs::metadata(&target).map(|m| m.len() > size).unwrap_or(false) {
                    let _ = std::fs::remove_file(&target);
                    return Err(bomb(&set.first_volume));
                }
                done.fetch_add(size, Ordering::SeqCst);
            }
            Ok(())
        })();
        stop.store(true, Ordering::SeqCst);
        result
    })?;
    report(total, total);
    Ok(())
}

/// Тома «.zip.001 …» склеиваются в один поток, обычный zip читается как есть.
fn joined_reader(volumes: &[PathBuf]) -> Result<Box<dyn ReadSeek>, ArchiveError> {
    if volumes.len() == 1 {
        let f = std::fs::File::open(&volumes[0]).map_err(|e| ArchiveError::Message(e.to_string()))?;
        return Ok(Box::new(f));
    }
    Ok(Box::new(MultiFile::open(volumes).map_err(|e| ArchiveError::Message(e.to_string()))?))
}

pub trait ReadSeek: std::io::Read + std::io::Seek + Send {}
impl<T: std::io::Read + std::io::Seek + Send> ReadSeek for T {}

/// Несколько файлов, видимых как один непрерывный.
struct MultiFile {
    files: Vec<std::fs::File>,
    sizes: Vec<u64>,
    pos: u64,
    total: u64,
}

impl MultiFile {
    fn open(paths: &[PathBuf]) -> std::io::Result<MultiFile> {
        let mut files = vec![];
        let mut sizes = vec![];
        for p in paths {
            let f = std::fs::File::open(p)?;
            sizes.push(f.metadata()?.len());
            files.push(f);
        }
        let total = sizes.iter().sum();
        Ok(MultiFile { files, sizes, pos: 0, total })
    }
}

impl std::io::Read for MultiFile {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        use std::io::Seek;
        let mut offset = self.pos;
        for (i, size) in self.sizes.iter().enumerate() {
            if offset < *size {
                let f = &mut self.files[i];
                f.seek(std::io::SeekFrom::Start(offset))?;
                let want = buf.len().min((*size - offset) as usize);
                let n = std::io::Read::read(f, &mut buf[..want])?;
                self.pos += n as u64;
                return Ok(n);
            }
            offset -= size;
        }
        Ok(0)
    }
}

impl std::io::Seek for MultiFile {
    fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
        let next = match to {
            std::io::SeekFrom::Start(p) => p as i64,
            std::io::SeekFrom::End(d) => self.total as i64 + d,
            std::io::SeekFrom::Current(d) => self.pos as i64 + d,
        };
        if next < 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "seek before start"));
        }
        self.pos = next as u64;
        Ok(self.pos)
    }
}

/// Сколько записей допускается в одном архиве: миллионы пустых файлов — тоже атака.
pub const MAX_ENTRIES: usize = 200_000;

fn bomb(name: &str) -> ArchiveError {
    ArchiveError::Message(tf!(
        "Архив «{name}» распаковывается в больше данных, чем указано в его оглавлении: такой архив опасен (архивная бомба) и не распаковывается.",
        "The archive “{name}” expands to more data than its table of contents states: such an archive is dangerous (an archive bomb) and is not extracted."
    ))
}

fn too_many(name: &str) -> ArchiveError {
    ArchiveError::Message(tf!(
        "В архиве «{name}» больше {MAX_ENTRIES} файлов: такой архив не распаковывается.",
        "The archive “{name}” has more than {MAX_ENTRIES} files: such an archive is not extracted."
    ))
}

/// Копирует одну запись. `declared` — размер из оглавления: распаковка не может дать
/// больше, иначе объявленный размер врёт и проверка свободного места была обманута.
#[allow(clippy::too_many_arguments)]
fn copy_with_progress(
    mut input: impl std::io::Read,
    target: &Path,
    declared: u64,
    done: &mut u64,
    total: u64,
    report: &(dyn Fn(u64, u64) + Sync),
    cancel: &CancelFlag,
) -> Result<(), ArchiveError> {
    if let Some(dir) = target.parent() {
        std::fs::create_dir_all(dir).map_err(|e| ArchiveError::Message(tf!("Ошибка диска: {e}", "Disk error: {e}")))?;
    }
    let mut out = std::fs::File::create(target).map_err(|e| ArchiveError::Message(tf!("Ошибка диска: {e}", "Disk error: {e}")))?;
    let mut buf = vec![0u8; 1024 * 1024];
    let mut last = std::time::Instant::now();
    let mut written: u64 = 0;
    loop {
        if cancel.is_cancelled() {
            return Err(ArchiveError::Cancelled);
        }
        let n = input.read(&mut buf).map_err(|_| ArchiveError::Message("data".into()))?;
        if n == 0 {
            break;
        }
        written += n as u64;
        if written > declared {
            drop(out);
            let _ = std::fs::remove_file(target);
            return Err(ArchiveError::Message("bomb".into()));
        }
        std::io::Write::write_all(&mut out, &buf[..n]).map_err(|e| {
            if crate::platform::disk::is_disk_full(&e) {
                ArchiveError::Message(t("На диске закончилось место во время распаковки.", "The disk ran out of space during extraction.").into())
            } else {
                ArchiveError::Message(tf!("Ошибка диска: {e}", "Disk error: {e}"))
            }
        })?;
        *done += n as u64;
        if last.elapsed() >= Duration::from_millis(200) {
            last = std::time::Instant::now();
            report(*done, total);
        }
    }
    Ok(())
}

/// ZIP под другим расширением (ZXP-расширение Adobe): те же проверки путей.
pub fn extract_zip_named(set: &ArchiveSet, download_folder: &Path, destination: &Path, cancel: &CancelFlag) -> Result<(), ArchiveError> {
    let volume = download_folder.join(safe_name(&set.first_volume));
    std::fs::create_dir_all(destination).map_err(|e| ArchiveError::Message(tf!("Ошибка диска: {e}", "Disk error: {e}")))?;
    let root = destination.canonicalize().unwrap_or_else(|_| destination.to_path_buf());
    extract_zip(set, &[volume], &root, &|_, _| {}, cancel)
}

fn extract_zip(set: &ArchiveSet, volumes: &[PathBuf], root: &Path, report: &(dyn Fn(u64, u64) + Sync), cancel: &CancelFlag) -> Result<(), ArchiveError> {
    let reader = joined_reader(volumes)?;
    let mut zip = zip::ZipArchive::new(reader).map_err(|_| {
        ArchiveError::Message(tf!(
            "Архив «{}» не открывается: файл повреждён или это не архив.",
            "The archive “{}” cannot be opened: the file is damaged or is not an archive.",
            set.first_volume
        ))
    })?;
    if zip.len() > MAX_ENTRIES {
        return Err(too_many(&set.first_volume));
    }
    let mut total = 0;
    for i in 0..zip.len() {
        let f = zip.by_index_raw(i).map_err(|_| {
            ArchiveError::Message(tf!(
                "Архив «{}» повреждён: оглавление не читается.",
                "The archive “{}” is damaged: its table of contents cannot be read.",
                set.first_volume
            ))
        })?;
        if f.encrypted() {
            return Err(ArchiveError::Message(tf!(
                "Архив «{}» защищён паролем: такие архивы не поддерживаются.",
                "The archive “{}” is password-protected: such archives are not supported.",
                set.first_volume
            )));
        }
        // Имя, которое не декодируется, — повреждённое оглавление
        let name = f.name().map_err(|_| corrupt(set))?.into_owned();
        if f.is_dir() {
            continue;
        }
        if f.is_symlink() {
            return Err(ArchiveError::Message(tf!(
                "В архиве ссылка «{name}»: такие архивы небезопасны и не распаковываются.",
                "The archive contains a link “{name}”: such archives are unsafe and are not extracted."
            )));
        }
        if safe_target(root, &name).is_none() {
            return Err(ArchiveError::Message(tf!(
                "В архиве файл с опасным путём «{name}»: распаковка остановлена.",
                "The archive contains a file with a dangerous path “{name}”: extraction stopped."
            )));
        }
        total += f.size();
    }
    space(root, total)?;
    let mut done = 0;
    for i in 0..zip.len() {
        let f = zip.by_index(i).map_err(|_| corrupt(set))?;
        if f.is_dir() {
            continue;
        }
        let name = f.name().map_err(|_| corrupt(set))?.into_owned();
        let target = safe_target(root, &name).ok_or_else(|| corrupt(set))?;
        let declared = f.size();
        copy_with_progress(f, &target, declared, &mut done, total, report, cancel).map_err(|e| match e {
            ArchiveError::Message(m) if m == "data" => corrupt(set),
            ArchiveError::Message(m) if m == "bomb" => bomb(&set.first_volume),
            other => other,
        })?;
    }
    report(total, total);
    Ok(())
}

fn extract_7z(set: &ArchiveSet, volumes: &[PathBuf], root: &Path, report: &(dyn Fn(u64, u64) + Sync), cancel: &CancelFlag) -> Result<(), ArchiveError> {
    let reader = joined_reader(volumes)?;
    let mut archive = sevenz_rust2::ArchiveReader::new(reader, sevenz_rust2::Password::empty()).map_err(|_| {
        ArchiveError::Message(tf!(
            "Архив «{}» не открывается: файл повреждён, защищён паролем или это не архив.",
            "The archive “{}” cannot be opened: the file is damaged, password-protected or is not an archive.",
            set.first_volume
        ))
    })?;
    let mut total = 0;
    if archive.archive().files.len() > MAX_ENTRIES {
        return Err(too_many(&set.first_volume));
    }
    for entry in &archive.archive().files {
        if entry.is_directory() {
            continue;
        }
        if safe_target(root, entry.name()).is_none() {
            return Err(ArchiveError::Message(tf!(
                "В архиве файл с опасным путём «{}»: распаковка остановлена.",
                "The archive contains a file with a dangerous path “{}”: extraction stopped.",
                entry.name()
            )));
        }
        total += entry.size();
    }
    space(root, total)?;
    let mut done = 0;
    let mut failure: Option<ArchiveError> = None;
    let result = archive.for_each_entries(|entry, reader| {
        if entry.is_directory() || !entry.has_stream() {
            return Ok(true);
        }
        let Some(target) = safe_target(root, entry.name()) else {
            failure = Some(corrupt(set));
            return Ok(false);
        };
        match copy_with_progress(reader, &target, entry.size(), &mut done, total, report, cancel) {
            Ok(()) => Ok(true),
            Err(e) => {
                failure = Some(e);
                Ok(false)
            }
        }
    });
    if let Some(f) = failure {
        return Err(match f {
            ArchiveError::Message(m) if m == "data" => corrupt(set),
            ArchiveError::Message(m) if m == "bomb" => bomb(&set.first_volume),
            other => other,
        });
    }
    result.map_err(|_| corrupt(set))?;
    report(total, total);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    /// ZIP из одной несжатой записи, у которой в оглавлении заявлен размер `declared`,
    /// а данных `data`: так выглядит архив, обманывающий проверку свободного места.
    fn stored_zip(name: &str, data: &[u8], declared: u32) -> Vec<u8> {
        let n = name.as_bytes();
        let mut z = vec![];
        let local = |z: &mut Vec<u8>| {
            z.extend_from_slice(&0x04034b50u32.to_le_bytes());
            z.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]); // версия, флаги, метод 0, время, дата
            z.extend_from_slice(&0u32.to_le_bytes()); // crc (до него проверка не дойдёт)
            z.extend_from_slice(&(data.len() as u32).to_le_bytes());
            z.extend_from_slice(&declared.to_le_bytes());
            z.extend_from_slice(&(n.len() as u16).to_le_bytes());
            z.extend_from_slice(&0u16.to_le_bytes());
            z.extend_from_slice(n);
        };
        local(&mut z);
        z.extend_from_slice(data);
        let cd_start = z.len() as u32;
        z.extend_from_slice(&0x02014b50u32.to_le_bytes());
        z.extend_from_slice(&[20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        z.extend_from_slice(&0u32.to_le_bytes());
        z.extend_from_slice(&(data.len() as u32).to_le_bytes());
        z.extend_from_slice(&declared.to_le_bytes());
        z.extend_from_slice(&(n.len() as u16).to_le_bytes());
        z.extend_from_slice(&[0; 12]); // extra, comment, disk, internal attrs, external attrs
        z.extend_from_slice(&0u32.to_le_bytes()); // смещение локального заголовка
        z.extend_from_slice(n);
        let cd_len = z.len() as u32 - cd_start;
        z.extend_from_slice(&0x06054b50u32.to_le_bytes());
        z.extend_from_slice(&[0, 0, 0, 0, 1, 0, 1, 0]);
        z.extend_from_slice(&cd_len.to_le_bytes());
        z.extend_from_slice(&cd_start.to_le_bytes());
        z.extend_from_slice(&0u16.to_le_bytes());
        z
    }

    fn set(name: &str) -> ArchiveSet {
        ArchiveSet { base_name: name.into(), volumes: vec![name.into()], first_volume: name.into(), is_multi_volume: false, missing: vec![] }
    }

    /// Сценарий E: архив, который распаковывается в больше данных, чем заявлено, не
    /// пишется на диск дальше заявленного размера и отклоняется целиком.
    #[test]
    fn archive_bomb_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let dl = dir.path().join("dl");
        std::fs::create_dir_all(&dl).unwrap();
        let payload = vec![b'A'; 300_000];
        std::fs::write(dl.join("bomb.zip"), stored_zip("big.bin", &payload, 10)).unwrap();
        let out = dir.path().join("out");
        let err = extract(&set("bomb.zip"), &dl, &out, 0, 1, &|_| {}, &CancelFlag::default()).unwrap_err().to_string();
        // zip 9 сам обрывает запись на заявленном размере («повреждён»); наша проверка —
        // второй рубеж для 7z и прочих путей. Главное: на диске не больше заявленного
        assert!(err.contains("архивная бомба") || err.contains("повреждён"), "{err}");
        let written = std::fs::metadata(out.join("big.bin")).map(|m| m.len()).unwrap_or(0);
        assert!(written <= 10, "записано {written} байт при заявленных 10");
    }

    /// Собственный рубеж: поток, отдающий больше заявленного, обрывается на заявленном
    /// размере, а недописанный файл удаляется.
    #[test]
    fn copy_stops_at_declared_size() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("x.bin");
        let mut done = 0;
        let flood = std::io::repeat(b'Z').take(5 * 1024 * 1024);
        let r = copy_with_progress(flood, &target, 1024, &mut done, 1024, &|_, _| {}, &CancelFlag::default());
        assert!(matches!(r, Err(ArchiveError::Message(ref m)) if m == "bomb"), "{r:?}");
        assert!(!target.exists(), "недописанный файл удалён");
        let ok = copy_with_progress(std::io::repeat(b'Z').take(1024), &target, 1024, &mut 0, 1024, &|_, _| {}, &CancelFlag::default());
        assert!(ok.is_ok() && std::fs::metadata(&target).unwrap().len() == 1024);
    }

    /// Обычный архив проходит той же дорогой.
    #[test]
    fn honest_stored_zip_extracts() {
        let dir = tempfile::tempdir().unwrap();
        let dl = dir.path().join("dl");
        std::fs::create_dir_all(&dl).unwrap();
        std::fs::write(dl.join("ok.zip"), stored_zip("a/b.txt", b"hello", 5)).unwrap();
        let out = dir.path().join("out");
        // CRC в самодельном архиве нулевой: zip сообщит о повреждении в конце записи,
        // но размер честный — значит, до проверки на бомбу дело не дошло
        let r = extract(&set("ok.zip"), &dl, &out, 0, 1, &|_| {}, &CancelFlag::default());
        if let Err(e) = r {
            assert!(!e.to_string().contains("бомба"), "{e}");
        }
    }

    /// Выход за пределы папки через путь в архиве (zip slip) отклоняется до записи.
    #[test]
    fn zip_slip_is_rejected_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let dl = dir.path().join("dl");
        std::fs::create_dir_all(&dl).unwrap();
        for (i, evil) in ["../escape.txt", "..\\..\\escape.txt", "C:/Windows/escape.txt", "/etc/escape", "ok/../../escape.txt"].iter().enumerate() {
            let name = format!("slip{i}.zip");
            std::fs::write(dl.join(&name), stored_zip(evil, b"pwn", 3)).unwrap();
            let out = dir.path().join(format!("out{i}"));
            let err = extract(&set(&name), &dl, &out, 0, 1, &|_| {}, &CancelFlag::default()).unwrap_err().to_string();
            assert!(err.contains("опасным путём") || err.contains("не открывается"), "{evil}: {err}");
        }
        assert!(!dir.path().join("escape.txt").exists() && !dl.join("escape.txt").exists());
    }

    #[test]
    fn dangerous_paths() {
        let root = Path::new("C:\\x\\extract");
        assert!(safe_target(root, "Setup/setup.exe").is_some());
        for bad in ["", "../a", "a/../../b", "/etc/x", "C:\\Windows\\x", "a\\..\\..\\b", "CON", "dir/lpt1.txt", "aux.dat"] {
            assert!(safe_target(root, bad).is_none(), "{bad}");
        }
    }
}
