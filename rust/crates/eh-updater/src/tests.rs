//! Обновлятор на подменённой системе: установщик и приложение — замыкания, время идёт
//! только во сне. Проверяются все исходы: успех, сбой установщика, версия не
//! запускается или падает, подмена файла, чужая папка, петля попыток, нет места.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use super::*;
use eh_shared::update_signature::{generate_key, public_key_to_pem, sign};

#[derive(Clone, Copy, PartialEq, Debug)]
enum AppBehaviour {
    Healthy,
    NeverHealthy,
    Crashes,
}

struct Fake {
    now: Cell<i64>,
    installer_code: Cell<i32>,
    app: Cell<AppBehaviour>,
    pid_exits: Cell<bool>,
    free: Cell<Option<u64>>,
    user_data: std::path::PathBuf,
    installs: Cell<u32>,
    launches: RefCell<Vec<String>>,
    registered: RefCell<Option<String>>,
    new_version: String,
}

struct FakeApp {
    behaviour: AppBehaviour,
    user_data: std::path::PathBuf,
    version: String,
    now: Rc<Cell<i64>>,
    started: i64,
    killed: bool,
}

impl Launched for FakeApp {
    fn exited(&mut self) -> bool {
        if self.behaviour == AppBehaviour::Healthy && self.now.get() >= self.started + 3 {
            let h = Health { version: self.version.clone(), pid: 1, started_at: self.started, healthy_at: Some(self.now.get()) };
            std::fs::write(self.user_data.join(HEALTH_FILE), serde_json::to_string(&h).unwrap()).unwrap();
        }
        self.killed || self.behaviour == AppBehaviour::Crashes
    }
    fn kill(&mut self) {
        self.killed = true;
    }
}

thread_local! {
    static CLOCK: Rc<Cell<i64>> = Rc::new(Cell::new(1_000_000));
}

impl Platform for Fake {
    fn wait_exit(&self, _pid: u32, _t: Duration) -> bool {
        self.pid_exits.get()
    }
    fn run_installer(&self, _installer: &Path, dir: &Path, _t: Duration) -> Result<i32, String> {
        self.installs.set(self.installs.get() + 1);
        // Установщик пишет новую версию и новый файл, затем возвращает свой код
        std::fs::write(dir.join("EditorHelper.exe"), format!("app {}", self.new_version)).unwrap();
        std::fs::write(dir.join("new.dll"), b"new").unwrap();
        write_manifest(dir, &self.new_version, &["EditorHelper.exe", "new.dll"]);
        Ok(self.installer_code.get())
    }
    fn launch(&self, exe: &Path) -> Result<Box<dyn Launched>, String> {
        let content = std::fs::read_to_string(exe).unwrap_or_default();
        self.launches.borrow_mut().push(content.clone());
        let version = content.trim_start_matches("app ").to_string();
        Ok(Box::new(FakeApp {
            behaviour: if version == self.new_version { self.app.get() } else { AppBehaviour::Healthy },
            user_data: self.user_data.clone(),
            version,
            now: CLOCK.with(|c| c.clone()),
            started: self.now(),
            killed: false,
        }))
    }
    fn set_registered_version(&self, v: &str) {
        *self.registered.borrow_mut() = Some(v.into());
    }
    fn free_space(&self, _p: &Path) -> Option<u64> {
        self.free.get()
    }
    fn sleep(&self, d: Duration) {
        CLOCK.with(|c| c.set(c.get() + d.as_secs().max(1) as i64));
        self.now.set(CLOCK.with(|c| c.get()));
    }
    fn now(&self) -> i64 {
        CLOCK.with(|c| c.get())
    }
}

fn write_manifest(dir: &Path, version: &str, files: &[&str]) {
    std::fs::create_dir_all(dir.join("uninstall")).unwrap();
    let list: Vec<_> = files.iter().map(|f| serde_json::json!({ "Path": f, "Size": 1, "Sha256": "" })).collect();
    std::fs::write(dir.join(MANIFEST), serde_json::json!({ "Version": version, "Files": list }).to_string()).unwrap();
}

struct Stand {
    _dir: tempfile::TempDir,
    install: std::path::PathBuf,
    fake: Fake,
    keys: Vec<String>,
    job: UpdaterJob,
}

