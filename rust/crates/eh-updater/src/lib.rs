//! Обновлятор Editor Helper. Работает отдельно от окна приложения и делает одно:
//! ставит заранее скачанную и проверенную версию (обновление или откат), убеждается,
//! что она запускается, а если нет — возвращает прежние файлы.
//!
//! Порядок:
//! 1. Задание проверяется: тип, версии, наша папка установки, наш установщик.
//! 2. Установщик проверяется заново (SHA-256 и подпись релиза): между скачиванием и
//!    запуском файл мог подменить кто-то другой.
//! 3. Копия текущей установки — только файлы из манифеста установщика.
//! 4. Установщик ставит версию поверх (`--update --no-launch`).
//! 5. Новая версия запускается; ждём её признак здоровья (или, у старых версий без
//!    признака, что процесс не упал за `ALIVE_SECONDS`).
//! 6. Не поднялась — файлы возвращаются из копии, запускается прежняя версия.
//!
//! Одно задание выполняется не больше `MAX_ATTEMPTS` раз: бесконечной петли нет.
//! Ничего, кроме установщика из задания и EditorHelper.exe, обновлятор не запускает.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use eh_shared::update_job::{Health, UpdaterJob, UpdaterResult, ALIVE_SECONDS, HEALTH_FILE, HEALTH_SINCE, JOB_FILE, RESULT_FILE};
use eh_shared::update_policy::{expected_installer_name, ROLLBACK_FLOOR};
use eh_shared::update_signature::{self, VerifyResult};
use eh_shared::SemVer;

pub const MAX_ATTEMPTS: u32 = 2;
pub const INSTALLER_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const MANIFEST: &str = "uninstall/install-manifest.json";

/// Всё, что обновлятор делает с системой. Тесты подменяют это целиком.
pub trait Platform {
    /// Дождаться выхода процесса; false — не дождались.
    fn wait_exit(&self, pid: u32, timeout: Duration) -> bool;
    /// Запустить установщик в режиме обновления и дождаться кода выхода.
    fn run_installer(&self, installer: &Path, install_dir: &Path, timeout: Duration) -> Result<i32, String>;
    fn launch(&self, exe: &Path) -> Result<Box<dyn Launched>, String>;
    /// Версия в «Установленных приложениях» (HKCU) после возврата прежних файлов.
    fn set_registered_version(&self, version: &str);
    fn free_space(&self, path: &Path) -> Option<u64>;
    fn sleep(&self, d: Duration);
    /// Секунды Unix.
    fn now(&self) -> i64;
}

pub trait Launched {
    fn exited(&mut self) -> bool;
    fn kill(&mut self);
}

pub struct Updater<'a> {
    pub user_data: PathBuf,
    pub trusted_keys: Vec<String>,
    pub platform: &'a dyn Platform,
    pub log: Box<dyn Fn(&str) + 'a>,
}

#[derive(Deserialize)]
struct ManifestFile {
    #[serde(rename = "Path", default)]
    path: String,
}

#[derive(Deserialize)]
struct Manifest {
    #[serde(rename = "Version", default)]
    version: String,
    #[serde(rename = "Files", default)]
    files: Vec<ManifestFile>,
}

/// Версия, которую установщик записал в манифест: что стоит на самом деле.
fn installed_version(install_dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(install_dir.join(MANIFEST)).ok()?;
    let m: Manifest = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    Some(m.version)
}

#[derive(Serialize, Deserialize, Default)]
struct Attempts(BTreeMap<String, u32>);

/// Относительный путь внутри папки: без «..», дисков и абсолютных путей.
pub fn is_safe_relative(p: &str) -> bool {
    let p = p.replace('\\', "/");
    !p.trim().is_empty()
        && !p.starts_with('/')
        && !p.contains(':')
        && Path::new(&p).components().all(|c| matches!(c, Component::Normal(_)))
}

fn manifest_files(install_dir: &Path) -> Option<Vec<String>> {
    let text = std::fs::read_to_string(install_dir.join(MANIFEST)).ok()?;
    let m: Manifest = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    let mut files: Vec<String> = m.files.into_iter().map(|f| f.path.replace('\\', "/")).filter(|p| is_safe_relative(p)).collect();
    files.push(MANIFEST.into());
    files.sort();
    files.dedup();
    Some(files)
}

/// Наша ли это папка установки: абсолютный путь не в корне диска, внутри приложение и
/// манифест установщика. В чужом каталоге обновлятор ничего не копирует и не удаляет.
pub fn is_install_dir(dir: &Path) -> bool {
    dir.is_absolute() && dir.components().filter(|c| matches!(c, Component::Normal(_))).count() >= 1 && dir.parent().is_some() && dir.join("EditorHelper.exe").is_file() && dir.join(MANIFEST).is_file()
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut f = std::fs::File::open(path).map_err(|e| format!("установщик не открывается: {e}"))?;
    let mut h = Sha256::new();
    std::io::copy(&mut f, &mut h).map_err(|e| e.to_string())?;
    Ok(hex::encode(h.finalize()))
}

