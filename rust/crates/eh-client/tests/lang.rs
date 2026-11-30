//! Сообщения ядра в английском интерфейсе. Отдельный тестовый бинарник: язык — глобальная
//! настройка, и соседние тесты с русскими текстами её бы не пережили.

use std::path::PathBuf;

use eh_client::install::manual_uninstall::{self, Env, Report};
use eh_client::install::uninstaller;
use eh_client::platform::process::LaunchError;
use eh_client::platform::registry::UninstallEntry;

fn cyrillic(s: &str) -> bool {
    s.chars().any(|c| matches!(c, 'а'..='я' | 'А'..='Я' | 'ё' | 'Ё'))
}

#[test]
fn uninstall_messages_follow_the_language() {
    let report = Report {
        removed: vec!["X".into()],
        failed: vec!["Y".into()],
        skipped: vec!["Z".into()],
        kept: vec![r"C:\Users\u\AppData\Roaming\Tool".into()],
        backup: Some(PathBuf::from(r"C:\Backups\1")),
        reboot: false,
        still_detected: false,
    };
    let env = Env {
        protected: vec![],
        own: vec![],
        system: vec![],
        machine_only: vec![],
        shortcut_dirs: vec![],
        user_dirs: vec![],
        backups: PathBuf::from(r"C:\Backups"),
        product_keys: None,
    };
    let msi = UninstallEntry { name: "Tool".into(), key: "Tool".into(), windows_installer: true, ..Default::default() };
    let no_folder = UninstallEntry { name: "Tool".into(), key: "Tool".into(), per_user: true, ..Default::default() };

    // По умолчанию — русский
    assert!(report.text().starts_with("Удалено:"), "{}", report.text());
    assert!(cyrillic(&LaunchError::UacCancelled.to_string()));

    eh_client::lang::set_english(true);
    let text = report.text();
    assert!(!cyrillic(&text), "{text}");
    assert!(text.starts_with("Removed:\n• X") && text.contains("Failed:") && text.contains("Left untouched:") && text.contains("Backup:\nC:\\Backups\\1"), "{text}");
    let refused = manual_uninstall::plan(&msi, &[], &env).unwrap_err();
    assert!(!cyrillic(&refused) && refused.contains("Windows Installer"), "{refused}");
    let plan = manual_uninstall::plan(&no_folder, &[], &env).unwrap();
    let note = plan.folder_note.unwrap();
    assert!(!cyrillic(&note), "{note}");
    for m in [LaunchError::UacCancelled.to_string(), LaunchError::Failed("x".into()).to_string(), uninstaller::uac_cancelled().to_string()] {
        assert!(!cyrillic(&m), "{m}");
    }
    // Установка: отмена, поиск установщика в пустой папке, карточка без версии
    let empty = std::env::temp_dir().join(format!("eh-lang-{}", std::process::id()));
    std::fs::create_dir_all(&empty).unwrap();
    let search = eh_client::install::locator::find(&empty, None);
    let _ = std::fs::remove_dir(&empty);
    let card: eh_client::model::Resource = serde_json::from_value(serde_json::json!({ "id": "x", "title": "X", "type": "Plugin" })).unwrap();
    for m in [
        eh_client::install::downloader::DownloadError::Cancelled.to_string(),
        search.problem.unwrap_or_default(),
        eh_client::card_versions::version_caption(&card),
    ] {
        assert!(!m.is_empty() && !cyrillic(&m), "{m}");
    }
    eh_client::lang::set_english(false);
    assert!(manual_uninstall::plan(&msi, &[], &env).unwrap_err().contains("Удалите"));
}