/// Установлена `from`, скачан подписанный установщик `to`.
fn stand(kind: &str, from: &str, to: &str) -> Stand {
    let dir = tempfile::tempdir().unwrap();
    let install = dir.path().join("Editor Helper");
    let user_data = dir.path().join("data");
    std::fs::create_dir_all(&install).unwrap();
    std::fs::create_dir_all(&user_data).unwrap();
    std::fs::write(install.join("EditorHelper.exe"), format!("app {from}")).unwrap();
    std::fs::write(install.join("old.dll"), b"old").unwrap();
    write_manifest(&install, from, &["EditorHelper.exe", "old.dll"]);
    let name = expected_installer_name(to);
    let installer = dir.path().join(&name);
    std::fs::write(&installer, format!("setup {to}")).unwrap();
    let sha = sha256_file(&installer).unwrap();
    let key = generate_key();
    let signature = sign(&key, to, &sha, &name);
    let keys = vec![public_key_to_pem(key.verifying_key()).unwrap()];
    let job = UpdaterJob {
        id: format!("{kind}:{to}"),
        kind: kind.into(),
        channel: "beta".into(),
        from_version: from.into(),
        to_version: to.into(),
        installer: installer.display().to_string(),
        installer_sha256: sha,
        signature,
        install_dir: install.display().to_string(),
        wait_pid: Some(42),
        health_timeout_seconds: 60,
        created_at: 0,
    };
    let fake = Fake {
        now: Cell::new(0),
        installer_code: Cell::new(0),
        app: Cell::new(AppBehaviour::Healthy),
        pid_exits: Cell::new(true),
        free: Cell::new(Some(u64::MAX)),
        user_data,
        installs: Cell::new(0),
        launches: RefCell::new(vec![]),
        registered: RefCell::new(None),
        new_version: to.into(),
    };
    Stand { _dir: dir, install, fake, keys, job }
}

impl Stand {
    fn run(&self) -> UpdaterResult {
        let u = Updater { user_data: self.fake.user_data.clone(), trusted_keys: self.keys.clone(), platform: &self.fake, log: Box::new(|_| {}) };
        u.run(&self.job)
    }
    fn exe(&self) -> String {
        std::fs::read_to_string(self.install.join("EditorHelper.exe")).unwrap()
    }
}

#[test]
fn update_succeeds_when_new_version_reports_health() {
    let s = stand("update", "0.6.0-beta.12", "0.6.0-beta.13");
    let r = s.run();
    assert_eq!((r.status.as_str(), r.restored), ("succeeded", false), "{r:?}");
    assert_eq!(s.exe(), "app 0.6.0-beta.13");
    // Итог для приложения записан, задание убрано
    let saved: UpdaterResult = serde_json::from_str(&std::fs::read_to_string(s.fake.user_data.join(RESULT_FILE)).unwrap()).unwrap();
    assert_eq!(saved.status, "succeeded");
}

#[test]
fn rollback_to_old_version_without_health_marker_counts_alive_process() {
    // Целевая версия старше признака здоровья: достаточно, что процесс не упал
    let s = stand("rollback", "0.6.0-beta.12", "0.6.0-beta.11");
    s.fake.app.set(AppBehaviour::NeverHealthy);
    let r = s.run();
    assert_eq!(r.status, "succeeded", "{r:?}");
    assert_eq!(s.exe(), "app 0.6.0-beta.11");
}

#[test]
fn failed_installer_restores_previous_files() {
    let s = stand("update", "0.6.0-beta.12", "0.6.0-beta.13");
    s.fake.installer_code.set(1);
    let r = s.run();
    assert_eq!((r.status.as_str(), r.restored), ("failed", true), "{r:?}");
    assert_eq!(s.exe(), "app 0.6.0-beta.12");
    assert!(s.install.join("old.dll").exists() && !s.install.join("new.dll").exists(), "файлы новой версии убраны");
    assert_eq!(s.fake.registered.borrow().as_deref(), Some("0.6.0-beta.12"));
    assert_eq!(s.fake.launches.borrow().last().map(String::as_str), Some("app 0.6.0-beta.12"), "запущена прежняя версия");
}

#[test]
fn version_that_never_starts_is_rolled_back_to_previous() {
    for behaviour in [AppBehaviour::NeverHealthy, AppBehaviour::Crashes] {
        let s = stand("update", "0.6.0-beta.12", "0.6.0-beta.13");
        s.fake.app.set(behaviour);
        let r = s.run();
        assert_eq!((r.status.as_str(), r.restored), ("failed", true), "{behaviour:?}: {r:?}");
        assert_eq!(s.exe(), "app 0.6.0-beta.12", "{behaviour:?}");
        assert!(!s.install.join("new.dll").exists());
        assert_eq!(s.fake.launches.borrow().last().map(String::as_str), Some("app 0.6.0-beta.12"));
    }
}