fn copy_listed(from: &Path, to: &Path, files: &[String]) -> Result<u64, String> {
    let mut total = 0;
    for rel in files {
        let src = from.join(rel);
        if !src.is_file() {
            continue;
        }
        let dst = to.join(rel);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        total += std::fs::copy(&src, &dst).map_err(|e| format!("{rel}: {e}"))?;
    }
    Ok(total)
}

impl Updater<'_> {
    fn path(&self, name: &str) -> PathBuf {
        self.user_data.join(name)
    }

    fn backup_dir(&self) -> PathBuf {
        self.user_data.join("updater").join("backup")
    }

    fn attempts(&self) -> Attempts {
        std::fs::read_to_string(self.user_data.join("updater").join("attempts.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    fn save_attempts(&self, a: &Attempts) {
        let dir = self.user_data.join("updater");
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("attempts.json"), serde_json::to_string(a).unwrap_or_default());
    }

    /// Проверка задания до любых действий.
    pub fn validate(&self, job: &UpdaterJob) -> Result<(), String> {
        let (Some(from), Some(to)) = (SemVer::parse(&job.from_version), SemVer::parse(&job.to_version)) else {
            return Err("версии в задании не разбираются".into());
        };
        match job.kind.as_str() {
            "update" if to > from => {}
            "rollback" if to < from => {
                if SemVer::parse(ROLLBACK_FLOOR).is_some_and(|f| to < f) {
                    return Err(format!("откат ниже {ROLLBACK_FLOOR} не допускается"));
                }
            }
            "update" | "rollback" => return Err("направление версии не совпадает с типом задания".into()),
            _ => return Err("неизвестный тип задания".into()),
        }
        let installer = Path::new(&job.installer);
        let name = installer.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        if !installer.is_absolute() || name != expected_installer_name(&job.to_version) {
            return Err("в задании не установщик Editor Helper этой версии".into());
        }
        if !is_install_dir(Path::new(&job.install_dir)) {
            return Err("папка установки не похожа на установку Editor Helper".into());
        }
        // Задание составлено для той версии, что стоит сейчас: иначе состояние спутано
        // (уже обновились, вручную поставили другую) и действовать по нему нельзя
        let installed = installed_version(Path::new(&job.install_dir)).unwrap_or_default();
        if SemVer::parse(&installed) != Some(from) {
            return Err(format!("установлена версия «{installed}», а задание — для {}", job.from_version));
        }
        Ok(())
    }

    /// Сумма и подпись релиза — прямо перед запуском, тем же ключом, что у приложения.
    pub fn verify(&self, job: &UpdaterJob) -> Result<(), String> {
        let path = Path::new(&job.installer);
        let actual = sha256_file(path)?;
        if !actual.eq_ignore_ascii_case(job.installer_sha256.trim()) {
            return Err("контрольная сумма установщика не совпала: файл изменён после проверки".into());
        }
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let keys: Vec<&str> = self.trusted_keys.iter().map(String::as_str).collect();
        match update_signature::verify(keys, &job.signature, &job.to_version, &actual, &name) {
            VerifyResult::Valid => Ok(()),
            VerifyResult::Invalid => Err("подпись установщика не совпала".into()),
            VerifyResult::Malformed => Err("подпись установщика повреждена".into()),
            VerifyResult::NoTrustedKeys => Err("нет ключей для проверки подписи".into()),
        }
    }

    fn result(&self, job: &UpdaterJob, status: &str, error: Option<String>, restored: bool) -> UpdaterResult {
        UpdaterResult {
            id: job.id.clone(),
            kind: job.kind.clone(),
            channel: job.channel.clone(),
            from_version: job.from_version.clone(),
            to_version: job.to_version.clone(),
            status: status.into(),
            error,
            restored,
            finished_at: self.platform.now(),
        }
    }

    /// Ждёт признака здоровья запущенной версии.
    fn healthy(&self, job: &UpdaterJob, app: &mut dyn Launched, since: i64) -> Result<(), String> {
        let timeout = job.health_timeout_seconds.clamp(20, 600) as i64;
        let start = self.platform.now();
        let has_marker = SemVer::parse(&job.to_version).zip(SemVer::parse(HEALTH_SINCE)).is_some_and(|(v, h)| v >= h);
        loop {
            if app.exited() {
                return Err("новая версия закрылась сразу после запуска".into());
            }
            let elapsed = self.platform.now() - start;
            if has_marker {
                let health = std::fs::read_to_string(self.path(HEALTH_FILE)).ok().and_then(|t| serde_json::from_str::<Health>(&t).ok());
                let fresh = health.as_ref().is_some_and(|h| {
                    SemVer::parse(&h.version).zip(SemVer::parse(&job.to_version)).is_some_and(|(a, b)| a == b) && h.healthy_at.is_some_and(|t| t >= since)
                });
                if fresh {
                    return Ok(());
                }
            } else if elapsed >= ALIVE_SECONDS as i64 {
                return Ok(());
            }
            if elapsed >= timeout {
                return Err(format!("новая версия не подтвердила запуск за {timeout} с"));
            }
            self.platform.sleep(Duration::from_millis(500));
        }
    }

    /// Возврат прежних файлов: убираются файлы новой версии, которых не было, и
    /// копируются обратно сохранённые. Трогаются только пути из манифестов.
    fn restore(&self, job: &UpdaterJob, saved: &[String]) -> Result<(), String> {
        let dir = Path::new(&job.install_dir);
        if let Some(now) = manifest_files(dir) {
            for rel in now.iter().filter(|r| !saved.contains(r)) {
                let _ = std::fs::remove_file(dir.join(rel));
            }
        }
        copy_listed(&self.backup_dir(), dir, saved)?;
        self.platform.set_registered_version(&job.from_version);
        Ok(())
    }

    /// Выполнить задание. Итог пишется в файл для приложения и возвращается.
    pub fn run(&self, job: &UpdaterJob) -> UpdaterResult {
        let since = self.platform.now();
        let mut attempts = self.attempts();
        let tries = attempts.0.get(&job.id).copied().unwrap_or(0);
        let result = if tries >= MAX_ATTEMPTS {
            self.result(job, "refused", Some(format!("задание уже выполнялось {tries} раза")), false)
        } else {
            attempts.0.insert(job.id.clone(), tries + 1);
            self.save_attempts(&attempts);
            self.execute(job, since)
        };
        (self.log)(&format!("{} {} {} → {}: {}{}", job.id, job.kind, job.from_version, job.to_version, result.status, result.error.as_deref().map(|e| format!(" ({e})")).unwrap_or_default()));
        let _ = std::fs::write(self.path(RESULT_FILE), serde_json::to_string_pretty(&result).unwrap_or_default());
        let _ = std::fs::remove_file(self.path(JOB_FILE));
        result
    }

    fn execute(&self, job: &UpdaterJob, since: i64) -> UpdaterResult {
        if let Err(e) = self.validate(job).and_then(|_| self.verify(job)) {
            return self.result(job, "refused", Some(e), false);
        }
        let dir = PathBuf::from(&job.install_dir);
        let exe = dir.join("EditorHelper.exe");
        if let Some(pid) = job.wait_pid {
            if !self.platform.wait_exit(pid, Duration::from_secs(30)) {
                return self.result(job, "failed", Some("приложение не закрылось, обновление не начато".into()), false);
            }
        }
        // Копия текущей установки: без неё не начинаем
        let Some(saved) = manifest_files(&dir) else { return self.result(job, "refused", Some("нет манифеста установки".into()), false) };
        let needed: u64 = saved.iter().filter_map(|r| std::fs::metadata(dir.join(r)).ok()).map(|m| m.len()).sum::<u64>() * 2;
        if self.platform.free_space(&self.user_data).is_some_and(|free| free < needed) {
            return self.result(job, "failed", Some("недостаточно места на диске для резервной копии".into()), false);
        }
        let backup = self.backup_dir();
        let _ = std::fs::remove_dir_all(&backup);
        if let Err(e) = copy_listed(&dir, &backup, &saved) {
            let _ = std::fs::remove_dir_all(&backup);
            return self.result(job, "failed", Some(format!("резервная копия не создана: {e}")), false);
        }
        (self.log)(&format!("копия {} файлов в {}", saved.len(), backup.display()));

        let code = self.platform.run_installer(Path::new(&job.installer), &dir, INSTALLER_TIMEOUT);
        if code != Ok(0) {
            let why = match code {
                Ok(c) => format!("установщик завершился с кодом {c}"),
                Err(e) => format!("установщик не запустился: {e}"),
            };
            let restored = self.restore(job, &saved).is_ok();
            let _ = self.platform.launch(&exe);
            return self.result(job, "failed", Some(why), restored);
        }
        match self.platform.launch(&exe) {
            Ok(mut app) => match self.healthy(job, app.as_mut(), since) {
                Ok(()) => self.result(job, "succeeded", None, false),
                Err(why) => {
                    app.kill();
                    self.platform.sleep(Duration::from_secs(1));
                    let restored = self.restore(job, &saved);
                    let _ = self.platform.launch(&exe);
                    self.result(job, "failed", Some(why), restored.is_ok())
                }
            },
            Err(e) => {
                let restored = self.restore(job, &saved).is_ok();
                let _ = self.platform.launch(&exe);
                self.result(job, "failed", Some(format!("новая версия не запустилась: {e}")), restored)
            }
        }
    }
}

#[cfg(test)]
mod tests;
