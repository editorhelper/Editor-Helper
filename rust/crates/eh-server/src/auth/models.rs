use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Системные роли. VIP упразднён (15.11.2026): значение оставлено ради старых баз и CHECK
/// в схеме, при открытии базы все VIP становятся User. Бета — отдельный флаг.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UserRole {
    User,
    #[serde(rename = "VIP")]
    Vip,
    Owner,
}

impl UserRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            UserRole::User => "User",
            UserRole::Vip => "VIP",
            UserRole::Owner => "Owner",
        }
    }

    /// Как Enum.Parse без учёта регистра.
    pub fn parse(s: &str) -> Option<UserRole> {
        match s.trim().to_lowercase().as_str() {
            "user" => Some(UserRole::User),
            "vip" => Some(UserRole::Vip),
            "owner" => Some(UserRole::Owner),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AuthUser {
    pub id: i64,
    pub telegram_id: Option<i64>,
    pub display_name: String,
    pub role: UserRole,
    pub is_blocked: bool,
    #[serde(with = "crate::time::json")]
    pub created_at: DateTime<Utc>,
    #[serde(with = "crate::time::opt_json")]
    pub last_login_at: Option<DateTime<Utc>>,
    pub is_beta_tester: bool,
    pub custom_roles: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct AuthSession {
    pub token: String,
    pub user: AuthUser,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginResult {
    pub token: String,
    #[serde(with = "crate::time::json")]
    pub expires_at: DateTime<Utc>,
    pub user: AuthUser,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginStartResult {
    pub request_id: String,
    pub code: String,
    #[serde(with = "crate::time::json")]
    pub expires_at: DateTime<Utc>,
    pub development_only: bool,
}

#[derive(Debug, Clone)]
pub struct TelegramAuthChallenge {
    pub request_id: String,
    pub expires_at: DateTime<Utc>,
}

/// Привязка аккаунта к устройству. В базе только SHA-256 идентификатора устройства.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceBinding {
    pub user_id: i64,
    pub device_id_hash: String,
    pub device_label: Option<String>,
    pub bound_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
}

/// Итог завершения входа: сессия, конфликт привязки или отказ.
#[derive(Debug, Clone)]
pub enum TelegramAuthOutcome {
    Session(LoginResult),
    Conflict(DeviceBinding),
    Failed,
    /// Вход без идентификатора устройства: так входить нельзя никому.
    NeedDevice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginCodeResult {
    Confirmed,
    WrongCode,
    Locked,
    NotFound,
}

/// Что произошло, когда пользователь нажал Start в боте по ссылке входа.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartOutcome {
    Confirmed,
    AskConfirm,
    NeedsNumber,
    DeviceMismatch,
    Blocked,
    NotFound,
    Taken,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TelegramStartResult {
    pub outcome: StartOutcome,
    pub number: Option<i32>,
    pub device_label: Option<String>,
    pub request_ip: Option<String>,
    pub bound_device_label: Option<String>,
}

impl TelegramStartResult {
    pub fn of(outcome: StartOutcome) -> Self {
        TelegramStartResult { outcome, number: None, device_label: None, request_ip: None, bound_device_label: None }
    }
}

/// Состояние входа для окна приложения.
#[derive(Debug, Clone, PartialEq)]
pub struct TelegramLoginState {
    pub status: &'static str,
    pub number: Option<i32>,
    pub reason: Option<String>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConfirmedLogin {
    pub telegram_id: i64,
    pub device_hash: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditEvent {
    pub id: i64,
    pub actor_user_id: Option<i64>,
    pub action: String,
    pub target: Option<String>,
    pub details: Option<String>,
    #[serde(with = "crate::time::json")]
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CustomRole {
    pub id: i64,
    pub name: String,
    pub permissions: Vec<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AssignedRole {
    pub name: String,
    pub permissions: Vec<String>,
    pub granted_at: DateTime<Utc>,
}

/// Результат операции админки: успех и текст для человека.
pub type Outcome = (bool, String);
