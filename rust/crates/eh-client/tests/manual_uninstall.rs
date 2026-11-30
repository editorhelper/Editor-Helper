//! Ручное удаление на специально созданной тестовой программе: папка, ярлыки и данные во
//! временной папке, своя запись HKCU `...\Uninstall\EHManualTest-<pid>` (убирается в конце
//! в любом случае). Настоящие программы и их записи не трогаются.
#![cfg(windows)]

use std::path::{Path, PathBuf};

use eh_client::install::manual_uninstall::{self as manual, Env, RegistryKey, Selection};
use winreg::enums::HKEY_CURRENT_USER;

const UNINSTALL: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";

/// Тестовая запись в реестре: удаляется при выходе из теста, даже после паники.
struct TestEntry(String);

impl Drop for TestEntry {
    fn drop(&mut self) {
        let hkcu = winreg::RegKey::predef(HKEY_CURRENT_USER);
        if let Ok(parent) = hkcu.open_subkey_with_flags(UNINSTALL, winreg::enums::KEY_ALL_ACCESS) {
            let _ = parent.delete_subkey_all(&self.0);
        }
    }
}

fn key_present(name: &str) -> bool {
    winreg::RegKey::predef(HKEY_CURRENT_USER).open_subkey(format!(r"{UNINSTALL}\{name}")).is_ok()
}

/// Настоящий ярлык, созданный оболочкой Windows (а не собранный вручную).
fn shortcut(lnk: &Path, target: &Path) {
    std::fs::create_dir_all(lnk.parent().unwrap()).unwrap();
    let script = format!(
        "$s=(New-Object -ComObject WScript.Shell).CreateShortcut('{}'); $s.TargetPath='{}'; $s.Save()",
        lnk.display().to_string().replace('\'', "''"),
        target.display().to_string().replace('\'', "''")
    );
    let ok = std::process::Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-Command", &script]).status().unwrap().success();
    assert!(ok && lnk.is_file(), "ярлык не создан");
}

struct Fixture {
    _tmp: tempfile::TempDir,
    _entry: TestEntry,
    key: String,
    app: PathBuf,
    env: Env,
    desktop_lnk: PathBuf,
    menu_dir: PathBuf,
    data: PathBuf,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    // Кириллица в пути — ярлыки и reg.exe должны с ней справляться
    let app = root.join("Программы").join("EHManualTest");
    std::fs::create_dir_all(app.join("plugins")).unwrap();
    std::fs::write(app.join("EHManualTest.exe"), b"MZ test").unwrap();
    std::fs::write(app.join("plugins").join("x.dll"), b"MZ dll").unwrap();
    std::fs::write(app.join("readme.txt"), b"hello").unwrap();
    let desktop = root.join("Desktop");
    let programs = root.join("Programs");
    let menu_dir = programs.join("EH Manual Test");
    let desktop_lnk = desktop.join("EH Manual Test.lnk");
    shortcut(&desktop_lnk, &app.join("EHManualTest.exe"));
    shortcut(&menu_dir.join("EH Manual Test.lnk"), &app.join("EHManualTest.exe"));
    // Чужой ярлык рядом — не должен попасть в перечень
    let other = root.join("Other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("other.exe"), b"MZ").unwrap();
    shortcut(&desktop.join("Other.lnk"), &other.join("other.exe"));
    let roaming = root.join("Roaming");
    let data = roaming.join("EHManualTest");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("settings.json"), b"{}").unwrap();

