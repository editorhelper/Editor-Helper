//! Распаковка RAR в отдельном процессе.
//!
//! Библиотека UnRAR (C++) нестабильна при смене тома вне главного потока процесса
//! (воспроизводится на «голом» crate unrar: многотомный архив в дочернем потоке падает
//! с нарушением доступа, в главном — проходит). Поэтому RAR распаковывается в отдельном
//! процессе-исполнителе, в его главном потоке. Заодно сбой распаковщика на битом или
//! вредоносном архиве не роняет приложение: пользователь видит понятную ошибку.
//!
//! Протокол: задание приходит JSON-строкой в stdin, исполнитель пишет в stdout строки
//! `P <готово> <всего>`, затем `OK`, `CANCELLED` или `ERR <текст>`.

use crate::lang::t;
use crate::tf;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use eh_shared::ArchiveSet;

use crate::cancel::CancelFlag;
use crate::install::extractor::{self, ArchiveError, ExtractProgress};

pub const WORKER_FLAG: &str = "--eh-extract-worker";

#[derive(Serialize, Deserialize)]
struct Job {
    base_name: String,
    volumes: Vec<String>,
    first_volume: String,
    is_multi_volume: bool,
    download_folder: PathBuf,
    destination: PathBuf,
    index: usize,
    count: usize,
    #[serde(default)]
    english: bool,
}

/// Точка входа исполнителя (вызывается из `main`, если первый аргумент — WORKER_FLAG).
pub fn worker_main() -> i32 {
    let mut line = String::new();
    if std::io::stdin().lock().read_line(&mut line).is_err() {
        println!("ERR Не удалось прочитать задание распаковки.");
        return 2;
    }
    let Ok(job) = serde_json::from_str::<Job>(&line) else {
        println!("ERR Задание распаковки повреждено.");
        return 2;
    };
    crate::lang::set_english(job.english);
    let set =
        ArchiveSet { base_name: job.base_name, volumes: job.volumes, first_volume: job.first_volume, is_multi_volume: job.is_multi_volume, missing: vec![] };
    let out = std::sync::Mutex::new(std::io::stdout());
    let report = |p: ExtractProgress| {
        let mut o = out.lock().unwrap();
        let _ = writeln!(o, "P {} {}", p.bytes, p.total_bytes);
        let _ = o.flush();
    };
    // Отмена приходит закрытием процесса: флаг здесь не нужен
    let result = extractor::extract(&set, &job.download_folder, &job.destination, job.index, job.count, &report, &CancelFlag::default());
    let mut o = out.lock().unwrap();
    match result {
        Ok(()) => {
            let _ = writeln!(o, "OK");
            0
        }
        Err(ArchiveError::Cancelled) => {
            let _ = writeln!(o, "CANCELLED");
            1
        }
        Err(ArchiveError::Message(m)) => {
            let _ = writeln!(o, "ERR {}", m.replace(['\r', '\n'], " "));
            1
        }
    }
}

/// Распаковать набор в процессе-исполнителе `worker` (обычно — сам exe приложения).
#[allow(clippy::too_many_arguments)]
pub fn extract_in_worker(
    worker: &Path,
    set: &ArchiveSet,
    download_folder: &Path,
    destination: &Path,
    index: usize,
    count: usize,
    progress: &(dyn Fn(ExtractProgress) + Sync),
    cancel: &CancelFlag,
) -> Result<(), ArchiveError> {
    let job = Job {
        base_name: set.base_name.clone(),
        volumes: set.volumes.clone(),
        first_volume: set.first_volume.clone(),
        is_multi_volume: set.is_multi_volume,
        download_folder: download_folder.to_path_buf(),
        destination: destination.to_path_buf(),
        index,
        count,
        english: crate::lang::english(),
    };
    let mut command = Command::new(worker);
    command.arg(WORKER_FLAG).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Без окна консоли
        command.creation_flags(0x0800_0000);
    }
    let mut child = command.spawn().map_err(|e| ArchiveError::Message(tf!("Не удалось запустить распаковку: {e}", "Could not start extraction: {e}")))?;
    {
        let mut stdin = child.stdin.take().ok_or_else(|| ArchiveError::Message(t("Не удалось запустить распаковку.", "Could not start extraction.").into()))?;
        let _ = writeln!(stdin, "{}", serde_json::to_string(&job).unwrap_or_default());
    }
    let stdout = child.stdout.take().ok_or_else(|| ArchiveError::Message(t("Не удалось запустить распаковку.", "Could not start extraction.").into()))?;
    // Отмена: отдельный поток следит за флагом и завершает исполнителя
    let pid = child.id();
    let flag = cancel.clone();
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done2 = done.clone();
    let watcher = std::thread::spawn(move || {
        while !done2.load(std::sync::atomic::Ordering::SeqCst) {
            if flag.is_cancelled() {
                kill(pid);
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    });
    let mut verdict: Option<Result<(), ArchiveError>> = None;
    for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
        if let Some(rest) = line.strip_prefix("P ") {
            let mut it = rest.split(' ');
            let bytes = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            let total = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            progress(ExtractProgress { archive_name: set.first_volume.clone(), archive_index: index, archive_count: count, bytes, total_bytes: total });
        } else if line == "OK" {
            verdict = Some(Ok(()));
        } else if line == "CANCELLED" {
            verdict = Some(Err(ArchiveError::Cancelled));
        } else if let Some(m) = line.strip_prefix("ERR ") {
            verdict = Some(Err(ArchiveError::Message(m.to_string())));
        }
    }
    let status = child.wait();
    done.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = watcher.join();
    if cancel.is_cancelled() {
        return Err(ArchiveError::Cancelled);
    }
    match verdict {
        Some(v) => v,
        // Исполнитель завершился без ответа: распаковщик упал на этом архиве
        None => Err(ArchiveError::Message(tf!(
            "Архив «{}» не удалось распаковать: распаковщик аварийно завершился{}. Скачайте архив заново.",
            "The archive “{}” could not be extracted: the extractor crashed{}. Download the archive again.",
            set.first_volume,
            status.ok().and_then(|s| s.code()).map(|c| tf!(" (код {c})", " (code {c})")).unwrap_or_default()
        ))),
    }
}

#[cfg(windows)]
fn kill(pid: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
    // SAFETY: открываем процесс-исполнитель по его pid только для завершения и сразу закрываем дескриптор
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if !h.is_null() {
            TerminateProcess(h, 1);
            CloseHandle(h);
        }
    }
}

#[cfg(not(windows))]
fn kill(_pid: u32) {}
