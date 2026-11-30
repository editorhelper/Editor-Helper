//! Движок установки на временных папках (перенос Setup/tests/EditorHelper.Setup.Tests).
//! Реестр — только тестовые ключи HKCU\Software\EditorHelperTests\<случайный>, ярлыки —
//! во временных папках; всё удаляется в конце.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use eh_setup::engine::{self, Engine, EngineOptions, InstallOptions, PayloadSource, UninstallerSource};
use eh_setup::manifest::Manifest;
use eh_setup::sys;
use eh_setup::uninstall::{UninstallOptions, Uninstaller};

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    target: PathBuf,
    uninstaller_src: PathBuf,
    reg_key: String,
}

impl Env {
    fn new() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let uninstaller_src = root.join("setup-bin");
        std::fs::create_dir_all(&uninstaller_src).unwrap();
        std::fs::write(uninstaller_src.join("EditorHelperSetup.exe"), "setup-exe").unwrap();
        std::fs::write(uninstaller_src.join("payload.lzma"), "must-not-be-copied").unwrap();
        let reg_key = format!(r"Software\EditorHelperTests\{:08x}", rand_u32());
        Env { target: root.join("app"), root, uninstaller_src, reg_key, _dir: dir }
    }

    fn payload(&self, name: &str, files: &[(&str, &str)]) -> PathBuf {
        let dir = self.root.join(format!("payload-{name}"));
        for (rel, content) in files {
            let p = dir.join(rel.replace('/', "\\"));
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, content).unwrap();
        }
        dir
    }

    fn engine(&self, payload: &Path, version: &str) -> Engine {
        self.engine_with(payload, version, None)
    }

    fn engine_with(&self, payload: &Path, version: &str, checkpoint: Option<engine::Checkpoint>) -> Engine {
        Engine::new(EngineOptions {
            payload: PayloadSource::Directory(payload.to_path_buf()),
            uninstaller: UninstallerSource::Directory(self.uninstaller_src.clone()),
            desktop_dir: Some(self.root.join("desktop")),
            start_menu_dir: Some(self.root.join("programs")),
            registry_key: self.reg_key.clone(),
            close_running_app: false,
            version: version.into(),
            required_files: vec!["EditorHelper.exe".into()],
            checkpoint,
            ..Default::default()
        })
    }

    fn options(&self, register: bool) -> InstallOptions {
        InstallOptions { folder: self.target.display().to_string(), desktop_shortcut: register, start_menu_shortcut: register, register }
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        sys::delete_registration(&self.reg_key);
    }
}

fn rand_u32() -> u32 {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    (t as u32) ^ std::process::id().rotate_left(16)
}

const V1: &[(&str, &str)] = &[
    ("EditorHelper.exe", "exe-v1"),
    ("EditorHelper.dll", "dll-v1"),
    ("Data/catalog.json", "catalog-v1"),
    ("lib/old-helper.dll", "old-helper"),
    ("lib/shared.dll", "shared"),
];
const V2: &[(&str, &str)] = &[
    ("EditorHelper.exe", "exe-v2"),
    ("EditorHelper.dll", "dll-v2"),
    ("Data/catalog.json", "catalog-v1"),
    ("lib/new-helper.dll", "new-helper"),
    ("lib/shared.dll", "shared"),
];

fn snapshot(folder: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                let rel = p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/").to_lowercase();
                out.insert(rel, eh_setup::manifest::hash_file(&p).unwrap().1);
            }
        }
    }
    walk(folder, folder, &mut out);
    out
}

fn no_leftovers(target: &Path) -> bool {
    !target.join(engine::STAGING_DIR).exists() && !target.join(engine::ROLLBACK_DIR).exists() && !target.join(engine::JOURNAL_FILE).exists()
}

fn read(target: &Path, rel: &str) -> String {
    std::fs::read_to_string(target.join(rel.replace('/', "\\"))).unwrap_or_default()
}

fn quiet() -> impl Fn(engine::Progress) {
    |_| {}
}