    // Тесты идут параллельно: у каждого своя запись
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let key = format!("EHManualTest-{}-{}", std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let entry = TestEntry(key.clone());
    let (k, _) = winreg::RegKey::predef(HKEY_CURRENT_USER).create_subkey(format!(r"{UNINSTALL}\{key}")).unwrap();
    k.set_value("DisplayName", &format!("EH Manual Test {}", std::process::id())).unwrap();
    k.set_value("DisplayVersion", &"1.0").unwrap();
    k.set_value("InstallLocation", &app.display().to_string()).unwrap();
    // Деинсталлятора нет — тот самый случай, когда нужно ручное удаление
    k.set_value("UninstallString", &format!("\"{}\" /S", app.join("unins000.exe").display())).unwrap();
    k.set_value("DisplayIcon", &format!("{},0", app.join("EHManualTest.exe").display())).unwrap();

    let env = Env {
        protected: vec![root.clone(), desktop.clone(), programs.clone(), roaming.clone()],
        own: vec![root.join("EditorHelper")],
        system: vec![std::env::var("SystemRoot").unwrap().into()],
        machine_only: vec![],
        shortcut_dirs: vec![desktop, programs],
        user_dirs: vec![roaming],
        backups: root.join("EditorHelper").join("Backups"),
        product_keys: None,
    };
    Fixture { _tmp: tmp, _entry: entry, key, app, env, desktop_lnk, menu_dir, data }
}

fn our_entry(key: &str) -> eh_client::platform::registry::UninstallEntry {
    eh_client::platform::registry::uninstall_details().into_iter().find(|e| e.key == key && e.per_user).expect("тестовая запись читается из реестра")
}

#[test]
fn manual_uninstall_of_a_test_program() {
    let f = fixture();
    let entries = eh_client::platform::registry::uninstall_details();
    let entry = our_entry(&f.key);
    assert!(!entry.view32 && entry.per_user);

    // План: папка, запись, оба своих ярлыка (чужой — нет), данные пользователя остаются
    let plan = manual::plan(&entry, &entries, &f.env).unwrap();
    let folder = plan.folder.as_ref().expect("папка в перечне");
    assert_eq!((folder.files, folder.bytes), (3, 18), "{folder:?}");
    assert_eq!(plan.shortcuts.len(), 2, "{:?}", plan.shortcuts);
    assert!(plan.shortcuts.iter().all(|s| !s.ends_with("Other.lnk")));
    assert_eq!(plan.kept, vec![f.data.clone()]);
    assert_eq!(plan.entry, Some(RegistryKey { machine: false, view32: false, name: f.key.clone() }));
    assert_eq!(plan.user_content, vec![f.app.join("plugins")], "папка plugins — пользовательская");

    let all = Selection { folder: true, registry: true, shortcuts: true, user_content: true };

    // 1. Программа запущена: ничего не удаляется, пустая копия не остаётся
    let job = plan.job(all, &f.env).unwrap();
    manual::validate(&job, &entries, &f.env).unwrap();
    let busy = manual::execute(&job, &f.env, &[f.app.join("EHManualTest.exe")]);
    assert!(!busy.ok() && busy.removed.is_empty(), "{busy:?}");
    assert!(busy.failed[0].contains("EHManualTest.exe"), "{busy:?}");
    assert_eq!(busy.skipped.len(), 2, "ярлыки и запись не тронуты: {busy:?}");
    assert!(f.app.is_dir() && key_present(&f.key) && f.desktop_lnk.is_file());
    assert!(!job.backup.exists(), "пустая резервная копия убрана");

    // 2. Задание, подменённое после подтверждения, не проходит проверку
    let mut forged = plan.job(all, &f.env).unwrap();
    forged.folder = Some(f.app.parent().unwrap().to_path_buf());
    assert!(manual::validate(&forged, &entries, &f.env).unwrap_err().contains("не совпадает"));
    let mut forged = plan.job(all, &f.env).unwrap();
    forged.shortcuts.push(f.desktop_lnk.with_file_name("Other.lnk"));
    assert!(manual::validate(&forged, &entries, &f.env).is_err(), "чужой ярлык");
    let mut forged = plan.job(all, &f.env).unwrap();
    forged.backup = f.app.join("Backups").join("x");
    assert!(manual::validate(&forged, &entries, &f.env).is_err(), "копия внутри удаляемой папки");

    // 3. Всё отмечено, программа закрыта
    let job = plan.job(all, &f.env).unwrap();
    manual::validate(&job, &entries, &f.env).unwrap();
    let report = manual::execute(&job, &f.env, &[]);
    assert!(report.ok(), "{report:?}");
    assert_eq!(report.removed.len(), 4, "папка, два ярлыка, запись: {report:?}");
    assert!(!f.app.exists(), "папка удалена");
    assert!(!key_present(&f.key), "запись удалена");
    assert!(!f.desktop_lnk.exists() && !f.menu_dir.exists(), "ярлыки и пустая папка меню удалены");
    assert!(f.desktop_lnk.with_file_name("Other.lnk").is_file(), "чужой ярлык на месте");
    assert!(f.data.join("settings.json").is_file(), "данные пользователя на месте");
    assert_eq!(report.kept, vec![f.data.display().to_string()]);

    // Резервная копия полная, и по ней всё возвращается
    let backup = report.backup.clone().unwrap();
    let saved = backup.join("files").join("EHManualTest");
    assert!(saved.join("EHManualTest.exe").is_file() && saved.join("plugins").join("x.dll").is_file());
    assert_eq!(std::fs::read_dir(backup.join("shortcuts")).unwrap().count(), 2);
    assert!(backup.join("README.txt").is_file());
    let reg_file = backup.join("registry.reg");
    let ok = std::process::Command::new("reg").arg("import").arg(&reg_file).status().unwrap().success();
    assert!(ok && key_present(&f.key), "запись возвращается из registry.reg");
    // Папки на месте нет, поэтому список программ эту запись уже не показывает — читаем напрямую
    let restored: String = winreg::RegKey::predef(HKEY_CURRENT_USER).open_subkey(format!(r"{UNINSTALL}\{}", f.key)).unwrap().get_value("InstallLocation").unwrap();
    assert_eq!(PathBuf::from(restored), f.app, "путь с кириллицей сохранился");
}

/// Точка входа процесса с правами администратора (здесь — без UAC): файл задания,
/// проверка по настоящему реестру и системным папкам, отчёт в .result.
#[test]
fn worker_runs_a_job_file() {
    let f = fixture();
    std::env::set_var("EDITORHELPER_USER_DATA", f.env.backups.parent().unwrap());
    let system = Env::system();
    assert!(system.backups.starts_with(f.env.backups.parent().unwrap()));
    let entries = eh_client::platform::registry::uninstall_details();
    let plan = manual::plan(&our_entry(&f.key), &entries, &system).unwrap();
    let job = plan.job(Selection { folder: true, registry: true, shortcuts: false, user_content: true }, &system).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("job.json");

    // Подменённое задание: папка над программой — отказ, ничего не тронуто
    let mut forged = job.clone();
    forged.folder = f.app.parent().map(Path::to_path_buf);
    std::fs::write(&file, serde_json::to_string(&forged).unwrap()).unwrap();
    assert_eq!(manual::run_worker(&file), 1);
    let answer: manual::Report = serde_json::from_str(&std::fs::read_to_string(file.with_extension("result")).unwrap()).unwrap();
    assert!(answer.removed.is_empty() && !answer.failed.is_empty(), "{answer:?}");
    assert!(f.app.is_dir() && key_present(&f.key));

    std::fs::write(&file, serde_json::to_string(&job).unwrap()).unwrap();
    assert_eq!(manual::run_worker(&file), 0);
    let report: manual::Report = serde_json::from_str(&std::fs::read_to_string(file.with_extension("result")).unwrap()).unwrap();
    assert!(report.ok() && report.removed.len() == 2, "{report:?}");
    assert!(!f.app.exists() && !key_present(&f.key));
    assert!(report.backup.unwrap().join("files").join("EHManualTest").join("EHManualTest.exe").is_file());
}

/// Как After Effects без записи в «Установленных приложениях»: программа найдена по папке.
/// Плагины, скрипты, пресеты и проекты внутри по умолчанию остаются на месте.
#[test]
fn program_without_registry_entry_keeps_user_files() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let app = root.join("Adobe").join("Adobe After Effects 2099");
    let support = app.join("Support Files");
    for (rel, data) in [
        (r"Support Files\AfterFX.exe", &b"MZ ae"[..]),
        (r"Support Files\AfterFXLib.dll", b"MZ lib"),
        (r"Support Files\Plug-ins\Effects\Glow.aex", b"MZ glow"),
        (r"Support Files\Plug-ins\Third Party\Saber.aex", b"MZ saber"),
        (r"Support Files\Scripts\my-script.jsx", b"// mine"),
        (r"Support Files\Presets\my.ffx", b"ffx"),
        (r"Projects\client.aep", b"project"),
        (r"Support Files\Dictionaries\en.dic", b"dic"),
    ] {
        let p = app.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, data).unwrap();
    }
    let programs = root.join("Programs");
    let lnk = programs.join("Adobe After Effects 2099.lnk");
    shortcut(&lnk, &support.join("AfterFX.exe"));
    let env = Env {
        protected: vec![root.clone(), root.join("Adobe"), programs.clone()],
        own: vec![root.join("EditorHelper")],
        system: vec![std::env::var("SystemRoot").unwrap().into()],
        machine_only: vec![],
        shortcut_dirs: vec![programs.clone()],
        user_dirs: vec![],
        backups: root.join("EditorHelper").join("Backups"),
        product_keys: None,
    };
    let entries = eh_client::platform::registry::uninstall_details();

    let plan = manual::plan_folder("Adobe After Effects 2099", &app, &entries, &env).unwrap();
    assert!(plan.entry.is_none() && plan.folder.is_some());
    assert_eq!(plan.shortcuts, vec![lnk.clone()]);
    let mut user = plan.user_content.clone();
    user.sort();
    let mut expected = vec![app.join(r"Projects\client.aep"), support.join("Plug-ins"), support.join("Presets"), support.join("Scripts")];
    expected.sort();
    assert_eq!(user, expected, "плагины, скрипты, пресеты и проект найдены");

    // Без записи и без папки удалять нечего: задание с одними ярлыками не проходит проверку
    let only_links = plan.job(Selection { folder: false, registry: true, shortcuts: true, user_content: false }, &env).unwrap();
    assert!(only_links.entry.is_none() && !only_links.registry);
    assert!(manual::validate(&only_links, &entries, &env).is_err());
    // Чужой путь в «оставить на месте» — отказ
    let mut forged = plan.job(Selection { folder: true, registry: true, shortcuts: true, user_content: false }, &env).unwrap();
    forged.keep_inside.push(root.join("elsewhere"));
    assert!(manual::validate(&forged, &entries, &env).is_err());

    let job = plan.job(Selection { folder: true, registry: true, shortcuts: true, user_content: false }, &env).unwrap();
    manual::validate(&job, &entries, &env).unwrap();
    let report = manual::execute(&job, &env, &[]);
    assert!(report.ok(), "{report:?}");
    assert!(report.removed.iter().any(|r| r.contains("кроме пользовательских")), "{report:?}");
    assert!(!support.join("AfterFX.exe").exists() && !support.join("Dictionaries").exists(), "файлы программы перенесены");
    for kept in &expected {
        assert!(kept.exists(), "осталось на месте: {}", kept.display());
    }
    assert!(support.join(r"Plug-ins\Third Party\Saber.aex").is_file());
    assert!(!lnk.exists(), "ярлык удалён");
    assert_eq!(report.kept.len(), 4, "{report:?}");
    assert!(report.text().contains("Перезагрузка не требуется"));
    let saved = report.backup.unwrap().join("files").join("Adobe After Effects 2099");
    assert!(saved.join(r"Support Files\AfterFX.exe").is_file() && saved.join(r"Support Files\Dictionaries\en.dic").is_file(), "в резервной копии");
    assert!(!saved.join(r"Support Files\Plug-ins").exists(), "оставленное не копировалось");

    // Папка без исполняемых файлов (остатки) — не удаляется вручную
    let leftovers = root.join("Adobe").join("Adobe After Effects 2098");
    std::fs::create_dir_all(leftovers.join("Support Files").join("Presets")).unwrap();
    std::fs::write(leftovers.join("Support Files").join("Presets").join("x.ffx"), b"ffx").unwrap();
    assert!(manual::plan_folder("Adobe After Effects 2098", &leftovers, &entries, &env).is_err());
    // Защищённая папка — тоже нет
    assert!(manual::plan_folder("Adobe", &root.join("Adobe"), &entries, &env).is_err());

    // Всё вместе с пользовательскими файлами — только отдельной галочкой
    let again = root.join("Adobe").join("Adobe After Effects 2097");
    std::fs::create_dir_all(again.join("Support Files").join("Scripts")).unwrap();
    std::fs::write(again.join("Support Files").join("AfterFX.exe"), b"MZ").unwrap();
    std::fs::write(again.join("Support Files").join("Scripts").join("a.jsx"), b"//").unwrap();
    let plan = manual::plan_folder("Adobe After Effects 2097", &again, &entries, &env).unwrap();
    let job = plan.job(Selection { folder: true, registry: false, shortcuts: false, user_content: true }, &env).unwrap();
    assert!(job.keep_inside.is_empty());
    manual::validate(&job, &entries, &env).unwrap();
    assert!(manual::execute(&job, &env, &[]).ok());
    assert!(!again.exists(), "папка перенесена целиком");
}

#[test]
fn excluded_items_stay() {
    let f = fixture();
    let entries = eh_client::platform::registry::uninstall_details();
    let plan = manual::plan(&our_entry(&f.key), &entries, &f.env).unwrap();
    assert!(plan.job(Selection { folder: false, registry: false, shortcuts: false, user_content: false }, &f.env).is_none(), "ничего не отмечено");
    let job = plan.job(Selection { folder: true, registry: false, shortcuts: false, user_content: true }, &f.env).unwrap();
    manual::validate(&job, &entries, &f.env).unwrap();
    let report = manual::execute(&job, &f.env, &[]);
    assert!(report.ok() && report.removed.len() == 1, "{report:?}");
    assert!(!f.app.exists());
    assert!(key_present(&f.key), "запись не отмечена — осталась");
    assert!(f.desktop_lnk.is_file() && f.menu_dir.is_dir(), "ярлыки не отмечены — остались");
    assert!(!report.backup.unwrap().join("registry.reg").exists());
}
