//! Технические работы: одно состояние для бота и приложения.
//!
//! Хранится в `maintenance.json` папки данных (не сбрасывается перезапуском). Копия для
//! клиентов пишется в `EDITORHELPER_STATUS_DIR/maintenance.json`, если папка задана: её
//! отдаёт nginx как статический файл, поэтому статус виден и когда сам сервер остановлен
//! на время работ (см. docs/MAINTENANCE.md). Нет файла или он не читается — работ нет:
//! статус не выдумывается.

use std::path::{Path, PathBuf};
use std::sync::RwLock;

use serde::{Deserialize, Serialize};

pub const FILE: &str = "maintenance.json";
/// Текст по умолчанию — для бота и приложения.
pub const DEFAULT_MESSAGE: &str =
    "Editor Helper временно недоступен из-за технического обслуживания.\n\nМы работаем над улучшением стабильности и исправлением ошибок.\n\nПриносим извинения за неудобства.";
const MAX_MESSAGE: usize = 1000;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MaintenanceState {
    pub active: bool,
    /// Свой текст владельца; None — текст по умолчанию.
    pub message: Option<String>,
    pub since: Option<String>,
    pub updated_at: Option<String>,
}

impl MaintenanceState {
    pub fn text(&self) -> &str {
        self.message.as_deref().filter(|m| !m.trim().is_empty()).unwrap_or(DEFAULT_MESSAGE)
    }
}

pub struct Maintenance {
    path: PathBuf,
    public: Option<PathBuf>,
    state: RwLock<MaintenanceState>,
}

fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let temp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(&temp, text)?;
    std::fs::rename(&temp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&temp);
    })
}

impl Maintenance {
    pub fn open(data_dir: &Path, public_dir: Option<&Path>) -> Maintenance {
        let path = data_dir.join(FILE);
        let state = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<MaintenanceState>(t.trim_start_matches('\u{feff}')).ok()).unwrap_or_default();
        let m = Maintenance { path, public: public_dir.map(|d| d.join(FILE)), state: RwLock::new(state) };
        // публичная копия догоняет состояние (папку могли задать после включения работ)
        m.publish(&m.get());
        if m.get().active {
            tracing::warn!("Технические работы включены (с {})", m.get().since.unwrap_or_default());
        }
        m
    }

    pub fn get(&self) -> MaintenanceState {
        self.state.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn is_active(&self) -> bool {
        self.state.read().unwrap_or_else(|e| e.into_inner()).active
    }

    fn publish(&self, state: &MaintenanceState) {
        let Some(public) = &self.public else { return };
        let body = serde_json::json!({ "maintenance": state.active, "message": state.active.then(|| state.text()), "since": state.since, "updatedAt": state.updated_at });
        if let Err(e) = write_atomic(public, &body.to_string()) {
            tracing::warn!("Не удалось записать публичный статус работ: {e}");
        }
    }

    /// Включить или выключить. Запись атомарная; не записалось — состояние не меняется.
    pub fn set(&self, active: bool, message: Option<String>) -> anyhow::Result<MaintenanceState> {
        let now = crate::time::now_o();
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        let message = message.map(|m| m.trim().chars().take(MAX_MESSAGE).collect::<String>()).filter(|m| !m.is_empty());
        let next = MaintenanceState {
            active,
            message: if active { message.or_else(|| guard.message.clone().filter(|_| guard.active)) } else { None },
            since: if active { guard.since.clone().filter(|_| guard.active).or_else(|| Some(now.clone())) } else { None },
            updated_at: Some(now),
        };
        write_atomic(&self.path, &serde_json::to_string_pretty(&next)?)?;
        *guard = next.clone();
        drop(guard);
        self.publish(&next);
        Ok(next)
    }
}