#[test]
fn tampered_or_unsigned_installer_is_never_run() {
    let s = stand("update", "0.6.0-beta.12", "0.6.0-beta.13");
    std::fs::write(&s.job.installer, b"evil payload").unwrap();
    let r = s.run();
    assert_eq!(r.status, "refused");
    assert!(r.error.unwrap().contains("контрольная сумма"));
    assert_eq!(s.fake.installs.get(), 0, "подменённый файл не запускался");
    assert_eq!(s.exe(), "app 0.6.0-beta.12");

    let mut s = stand("update", "0.6.0-beta.12", "0.6.0-beta.13");
    s.keys = vec![public_key_to_pem(generate_key().verifying_key()).unwrap()];
    let r = s.run();
    assert_eq!(r.status, "refused");
    assert!(r.error.unwrap().contains("подпись"));
    assert_eq!(s.fake.installs.get(), 0);
}

#[test]
fn wrong_job_is_refused_before_touching_anything() {
    // Откат ниже пола, «откат» вверх, чужой установщик, чужая папка
    let mut s = stand("rollback", "0.6.0-beta.12", "0.6.0-beta.11");
    s.job.to_version = "0.5.3".into();
    assert_eq!(s.run().status, "refused");
    let mut s = stand("rollback", "0.6.0-beta.12", "0.6.0-beta.13");
    s.job.kind = "rollback".into();
    assert_eq!(s.run().status, "refused");
    let mut s = stand("update", "0.6.0-beta.12", "0.6.0-beta.13");
    s.job.installer = s.job.installer.replace("EditorHelper-Setup", "Other-Setup");
    assert_eq!(s.run().status, "refused");
    let s = stand("update", "0.6.0-beta.12", "0.6.0-beta.13");
    std::fs::remove_file(s.install.join(MANIFEST)).unwrap();
    assert_eq!(s.run().status, "refused");
    assert_eq!(s.fake.installs.get(), 0);
    let mut s = stand("update", "0.6.0-beta.12", "0.6.0-beta.13");
    s.job.install_dir = std::env::temp_dir().display().to_string();
    assert_eq!(s.run().status, "refused");
}

#[test]
fn job_for_another_installed_version_is_refused() {
    // Уже стоит другая версия (обновились вручную): старое задание не выполняется
    let s = stand("rollback", "0.6.0-beta.12", "0.6.0-beta.11");
    write_manifest(&s.install, "0.6.0-beta.13", &["EditorHelper.exe", "old.dll"]);
    let r = s.run();
    assert_eq!(r.status, "refused", "{r:?}");
    assert!(r.error.unwrap().contains("установлена версия"));
    assert_eq!(s.fake.installs.get(), 0);
}

#[test]
fn same_job_is_not_retried_forever() {
    let s = stand("update", "0.6.0-beta.12", "0.6.0-beta.13");
    s.fake.installer_code.set(1);
    assert_eq!(s.run().status, "failed");
    assert_eq!(s.run().status, "failed");
    let third = s.run();
    assert_eq!(third.status, "refused", "{third:?}");
    assert_eq!(s.fake.installs.get(), 2);
}

#[test]
fn no_space_or_app_still_running_changes_nothing() {
    let s = stand("update", "0.6.0-beta.12", "0.6.0-beta.13");
    s.fake.free.set(Some(10));
    let r = s.run();
    assert_eq!(r.status, "failed");
    assert!(r.error.unwrap().contains("места"));
    assert_eq!((s.fake.installs.get(), s.exe().as_str()), (0, "app 0.6.0-beta.12"));
    let s = stand("update", "0.6.0-beta.12", "0.6.0-beta.13");
    s.fake.pid_exits.set(false);
    assert_eq!(s.run().status, "failed");
    assert_eq!(s.fake.installs.get(), 0);
}

#[test]
fn unsafe_manifest_paths_are_ignored() {
    assert!(is_safe_relative("uninstall/install-manifest.json") && is_safe_relative("EditorHelper.exe"));
    for bad in ["../x", "C:/Windows/x", "/etc", "a/../../b", "", "\\\\server\\share"] {
        assert!(!is_safe_relative(bad), "{bad}");
    }
}
