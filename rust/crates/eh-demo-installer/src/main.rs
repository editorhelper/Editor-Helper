//! Фиктивный установщик для проверки установки и удаления в интерфейсе на тестовом стенде.
//! Без окна и без прав администратора; пишет только в папку из `EH_DEMO_INSTALL_ROOT`
//! (по умолчанию `%TEMP%\eh-demo-install`).
//!
//! Без параметров — пару секунд «устанавливается» и создаёт `DemoApp\DemoApp.txt`.
//! `--fail` — выход с ошибкой.
//!
//! `--register --app <Имя> --version <v>` — тестовая программа с настоящей записью в
//! «Установленных приложениях» пользователя (HKCU, ключ `EH-Demo-<Имя>-<v>`): файлы в
//! `<root>\<Имя> <v>`, рядом — копия себя `uninstall.exe`, записанная как UninstallString.
//! Деинсталлятор ведёт себя как NSIS: копирует себя во временную папку стенда, запускает
//! копию и сразу закрывается, а копия удаляет файлы и запись. `EH_DEMO_UNINSTALL=cancel` —
//! «пользователь нажал Отмена»: деинсталлятор закрывается, ничего не удалив.

#![windows_subsystem = "windows"]

use std::path::{Path, PathBuf};
use std::time::Duration;

const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";

fn arg(name: &str) -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn has(flag: &str) -> bool {
    std::env::args().any(|a| a == flag)
}

fn root() -> PathBuf {
    std::env::var_os("EH_DEMO_INSTALL_ROOT").map(Into::into).unwrap_or_else(|| std::env::temp_dir().join("eh-demo-install"))
}

/// Только буквы, цифры, пробел, точка и дефис: имя попадает в путь и в ключ реестра.
fn clean(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '.' | '-')).collect::<String>().trim().to_string()
}

fn main() {
    if has("--fail") {
        std::process::exit(3);
    }
    let code = if has("--uninstall") {
        uninstall()
    } else if has("--register") {
        install_registered()
    } else {
        std::thread::sleep(Duration::from_millis(2500));
        let dir = root().join("DemoApp");
        let ok = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(dir.join("DemoApp.txt"), "Demo App 1.0 — установлено фиктивным установщиком Editor Helper\n"));
        if ok.is_ok() {
            0
        } else {
            2
        }
    };
    std::process::exit(code);
}

fn names() -> Option<(String, String, PathBuf, String)> {
    let app = clean(&arg("--app")?);
    let version = clean(&arg("--version").unwrap_or_else(|| "1.0".into()));
    if app.is_empty() || version.is_empty() {
        return None;
    }
    let dir = root().join(format!("{app} {version}"));
    let key = format!("EH-Demo-{}-{}", app.replace(' ', ""), version);
    Some((app, version, dir, key))
}

fn install_registered() -> i32 {
    let Some((app, version, dir, key)) = names() else { return 4 };
    std::thread::sleep(Duration::from_millis(2000));
    let result = (|| -> std::io::Result<()> {
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join(format!("{app}.txt")), format!("{app} {version} — тестовая программа Editor Helper\n"))?;
        let unins = dir.join("uninstall.exe");
        std::fs::copy(std::env::current_exe()?, &unins)?;
        let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
        let (k, _) = hkcu.create_subkey(format!(r"{UNINSTALL_KEY}\{key}"))?;
        k.set_value("DisplayName", &format!("{app} {version}"))?;
        k.set_value("DisplayVersion", &version)?;
        k.set_value("Publisher", &"Editor Helper (тестовая программа)")?;
        k.set_value("InstallLocation", &dir.display().to_string())?;
        k.set_value("UninstallString", &format!("\"{}\" --uninstall --app \"{app}\" --version \"{version}\"", unins.display()))?;
        k.set_value("NoModify", &1u32)?;
        Ok(())
    })();
    if result.is_ok() {
        0
    } else {
        2
    }
}

fn uninstall() -> i32 {
    let Some((_, _, dir, key)) = names() else { return 4 };
    let me = std::env::current_exe().unwrap_or_default();
    // Из папки программы: копия во временную папку стенда, запуск копии, выход (как NSIS)
    if me.parent() == Some(dir.as_path()) {
        let tmp = root().join(".unins");
        let copy = tmp.join(format!("unins-{}.exe", std::process::id()));
        let ok = std::fs::create_dir_all(&tmp).and_then(|_| std::fs::copy(&me, &copy)).is_ok();
        if !ok {
            return 5;
        }
        let args: Vec<String> = std::env::args().skip(1).collect();
        return if std::process::Command::new(&copy).args(&args).spawn().is_ok() { 0 } else { 6 };
    }
    std::thread::sleep(Duration::from_millis(2500));
    if std::env::var("EH_DEMO_UNINSTALL").as_deref() == Ok("cancel") {
        return 0;
    }
    // Только своя папка и свой ключ
    if !dir.starts_with(root()) {
        return 7;
    }
    for _ in 0..20 {
        // uninstall.exe в папке ещё может быть занят закрывающимся процессом
        if remove_dir(&dir).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
    let _ = hkcu.delete_subkey_all(format!(r"{UNINSTALL_KEY}\{key}"));
    if dir.exists() {
        1
    } else {
        0
    }
}

fn remove_dir(dir: &Path) -> std::io::Result<()> {
    if dir.exists() {
        std::fs::remove_dir_all(dir)?;
    }
    Ok(())
}