#[test]
fn clean_install_reinstall_and_repair() {
    let env = Env::new();
    let p1 = env.payload("v1", V1);
    let mut e = env.engine(&p1, "1.0.0");
    e.install(&env.options(false), &quiet()).unwrap();
    for (rel, content) in V1 {
        assert_eq!(read(&env.target, rel), *content, "{rel}");
    }
    assert!(env.target.join("uninstall").join("EditorHelperSetup.exe").is_file(), "деинсталлятор скопирован");
    assert!(!env.target.join("uninstall").join("payload.lzma").exists(), "payload в uninstall не попадает");
    assert!(no_leftovers(&env.target));
    assert_eq!(e.installed_folder.as_deref(), Some(env.target.as_path()));
    let m = Manifest::load(&env.target).unwrap();
    assert_eq!(m.version, "1.0.0");
    assert_eq!(m.files.len(), V1.len() + 1, "все файлы и деинсталлятор");
    for f in &m.files {
        assert_eq!(eh_setup::manifest::hash_file(&env.target.join(&f.path)).unwrap().1, f.sha256, "{}", f.path);
    }

    // Повтор даёт тот же результат и чинит удалённые/испорченные файлы
    let first = snapshot(&env.target);
    env.engine(&p1, "1.0.0").install(&env.options(false), &quiet()).unwrap();
    assert_eq!(snapshot(&env.target), first);
    std::fs::remove_file(env.target.join("lib").join("shared.dll")).unwrap();
    std::fs::write(env.target.join("EditorHelper.exe"), "broken").unwrap();
    env.engine(&p1, "1.0.0").install(&env.options(false), &quiet()).unwrap();
    assert_eq!(snapshot(&env.target), first, "повтор чинит установку");
    assert!(no_leftovers(&env.target));
}

