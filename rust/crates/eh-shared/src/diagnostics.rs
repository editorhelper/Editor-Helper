//! Общий журнал клиента, setup и updater. UI получает ограниченный снимок памяти;
//! диском занимается отдельный поток. Файловый lock согласует разные процессы.
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use fs2::FileExt;
use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
}
impl Level {
    pub fn label(self) -> &'static str {
        match self {
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    #[serde(skip)]
    pub id: u64,
    pub time: String,
    pub level: Level,
    pub component: String,
    pub message: String,
    #[serde(default)]
    pub pid: u32,
}
impl Entry {
    pub fn line(&self) -> String {
        format!("{} {:5} [{}] {}", self.time, self.level.label(), self.component, self.message)
    }
}

#[derive(Debug, Clone)]
pub struct Options {
    pub max_lines: usize,
    pub pending_lines: usize,
    pub max_bytes: u64,
    pub backups: usize,
}
impl Default for Options {
    fn default() -> Self {
        Self { max_lines: 2000, pending_lines: 4096, max_bytes: 2 * 1024 * 1024, backups: 3 }
    }
}

#[derive(Default)]
struct State {
    history_ready: bool,
    rows: VecDeque<Entry>,
    pending: VecDeque<(Entry, bool)>,
    next: u64,
    queued: u64,
    completed: u64,
    dropped: u64,
    disk_error: Option<String>,
}
struct Shared {
    state: Mutex<State>,
    flushed: Condvar,
}
pub struct Logger {
    root: PathBuf,
    sink: &'static str,
    options: Options,
    shared: Arc<Shared>,
    wake: mpsc::SyncSender<()>,
}
static GLOBAL: OnceLock<Arc<Logger>> = OnceLock::new();
const SINKS: &[&str] = &["editor-helper.log", "installer.log", "updater.log", "crash.log"];

pub fn user_data() -> PathBuf {
    std::env::var_os("EDITORHELPER_USER_DATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("EditorHelper"))
}
pub fn init(sink: &'static str) -> Arc<Logger> {
    GLOBAL.get_or_init(|| Logger::open(user_data().join("logs"), sink, Options::default())).clone()
}
pub fn global() -> Option<&'static Arc<Logger>> {
    GLOBAL.get()
}
pub fn log(level: Level, component: &str, message: &str) {
    if let Some(l) = GLOBAL.get() {
        l.record(level, component, message, false);
    }
}
pub fn info(component: &str, message: &str) {
    log(Level::Info, component, message);
}
pub fn warn(component: &str, message: &str) {
    log(Level::Warn, component, message);
}
pub fn debug(component: &str, message: &str) {
    log(Level::Debug, component, message);
}
pub fn error(component: &str, message: &str) {
    log(Level::Error, component, message);
}
pub fn crash(component: &str, message: &str) {
    if let Some(l) = GLOBAL.get() {
        l.record(Level::Error, component, message, true);
    }
}
pub fn flush(timeout: Duration) -> bool {
    GLOBAL.get().is_none_or(|l| l.flush(timeout))
}
pub fn install_panic_hook(component: &'static str) {
    std::panic::set_hook(Box::new(move |info| {
        crash(component, &format!("{info}: {}", std::backtrace::Backtrace::force_capture()));
        let _ = flush(Duration::from_secs(2));
    }));
}

/// До попадания в память, файл, clipboard или экспорт. URL query целиком скрывается,
/// поэтому неизвестный параметр с секретом также не попадёт в diagnostics.
pub fn sanitize(input: &str) -> String {
    static RULES: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    static PERSONAL: OnceLock<Vec<Regex>> = OnceLock::new();
    let mut s: String = input.chars().take(8192).map(|c| if c.is_control() { ' ' } else { c }).collect();
    let personal = PERSONAL.get_or_init(|| {
        ["USERPROFILE", "USERNAME"]
            .iter()
            .filter_map(|name| {
                let v = std::env::var(name).ok()?;
                if v.is_empty() || (*name == "USERNAME" && v.chars().count() < 3) {
                    return None;
                }
                Regex::new(&format!("(?i){}", regex::escape(&v))).ok()
            })
            .collect()
    });
    for r in personal {
        s = r.replace_all(&s, "%USER%").into_owned();
    }
    let rules = RULES.get_or_init(|| vec![
        (Regex::new(r"(?i)\b(?:authorization|proxy-authorization)\s*[:=]\s*(?:bearer\s+|basic\s+)?[^\s,;]+|\bbearer\s+[^\s,;]+").unwrap(), "authorization=[hidden]"),
        (Regex::new(r#"(?i)(?:set-cookie|cookie)\s*[:=]\s*[^\r\n]+"#).unwrap(), "cookie=[hidden]"),
        (Regex::new(r#"(?i)\b(?:token|password|passwd|secret|api[_-]?key|api[_-]?hash|x-admin-token|x-owner-session|device[_-]?id|telegram[_-]?id)\b["']?\s*[:=]\s*["']?[^\s,;"'}]+"#).unwrap(), "secret=[hidden]"),
        (Regex::new(r"\b\d{6,12}:[A-Za-z0-9_-]{20,}\b").unwrap(), "[hidden]"),
        (Regex::new(r"(?i)https?://[^\s/?#@]+:[^\s/@]+@").unwrap(), "https://[hidden]@"),
        (Regex::new(r"(https?://[^\s?#]+)[?#][^\s]*").unwrap(), "$1?[hidden]"),
        (Regex::new(r"(?i)[a-z]:\\users\\[^\\\s]+").unwrap(), "%USERPROFILE%"),
        (Regex::new(r"(?i)/home/[^/\s]+|/Users/[^/\s]+").unwrap(), "/home/[hidden]"),
        (Regex::new(r"\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b").unwrap(), "[email hidden]"),
        (Regex::new(r"\b(?:[a-fA-F0-9]{32,}|[A-Za-z0-9_+/=-]{40,})\b").unwrap(), "[hidden]"),
    ]);
    for (r, replacement) in rules {
        s = r.replace_all(&s, *replacement).into_owned();
    }
    s.chars().take(2048).collect()
}

impl Logger {
    /// Вызывать до показа окна: чтение ограниченной истории не выполняется UI timer.
    pub fn open(root: PathBuf, sink: &'static str, mut options: Options) -> Arc<Self> {
        options.max_lines = options.max_lines.clamp(1, 10000);
        options.pending_lines = options.pending_lines.clamp(1, 10000);
        options.max_bytes = options.max_bytes.clamp(4096, 16 * 1024 * 1024);
        options.backups = options.backups.min(5);
        let sink = if SINKS.contains(&sink) { sink } else { "editor-helper.log" };
        // Reserve ids for disk history. Startup must never synchronously parse all rotations.
        let shared = Arc::new(Shared { state: Mutex::new(State { next: options.max_lines as u64, ..Default::default() }), flushed: Condvar::new() });
        let (wake, rx) = mpsc::sync_channel(1);
        let logger = Arc::new(Self { root: root.clone(), sink, options: options.clone(), shared: shared.clone(), wake });
        std::thread::Builder::new().name("eh-log-writer".into()).spawn(move || writer(root, sink, options, shared, rx)).expect("log writer thread");
        logger
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn sink(&self) -> &str {
        self.sink
    }
    pub fn record(&self, level: Level, component: &str, message: &str, crash: bool) {
        let entry = Entry {
            id: 0,
            time: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            level,
            component: sanitize(component).chars().take(48).collect(),
            message: sanitize(message),
            pid: std::process::id(),
        };
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        state.next += 1;
        let entry = Entry { id: state.next, ..entry };
        state.rows.push_back(entry.clone());
        while state.rows.len() > self.options.max_lines {
            state.rows.pop_front();
        }
        if state.pending.len() >= self.options.pending_lines {
            let index = state.pending.iter().position(|(e, _)| matches!(e.level, Level::Debug | Level::Info)).unwrap_or(0);
            state.pending.remove(index);
            state.dropped += 1;
            state.completed += 1;
        }
        state.pending.push_back((entry, crash));
        state.queued += 1;
        drop(state);
        let _ = self.wake.try_send(());
    }
    pub fn snapshot(&self) -> (u64, Vec<Entry>, u64, Option<String>) {
        let s = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        (s.next, s.rows.iter().cloned().collect(), s.dropped, s.disk_error.clone())
    }
    /// Дешёвая проверка изменений: не клонирует историю при каждом UI tick.
    pub fn revision(&self) -> (u64, u64, Option<String>) {
        let s = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        (s.next, s.dropped, s.disk_error.clone())
    }
    /// Только на завершении/panic или в фоновом export worker, не из UI callback.
    pub fn flush(&self, timeout: Duration) -> bool {
        let _ = self.wake.try_send(());
        let s = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        let target = s.queued;
        let (s, _) = self.shared.flushed.wait_timeout_while(s, timeout, |s| !s.history_ready || s.completed < target).unwrap_or_else(|e| e.into_inner());
        s.history_ready && s.completed >= target && s.disk_error.is_none()
    }
    /// Экспорт всех управляемых ротаций; settings/session/базы не включаются.
    pub fn export(&self, destination: &Path) -> std::io::Result<()> {
        if !self.flush(Duration::from_secs(3)) {
            return Err(std::io::Error::other("Не удалось завершить запись журнала; повторите экспорт."));
        }
        let parent = destination.parent().unwrap_or_else(|| Path::new("."));
        let resolved = destination
            .canonicalize()
            .unwrap_or_else(|_| parent.canonicalize().unwrap_or_else(|_| parent.to_path_buf()).join(destination.file_name().unwrap_or_default()));
        if let Ok(root) = self.root.canonicalize() {
            if resolved.parent() == Some(root.as_path())
                && resolved.file_name().is_some_and(|name| {
                    let name = name.to_string_lossy();
                    SINKS.iter().any(|sink| name.eq_ignore_ascii_case(sink) || name.to_ascii_lowercase().starts_with(&format!("{sink}.")))
                })
            {
                return Err(std::io::Error::other("Нельзя перезаписывать рабочие файлы журнала."));
            }
        }
        let (_, _, dropped, error) = self.snapshot();
        let mut f = std::fs::File::create(destination)?;
        writeln!(f, "Editor Helper diagnostics / UTC / masked / dropped={dropped}")?;
        if let Some(e) = error {
            writeln!(f, "Log storage error: {}", sanitize(&e))?;
        }
        for sink in SINKS {
            writeln!(f, "\n--- {sink} ---")?;
            for n in (0..=self.options.backups).rev() {
                let path = self.root.join(if n == 0 { sink.to_string() } else { format!("{sink}.{n}") });
                let Ok(mut source) = std::fs::File::open(path) else { continue };
                let start = source.metadata()?.len().saturating_sub(self.options.max_bytes);
                source.seek(SeekFrom::Start(start))?;
                for (i, line) in BufReader::new(source.take(self.options.max_bytes)).lines().enumerate() {
                    if start > 0 && i == 0 {
                        continue;
                    }
                    if let Ok(mut e) = serde_json::from_str::<Entry>(&line?) {
                        if chrono::DateTime::parse_from_rfc3339(&e.time).is_err() {
                            e.time = "invalid-time".into();
                        }
                        e.component = sanitize(&e.component);
                        e.message = sanitize(&e.message);
                        writeln!(f, "{}", e.line())?;
                    }
                }
            }
        }
        f.sync_all()
    }
}

fn history(root: &Path, options: &Options) -> VecDeque<Entry> {
    let mut combined = Vec::new();
    for sink in SINKS.iter().filter(|s| **s != "crash.log") {
        let mut rows = VecDeque::new();
        for n in (0..=options.backups).rev() {
            let p = root.join(if n == 0 { sink.to_string() } else { format!("{sink}.{n}") });
            let Ok(mut f) = std::fs::File::open(p) else { continue };
            let size = f.metadata().map(|m| m.len()).unwrap_or(0);
            let start = size.saturating_sub(options.max_bytes);
            let _ = f.seek(SeekFrom::Start(start));
            for (i, line) in BufReader::new(f.take(options.max_bytes)).lines().enumerate() {
                if start > 0 && i == 0 {
                    continue;
                }
                if let Ok(line) = line {
                    if let Ok(mut e) = serde_json::from_str::<Entry>(&line) {
                        if chrono::DateTime::parse_from_rfc3339(&e.time).is_err() {
                            e.time = "invalid-time".into();
                        }
                        rows.push_back(e);
                        while rows.len() > options.max_lines {
                            rows.pop_front();
                        }
                    }
                }
            }
        }
        combined.extend(rows);
    }
    combined.sort_by(|a, b| a.time.cmp(&b.time));
    let excess = combined.len().saturating_sub(options.max_lines);
    combined.drain(..excess);
    for e in &mut combined {
        e.component = sanitize(&e.component);
        e.message = sanitize(&e.message);
    }
    combined.into()
}

fn writer(root: PathBuf, sink: &str, options: Options, shared: Arc<Shared>, rx: mpsc::Receiver<()>) {
    let mut recovered = history(&root, &options);
    for (index, row) in recovered.iter_mut().enumerate() {
        row.id = index as u64 + 1;
    }
    {
        let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
        recovered.append(&mut state.rows);
        while recovered.len() > options.max_lines {
            recovered.pop_front();
        }
        state.rows = recovered;
        state.next += 1; // Make the asynchronous history arrival visible to the console.
        state.history_ready = true;
        shared.flushed.notify_all();
    }
    loop {
        let disconnected = matches!(rx.recv_timeout(Duration::from_millis(250)), Err(mpsc::RecvTimeoutError::Disconnected));
        loop {
            let batch: Vec<_> = {
                let mut s = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                let n = s.pending.len().min(128);
                s.pending.drain(..n).collect()
            };
            if batch.is_empty() {
                break;
            }
            let result = append(&root, sink, &batch.iter().map(|(e, _)| e).collect::<Vec<_>>(), &options).and_then(|_| {
                let crashes: Vec<_> = batch.iter().filter(|(_, c)| *c).map(|(e, _)| e).collect();
                if crashes.is_empty() {
                    Ok(())
                } else {
                    append(&root, "crash.log", &crashes, &options)
                }
            });
            let mut s = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            s.completed += batch.len() as u64;
            s.disk_error = result.err().map(|e| sanitize(&e.to_string()));
            shared.flushed.notify_all();
        }
        if disconnected {
            break;
        }
    }
}

fn append(root: &Path, sink: &str, entries: &[&Entry], options: &Options) -> std::io::Result<()> {
    std::fs::create_dir_all(root)?;
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(root.join(format!("{sink}.lock")))?;
    let deadline = Instant::now() + Duration::from_secs(2);
    while lock.try_lock_exclusive().is_err() {
        if Instant::now() >= deadline {
            return Err(std::io::Error::other("Другой процесс удерживает журнал."));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let path = root.join(sink);
    let mut f = std::io::BufWriter::with_capacity(32 * 1024, std::fs::OpenOptions::new().create(true).append(true).open(&path)?);
    let mut size = f.get_ref().metadata()?.len();
    for entry in entries {
        let line = serde_json::to_string(entry).map_err(std::io::Error::other)? + "\n";
        if size + line.len() as u64 > options.max_bytes {
            f.flush()?;
            drop(f);
            for n in (1..=options.backups).rev() {
                let dst = root.join(format!("{sink}.{n}"));
                if dst.exists() {
                    std::fs::remove_file(&dst)?;
                }
                let src = if n == 1 { path.clone() } else { root.join(format!("{sink}.{}", n - 1)) };
                if src.exists() {
                    std::fs::rename(src, dst)?;
                }
            }
            if options.backups == 0 {
                std::fs::remove_file(&path)?;
            }
            f = std::io::BufWriter::with_capacity(32 * 1024, std::fs::OpenOptions::new().create(true).append(true).open(&path)?);
            size = 0;
        }
        f.write_all(line.as_bytes())?;
        size += line.len() as u64;
        if entry.level == Level::Error {
            f.flush()?;
            f.get_ref().sync_data()?;
        }
    }
    f.flush()?;
    // File закрывается даже при ошибке выше; ОС освобождает межпроцессный lock.
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn secrets_are_masked_before_memory_and_disk() {
        let d = tempfile::tempdir().unwrap();
        let l = Logger::open(d.path().into(), "editor-helper.log", Options::default());
        let token = "abCD1234".repeat(7);
        l.record(
            Level::Error,
            "test",
            &format!("Authorization: Bearer {token} https://host.invalid/x?unknown={token} C:\\Users\\Someone\\x email@example.invalid 123456789:{token}"),
            true,
        );
        assert!(l.flush(Duration::from_secs(3)));
        let text = std::fs::read_to_string(d.path().join("editor-helper.log")).unwrap();
        assert!(!text.contains(&token) && !text.contains("Someone") && !text.contains("email@example"), "{text}");
        assert!(d.path().join("crash.log").exists());
        assert!(!l.snapshot().1[0].message.contains(&token));
        assert!(!sanitize("X-Owner-Session: short-fixture-proof").contains("short-fixture-proof"));
    }
    #[test]
    fn rotation_parallel_writers_bounded_history_and_export() {
        let d = tempfile::tempdir().unwrap();
        let options = Options { max_lines: 80, max_bytes: 4096, backups: 2, ..Default::default() };
        let a = Logger::open(d.path().into(), "editor-helper.log", options.clone());
        let b = Logger::open(d.path().into(), "editor-helper.log", options.clone());
        let workers: Vec<_> = (0..4)
            .map(|i| {
                let l = if i % 2 == 0 { a.clone() } else { b.clone() };
                std::thread::spawn(move || {
                    for n in 0..100 {
                        l.record(Level::Info, "parallel", &format!("worker {i} event {n} {}", "detail ".repeat(15)), false);
                    }
                })
            })
            .collect();
        for w in workers {
            w.join().unwrap();
        }
        assert!(a.flush(Duration::from_secs(5)) && b.flush(Duration::from_secs(5)));
        assert_eq!(a.snapshot().1.len(), 80);
        assert!(d.path().join("editor-helper.log.2").exists());
        assert!(!d.path().join("editor-helper.log.3").exists());
        for n in 0..=2 {
            let path = d.path().join(if n == 0 { "editor-helper.log".into() } else { format!("editor-helper.log.{n}") });
            assert!(path.metadata().unwrap().len() <= 4096);
            for line in std::fs::read_to_string(path).unwrap().lines() {
                serde_json::from_str::<Entry>(line).unwrap();
            }
        }
        let recovered = Logger::open(d.path().into(), "editor-helper.log", options);
        assert!(recovered.flush(Duration::from_secs(5)));
        assert!(!recovered.snapshot().1.is_empty());
        recovered.export(&d.path().join("export.txt")).unwrap();
        assert!(recovered.export(&d.path().join("editor-helper.log")).is_err());
        assert!(std::fs::read_to_string(d.path().join("export.txt")).unwrap().contains("parallel"));
    }
    #[test]
    fn saturated_queue_never_grows_and_reports_loss() {
        let d = tempfile::tempdir().unwrap();
        let l = Logger::open(d.path().into(), "editor-helper.log", Options { max_lines: 30, pending_lines: 4, ..Default::default() });
        for n in 0..1000 {
            l.record(Level::Debug, "load", &format!("event {n}"), false);
        }
        assert!(l.flush(Duration::from_secs(5)));
        assert!(l.snapshot().1.len() <= 30);
        assert!(l.shared.state.lock().unwrap().pending.len() <= 4);
    }

    #[test]
    fn disk_history_merges_before_new_events_with_unique_ordered_ids() {
        let root = tempfile::tempdir().unwrap();
        let old = Logger::open(root.path().into(), "editor-helper.log", Options::default());
        old.record(Level::Info, "fixture", "previous run", false);
        assert!(old.flush(Duration::from_secs(5)));
        drop(old);
        let reopened = Logger::open(root.path().into(), "editor-helper.log", Options::default());
        reopened.record(Level::Info, "fixture", "new run", false);
        assert!(reopened.flush(Duration::from_secs(5)));
        let rows = reopened.snapshot().1;
        assert_eq!(rows.last().unwrap().message, "new run");
        assert!(rows.iter().any(|e| e.message == "previous run"));
        assert!(rows.windows(2).all(|r| r[0].id < r[1].id));
    }
}
