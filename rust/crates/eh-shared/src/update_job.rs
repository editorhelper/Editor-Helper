//! Задание для обновлятора (EditorHelperUpdater.exe) и его итог.
//!
//! Приложение скачивает и проверяет установщик, пишет задание и закрывается. Обновлятор
//! живёт отдельно от окна приложения: заново проверяет файл (сумма и подпись), делает
//! копию текущей установки, ставит версию, запускает её и ждёт признака здоровья. Если
//! новая версия не поднялась — возвращает копию. Итог он пишет в файл, который
//! приложение прочитает при следующем запуске и отправит на сервер.

use serde::{Deserialize, Serialize};

/// Имя исполняемого файла обновлятора рядом с EditorHelper.exe.
pub const UPDATER_EXE: &str = "EditorHelperUpdater.exe";
/// Файлы в папке данных пользователя (%LOCALAPPDATA%\EditorHelper).
pub const JOB_FILE: &str = "updater-job.json";
pub const RESULT_FILE: &str = "updater-result.json";
pub const HEALTH_FILE: &str = "health.json";
/// С этой версии приложение пишет признак здоровья. Более старые версии считаются
/// живыми, если процесс проработал `ALIVE_SECONDS` и не упал.
pub const HEALTH_SINCE: &str = "0.6.0-beta.12";
pub const ALIVE_SECONDS: u64 = 25;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdaterJob {
    /// «update:<версия>» или id команды отката.
    pub id: String,
    /// "update" или "rollback".
    pub kind: String,
    pub channel: String,
    pub from_version: String,
    pub to_version: String,
    pub installer: String,
    pub installer_sha256: String,
    pub signature: String,
    pub install_dir: String,
    /// Процесс приложения, которого нужно дождаться.
    pub wait_pid: Option<u32>,
    /// Сколько ждать признака здоровья новой версии.
    pub health_timeout_seconds: u64,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdaterResult {
    pub id: String,
    pub kind: String,
    pub channel: String,
    pub from_version: String,
    pub to_version: String,
    /// succeeded | failed | refused
    pub status: String,
    pub error: Option<String>,
    /// После сбоя возвращена прежняя версия.
    pub restored: bool,
    pub finished_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Health {
    pub version: String,
    pub pid: u32,
    pub started_at: i64,
    /// Окно открыто и приложение проработало несколько секунд.
    pub healthy_at: Option<i64>,
}