#[test]
fn upgrade_downgrade_keep_user_files() {
    let env = Env::new();
    let (p1, p2) = (env.payload("v1", V1), env.payload("v2", V2));
    env.engine(&p1, "1.0.0").install(&env.options(false), &quiet()).unwrap();
    std::fs::write(env.target.join("my-notes.txt"), "свои заметки").unwrap();
    let user_data = env.root.join("LocalAppData").join("EditorHelper");
    std::fs::create_dir_all(&user_data).unwrap();
    std::fs::write(user_data.join("settings.json"), r#"{"lang":"ru"}"#).unwrap();

    env.engine(&p2, "1.1.0").install(&env.options(false), &quiet()).unwrap();
    assert_eq!((read(&env.target, "EditorHelper.exe"), read(&env.target, "EditorHelper.dll")), ("exe-v2".into(), "dll-v2".into()));
    assert_eq!(read(&env.target, "lib/new-helper.dll"), "new-helper");
    assert!(!env.target.join("lib").join("old-helper.dll").exists(), "файлы, убранные в новой версии, исчезли");
    assert_eq!(read(&env.target, "lib/shared.dll"), "shared");
    assert_eq!(read(&env.target, "my-notes.txt"), "свои заметки", "чужие файлы в папке не трогаются");
    assert_eq!(Manifest::load(&env.target).unwrap().version, "1.1.0");
    assert!(no_leftovers(&env.target));

    env.engine(&p1, "1.0.0").install(&env.options(false), &quiet()).unwrap();
    assert_eq!(read(&env.target, "EditorHelper.exe"), "exe-v1", "даунгрейд тем же механизмом");
    assert!(!env.target.join("lib").join("new-helper.dll").exists());
    assert_eq!(std::fs::read_to_string(user_data.join("settings.json")).unwrap(), r#"{"lang":"ru"}"#);

    // Rust-сборка (один exe) поверх C#-подобной установки: старые dll уходят целиком
    let rust = env.payload("rust", &[("EditorHelper.exe", "rust-exe")]);
    env.engine(&rust, "0.0.3").install(&env.options(false), &quiet()).unwrap();
    let left: Vec<String> = snapshot(&env.target).into_keys().collect();
    assert_eq!(
        left,
        ["editorhelper.exe", "my-notes.txt", "uninstall/editorhelpersetup.exe", "uninstall/install-manifest.json"],
        "от прошлой версии ничего не осталось"
    );
}

#[test]
fn failure_at_every_step_restores_previous_version() {
    let env = Env::new();
    let (p1, p2) = (env.payload("v1", V1), env.payload("v2", V2));
    env.engine(&p1, "1.0.0").install(&env.options(true), &quiet()).unwrap();
    assert_eq!(sys::registered_version(&env.reg_key).as_deref(), Some("1.0.0"));
    // Ярлыки созданы настоящим ShellLink и указывают на приложение
    let lnk = env.root.join("desktop").join("Editor Helper.lnk");
    assert_eq!(
        sys::shortcut_target(&lnk).map(|p| p.to_string_lossy().to_lowercase()),
        Some(env.target.join("EditorHelper.exe").to_string_lossy().to_lowercase())
    );
    assert!(sys::shortcut_target(&env.root.join("programs").join("Editor Helper").join("Удалить Editor Helper.lnk"))
        .is_some_and(|p| p.ends_with("uninstall\\EditorHelperSetup.exe")));
    let before = snapshot(&env.target);

    // Пробный прогон собирает все контрольные точки
    let points = Arc::new(Mutex::new(vec![]));
    let rec = points.clone();
    let probe = env.engine_with(
        &p2,
        "1.1.0",
        Some(Box::new(move |p| {
            rec.lock().unwrap().push(p.to_string());
            Err("stop".into())
        })),
    );
    drop(probe);
    let all_points = {
        let rec = points.clone();
        let mut e = env.engine_with(
            &p2,
            "1.1.0",
            Some(Box::new(move |p| {
                rec.lock().unwrap().push(p.to_string());
                Ok(())
            })),
        );
        // На копии, чтобы не испортить исходное состояние
        let copy = Env::new();
        let mut opts = copy.options(false);
        opts.folder = copy.target.display().to_string();
        e.install(&opts, &quiet()).unwrap();
        points.lock().unwrap().clone()
    };
    assert!(all_points.len() >= 8 && all_points.contains(&"staged".to_string()) && all_points.iter().any(|p| p.starts_with("placing:")), "{all_points:?}");

    for point in &all_points {
        let stop_at = point.clone();
        let mut e = env.engine_with(&p2, "1.1.0", Some(Box::new(move |p| if p == stop_at { Err(format!("сбой в {p}")) } else { Ok(()) })));
        let err = e.install(&env.options(true), &quiet()).expect_err(point);
        assert!(err.previous_restored, "[{point}] прежняя версия возвращена");
        assert_eq!(snapshot(&env.target), before, "[{point}] файлы как до установки");
        assert!(no_leftovers(&env.target), "[{point}] без служебных папок");
        assert_eq!(sys::registered_version(&env.reg_key).as_deref(), Some("1.0.0"), "[{point}] реестр описывает прежнюю версию");
        assert!(err.message.contains("Прежняя версия возвращена"), "[{point}] {}", err.message);
    }

    // Неудачная первая установка не оставляет ничего
    let fresh = Env::new();
    let mut e = fresh.engine_with(&p1, "1.0.0", Some(Box::new(|p| if p == "registered" { Err("сбой".into()) } else { Ok(()) })));
    assert!(e.install(&fresh.options(true), &quiet()).is_err());
    assert!(snapshot(&fresh.target).is_empty(), "{:?}", snapshot(&fresh.target));
    assert_eq!(sys::registered_version(&fresh.reg_key), None);
    assert!(!fresh.root.join("desktop").join("Editor Helper.lnk").exists(), "созданные ярлыки убраны");
    assert!(no_leftovers(&fresh.target));
}

#[test]
fn crash_mid_install_is_recovered_on_next_run() {
    let env = Env::new();
    let (p1, p2) = (env.payload("v1", V1), env.payload("v2", V2));
    env.engine(&p1, "1.0.0").install(&env.options(false), &quiet()).unwrap();
    let before = snapshot(&env.target);

    for point in ["backed-up", "placing:EditorHelper.dll", "placing:lib/shared.dll", "committed"] {
        // «Убитый» установщик: состояние папки в момент точки копируется как есть
        let crashed = env.root.join(format!("crash-{}", point.replace([':', '/'], "_")));
        let target = env.target.clone();
        let dest = crashed.clone();
        let stop = point.to_string();
        let mut e = env.engine_with(
            &p2,
            "1.1.0",
            Some(Box::new(move |p| {
                if p == stop {
                    copy_tree(&target, &dest);
                    return Err("killed".into());
                }
                Ok(())
            })),
        );
        let _ = e.install(&env.options(false), &quiet());
        assert!(crashed.join(engine::JOURNAL_FILE).is_file(), "[{point}] журнал на месте");
        engine::recover_incomplete(&crashed);
        assert_eq!(snapshot(&crashed), before, "[{point}] восстановлена прежняя версия");
        assert!(no_leftovers(&crashed));
        // И установка поверх восстановленного состояния проходит до конца
        let mut e = env.engine(&p2, "1.1.0");
        let mut o = env.options(false);
        o.folder = crashed.display().to_string();
        e.install(&o, &quiet()).unwrap();
        assert_eq!(read(&crashed, "EditorHelper.exe"), "exe-v2");
        assert!(!crashed.join("lib").join("old-helper.dll").exists() && no_leftovers(&crashed));
    }
}

#[test]
fn broken_payload_and_bad_folders_are_refused_cleanly() {
    let env = Env::new();
    let p1 = env.payload("v1", V1);
    env.engine(&p1, "1.0.0").install(&env.options(false), &quiet()).unwrap();
    let before = snapshot(&env.target);

    let broken = env.payload("broken", &[("EditorHelper.dll", "x")]);
    let err = env.engine(&broken, "2.0").install(&env.options(false), &quiet()).unwrap_err();
    assert!(err.message.contains("EditorHelper.exe") && err.previous_restored, "{}", err.message);
    assert_eq!(snapshot(&env.target), before);
    assert!(no_leftovers(&env.target));

    let missing = env.root.join("nope");
    assert!(env.engine(&missing, "2.0").install(&env.options(false), &quiet()).is_err());
    assert_eq!(snapshot(&env.target), before);

    let mut o = env.options(false);
    for (folder, expect) in [("", "Не указана"), (r"C:\", "корень диска")] {
        o.folder = folder.into();
        let e = env.engine(&p1, "1.0.0").install(&o, &quiet()).unwrap_err();
        assert!(e.message.contains(expect), "{folder}: {}", e.message);
    }
    let win = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    o.folder = format!(r"{win}\EditorHelperTest");
    assert!(env.engine(&p1, "1.0.0").install(&o, &quiet()).unwrap_err().message.contains("системную папку"));
    assert!(!Path::new(&o.folder).exists());
}

#[cfg(windows)]
#[test]
fn locked_file_during_upgrade_rolls_back() {
    use std::os::windows::fs::OpenOptionsExt;
    let env = Env::new();
    let (p1, p2) = (env.payload("v1", V1), env.payload("v2", V2));
    env.engine(&p1, "1.0.0").install(&env.options(true), &quiet()).unwrap();
    let before = snapshot(&env.target);
    {
        // Файл открыт без общего доступа (как запущенная программа держит свою dll)
        let _lock = std::fs::OpenOptions::new().read(true).share_mode(0).open(env.target.join("EditorHelper.dll")).unwrap();
        let err = env.engine(&p2, "1.1.0").install(&env.options(true), &quiet()).unwrap_err();
        assert!(err.previous_restored, "{}", err.message);
    }
    assert_eq!(snapshot(&env.target), before, "прежняя версия на месте");
    assert_eq!(sys::registered_version(&env.reg_key).as_deref(), Some("1.0.0"));
    env.engine(&p2, "1.1.0").install(&env.options(true), &quiet()).unwrap();
    assert_eq!(read(&env.target, "EditorHelper.dll"), "dll-v2");
    assert_eq!(sys::registered_version(&env.reg_key).as_deref(), Some("1.1.0"));
}

#[test]
fn repeated_cycles_stay_consistent() {
    let env = Env::new();
    let (p1, p2) = (env.payload("v1", V1), env.payload("v2", V2));
    for i in 0..6 {
        let (p, files, v) = if i % 2 == 0 { (&p1, V1, "1.0.0") } else { (&p2, V2, "1.1.0") };
        env.engine(p, v).install(&env.options(false), &quiet()).unwrap();
        let mut expected: Vec<String> = files.iter().map(|(r, _)| r.to_lowercase()).collect();
        expected.extend(["uninstall/editorhelpersetup.exe".into(), "uninstall/install-manifest.json".into()]);
        expected.sort();
        assert_eq!(snapshot(&env.target).into_keys().collect::<Vec<_>>(), expected, "цикл {i}");
    }
}

#[test]
fn uninstall_removes_only_installed_files() {
    let env = Env::new();
    let p1 = env.payload("v1", V1);
    env.engine(&p1, "1.0.0").install(&env.options(true), &quiet()).unwrap();
    std::fs::write(env.target.join("Data").join("my.json"), "моё").unwrap();
    let u = Uninstaller::new(UninstallOptions {
        registry_key: env.reg_key.clone(),
        close_running_app: false,
        desktop_dir: Some(env.root.join("desktop")),
        start_menu_dir: Some(env.root.join("programs")),
        schedule_self_delete: false,
        ..Default::default()
    });
    assert_eq!(u.find_install().as_deref(), Some(env.target.as_path()));
    let r = u.uninstall(Some(&env.target), &quiet());
    assert!(r.failed.is_empty() && r.removed == V1.len(), "{r:?}");
    let left: Vec<String> = snapshot(&env.target).into_keys().collect();
    assert_eq!(left, ["data/my.json", "uninstall/editorhelpersetup.exe", "uninstall/install-manifest.json"], "чужой файл остался, свои ушли");
    assert!(!env.target.join("lib").exists(), "пустые папки убраны");
    assert_eq!(sys::registered_version(&env.reg_key), None);
    assert!(!env.root.join("desktop").join("Editor Helper.lnk").exists());
    assert!(!env.root.join("programs").join("Editor Helper").exists());
}

/// Rust читает настоящий C#-дистрибутив (тот же формат хвоста и payload).
#[test]
fn reads_real_csharp_distribution() {
    let dist = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../Setup/output/EditorHelper-Setup-0.0.2-beta.exe");
    if !dist.is_file() {
        eprintln!("нет {}: пропуск", dist.display());
        return;
    }
    let e = Engine::new(EngineOptions {
        payload: PayloadSource::Embedded(dist.clone()),
        required_files: vec!["EditorHelper.exe".into(), "EditorHelper.dll".into()],
        ..Default::default()
    });
    let entries = e.verify_embedded().expect("C#-дистрибутив проверен Rust-кодом");
    assert!(entries.len() > 50, "{}", entries.len());
    let dir = tempfile::tempdir().unwrap();
    let loc = eh_setup::embedded::find(&dist).unwrap().unwrap();
    let out = eh_setup::payload::extract(eh_setup::embedded::open(&loc).unwrap(), dir.path(), |_| {}).unwrap();
    assert_eq!(out.len(), entries.len());
    let exe = std::fs::read(dir.path().join("EditorHelper.exe")).unwrap();
    assert_eq!(&exe[..2], b"MZ", "распакован настоящий exe");
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let dest = to.join(e.file_name());
        if e.path().is_dir() {
            copy_tree(&e.path(), &dest);
        } else {
            std::fs::copy(e.path(), dest).unwrap();
        }
    }
}
