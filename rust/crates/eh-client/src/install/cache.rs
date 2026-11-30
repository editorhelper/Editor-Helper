//! Скачанные установщики не копятся на диске (перенос InstallCache.cs): папка установки
//! удаляется после установки, незавершённая живёт 3 дня (чтобы «Запустить установщик»
//! не качал гигабайты заново), установщик обновления удаляется после использования.

use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, SystemTime};

pub const KEEP_FOR: Duration = Duration::from_secs(3 * 24 * 3600);
/// Установщик обновления моложе этого может ещё работать (приложение перезапущено им же).
pub const UPDATE_GRACE: Duration = Duration::from_secs(10 * 60);

fn folders(root: &Path) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(root).map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect()).unwrap_or_default()
}

fn files(root: &Path) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(root).map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect()).unwrap_or_default()
}

fn modified(p: &Path) -> SystemTime {
    std::fs::metadata(p).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH)
}

fn last_activity(dir: &Path) -> SystemTime {
    let mut last = modified(dir);
    fn walk(d: &Path, last: &mut SystemTime) {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, last);
            } else {
                let m = modified(&p);
                if m > *last {
                    *last = m;
                }
            }
        }
    }
    walk(dir, &mut last);
    last
}

pub fn size_at(dir: &Path) -> u64 {
    fn walk(d: &Path) -> u64 {
        std::fs::read_dir(d)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| {
                let p = e.path();
                if p.is_dir() {
                    walk(&p)
                } else {
                    std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0)
                }
            })
            .sum()
    }
    if dir.is_dir() {
        walk(dir)
    } else {
        0
    }
}

/// Удаляет папку; занятые установщиком файлы остаются. Возвращает освобождённые байты.
pub fn delete_at(dir: &Path) -> u64 {
    if !dir.exists() {
        return 0;
    }
    let before = size_at(dir);
    if std::fs::remove_dir_all(dir).is_ok() {
        return before;
    }
    // Часть файлов занята: удаляем, что можно
    fn walk(d: &Path) {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p);
                let _ = std::fs::remove_dir(&p);
            } else {
                let _ = std::fs::remove_file(&p);
            }
        }
    }
    walk(dir);
    let _ = std::fs::remove_dir(dir);
    before.saturating_sub(size_at(dir))
}

/// Давно не тронутые установки и использованные установщики обновлений.
pub fn sweep(installs: &Path, updates: &Path, now: SystemTime, busy: &HashSet<String>) -> u64 {
    let mut freed = 0;
    for dir in folders(installs) {
        let name = dir.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        if busy.contains(&name) {
            continue;
        }
        if now.duration_since(last_activity(&dir)).unwrap_or_default() >= KEEP_FOR {
            freed += delete_at(&dir);
        }
    }
    for f in files(updates) {
        if now.duration_since(modified(&f)).unwrap_or_default() >= UPDATE_GRACE {
            let size = std::fs::metadata(&f).map(|m| m.len()).unwrap_or(0);
            if std::fs::remove_file(&f).is_ok() {
                freed += size;
            }
        }
    }
    freed
}

pub fn size(installs: &Path, updates: &Path) -> u64 {
    folders(installs).iter().map(|d| size_at(d)).sum::<u64>() + files(updates).iter().map(|f| std::fs::metadata(f).map(|m| m.len()).unwrap_or(0)).sum::<u64>()
}

/// «Удалить сейчас»: всё, кроме идущих установок и качающегося обновления.
pub fn clear(installs: &Path, updates: &Path, now: SystemTime, busy: &HashSet<String>) -> u64 {
    let mut freed = 0;
    for dir in folders(installs) {
        if !busy.contains(&dir.file_name().unwrap_or_default().to_string_lossy().to_lowercase()) {
            freed += delete_at(&dir);
        }
    }
    for f in files(updates) {
        let downloading = f.extension().is_some_and(|e| e.eq_ignore_ascii_case("part")) && now.duration_since(modified(&f)).unwrap_or_default() < UPDATE_GRACE;
        if !downloading {
            let size = std::fs::metadata(&f).map(|m| m.len()).unwrap_or(0);
            if std::fs::remove_file(&f).is_ok() {
                freed += size;
            }
        }
    }
    freed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sweep_respects_age_and_busy() {
        let d = tempfile::tempdir().unwrap();
        let installs = d.path().join("installs");
        let updates = d.path().join("updates");
        for n in ["old", "fresh", "running"] {
            std::fs::create_dir_all(installs.join(n).join("download")).unwrap();
            std::fs::write(installs.join(n).join("download").join("setup.exe"), vec![0u8; 100]).unwrap();
        }
        std::fs::create_dir_all(&updates).unwrap();
        std::fs::write(updates.join("EditorHelper-Setup-0.0.1.exe"), vec![0u8; 10]).unwrap();
        let later = SystemTime::now() + Duration::from_secs(4 * 24 * 3600);
        // Все папки «старые» относительно later, но running занята, fresh тронута «только что»
        std::fs::write(installs.join("fresh").join("touch"), b"x").unwrap();
        let busy: HashSet<String> = ["running".to_string()].into();
        assert_eq!(size(&installs, &updates), 311);
        let freed = sweep(&installs, &updates, later, &busy);
        assert!(!installs.join("old").exists());
        assert!(installs.join("running").exists());
        assert!(!updates.join("EditorHelper-Setup-0.0.1.exe").exists());
        assert!(freed >= 110);
        // Свежая папка (отсчёт от текущего времени) уборкой не трогается, а «Удалить сейчас» её убирает
        std::fs::create_dir_all(installs.join("fresh2")).unwrap();
        std::fs::write(installs.join("fresh2").join("a.rar"), vec![0u8; 50]).unwrap();
        assert_eq!(sweep(&installs, &updates, SystemTime::now(), &busy), 0);
        assert!(installs.join("fresh2").exists());
        let freed = clear(&installs, &updates, SystemTime::now(), &busy);
        assert!(!installs.join("fresh2").exists() && installs.join("running").exists() && freed == 50);
    }
}
