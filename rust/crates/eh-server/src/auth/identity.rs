//! Пользователи, сессии, избранное, устройства, роли и аудит в `identity.db` (SQLite).
//!
//! Схема и формат данных те же, что у C#-сервера: новый сервер открывает его базу без
//! миграции, а после отката старый сервер продолжает работать с той же базой. Метки
//! времени — строки `"O"` (`time::now_o`), хеши токенов — SHA-256 в верхнем регистре hex.

use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Result};
use chrono::{DateTime, Duration, Utc};
use rand::RngCore;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use sha2::{Digest, Sha256};

use super::models::*;
use crate::time::{format_o, now_o, parse_any};

pub struct IdentityStore {
    pub(crate) has_ip_rules: std::sync::atomic::AtomicBool,
    pub(crate) ip_seen: Mutex<std::collections::HashMap<(i64, std::net::IpAddr), std::time::Instant>>,
    conn: Mutex<Connection>,
    owner_session_hours: i64,
}

pub(crate) fn hash(value: &str) -> String {
    hex::encode_upper(Sha256::digest(value.as_bytes()))
}

fn random_hex(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    rand::rngs::OsRng.fill_bytes(&mut b);
    hex::encode(b)
}

fn parse_time(s: &str) -> DateTime<Utc> {
    parse_any(s).unwrap_or_else(Utc::now)
}

/// Хеши устройств сравниваются за постоянное время и без учёта регистра.
pub fn same_hash(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) if !a.is_empty() && !b.is_empty() => {
            use subtle::ConstantTimeEq;
            let x = a.to_lowercase();
            let y = b.to_lowercase();
            x.len() == y.len() && bool::from(x.as_bytes().ct_eq(y.as_bytes()))
        }
        _ => false,
    }
}

/// Имя: без управляющих символов, не длиннее 80, пустое — «Local user».
pub fn clean_display_name(value: Option<&str>) -> String {
    let name: String = value.unwrap_or("Local user").chars().filter(|c| !c.is_control()).take(80).collect();
    let name = name.trim();
    if name.is_empty() {
        "Local user".into()
    } else {
        name.to_string()
    }
}

/// Метка устройства приходит из клиента: режем длину и управляющие символы.
pub fn clean_device_label(value: Option<&str>) -> Option<String> {
    let label: String = value.unwrap_or("").chars().filter(|c| !c.is_control()).take(120).collect();
    let label = label.trim();
    if label.is_empty() {
        None
    } else {
        Some(label.to_string())
    }
}

fn clean_role_name(value: &str) -> Option<String> {
    let name = value.trim();
    if name.is_empty() || name.chars().count() > 40 {
        return None;
    }
    name.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_').then(|| name.to_string())
}

fn clean_permission_name(value: &str) -> Option<String> {
    let name = value.trim().to_lowercase();
    if name.is_empty() || name.chars().count() > 64 {
        return None;
    }
    name.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_').then_some(name)
}

fn is_system_role_name(name: &str) -> bool {
    ["User", "VIP", "Owner", "Beta", "BetaTester"].iter().any(|s| s.eq_ignore_ascii_case(name))
}

fn parse_permissions(stored: &str) -> Vec<String> {
    stored.split(',').map(|p| p.trim()).filter(|p| !p.is_empty()).map(str::to_string).collect()
}

const USER_COLUMNS: &str = "id,telegram_id,display_name,role,is_blocked,is_beta_tester,created_at,last_login_at";

fn read_user(row: &rusqlite::Row<'_>) -> rusqlite::Result<AuthUser> {
    let role: String = row.get(3)?;
    let created: String = row.get(6)?;
    let last: Option<String> = row.get(7)?;
    let beta: Option<i64> = row.get(5)?;
    Ok(AuthUser {
        id: row.get(0)?,
        telegram_id: row.get(1)?,
        display_name: row.get(2)?,
        role: UserRole::parse(&role).unwrap_or(UserRole::User),
        is_blocked: row.get::<_, i64>(4)? != 0,
        created_at: parse_time(&created),
        last_login_at: last.as_deref().and_then(parse_any),
        // NULL — «нет доступа»: миграция никому не даёт бету по умолчанию
        is_beta_tester: beta.unwrap_or(0) != 0,
        custom_roles: vec![],
    })
}

fn add_audit(c: &Connection, actor: Option<i64>, action: &str, target: Option<&str>, details: Option<&str>) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO audit_events(actor_user_id,action,target,details,created_at) VALUES(?1,?2,?3,?4,?5)",
        params![actor, action, target, details, now_o()],
    )?;
    Ok(())
}

fn load_custom_role_names(c: &Connection, user_id: i64) -> rusqlite::Result<Vec<String>> {
    let mut st =
        c.prepare_cached("SELECT r.name FROM user_roles ur JOIN custom_roles r ON r.id=ur.role_id WHERE ur.user_id=?1 ORDER BY r.name COLLATE NOCASE")?;
    let names = st.query_map([user_id], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(names)
}

fn get_user(c: &Connection, id: i64) -> rusqlite::Result<Option<AuthUser>> {
    let user = c.query_row(&format!("SELECT {USER_COLUMNS} FROM users WHERE id=?1"), [id], read_user).optional()?;
    match user {
        None => Ok(None),
        Some(mut u) => {
            u.is_blocked = super::access::effective(c, u.id)?.status != super::access::UserStatus::Active;
            u.custom_roles = load_custom_role_names(c, u.id)?;
            Ok(Some(u))
        }
    }
}

fn get_device_binding(c: &Connection, user_id: i64) -> rusqlite::Result<Option<DeviceBinding>> {
    c.query_row("SELECT user_id,device_id_hash,device_label,bound_at,last_seen_at FROM devices WHERE user_id=?1", [user_id], |r| {
        Ok(DeviceBinding {
            user_id: r.get(0)?,
            device_id_hash: r.get(1)?,
            device_label: r.get(2)?,
            bound_at: parse_time(&r.get::<_, String>(3)?),
            last_seen_at: parse_time(&r.get::<_, String>(4)?),
        })
    })
    .optional()
}

fn is_owner(c: &Connection, actor: i64) -> rusqlite::Result<bool> {
    let role: Option<String> = c.query_row("SELECT role FROM users WHERE id=?1", [actor], |r| r.get(0)).optional()?;
    Ok(role.as_deref() == Some("Owner"))
}

fn find_custom_role_id(c: &Connection, name: &str) -> rusqlite::Result<Option<i64>> {
    c.query_row("SELECT id FROM custom_roles WHERE name=?1 COLLATE NOCASE", [name], |r| r.get(0)).optional()
}

fn find_or_create_local_user(c: &Connection, name: &str) -> rusqlite::Result<i64> {
    if let Some(id) = c.query_row("SELECT id FROM users WHERE telegram_id IS NULL AND display_name=?1 LIMIT 1", [name], |r| r.get(0)).optional()? {
        return Ok(id);
    }
    c.execute("INSERT INTO users(display_name,role,created_at) VALUES(?1,'User',?2)", params![name, now_o()])?;
    Ok(c.last_insert_rowid())
}

impl IdentityStore {
    pub fn open(data_dir: &Path, owner_session_hours: i64) -> Result<Arc<IdentityStore>> {
        std::fs::create_dir_all(data_dir)?;
        let conn = Connection::open(data_dir.join("identity.db"))?;
        conn.busy_timeout(std::time::Duration::from_secs(30))?;
        initialize(&conn)?;
        super::access::initialize(&conn)?;
        super::account_scope::initialize(&conn)?;
        let has_ip_rules: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM access_ip_rules WHERE revoked_at IS NULL AND (expires_at IS NULL OR expires_at>?1))",
            [now_o()],
            |r| r.get(0),
        )?;
        Ok(Arc::new(IdentityStore {
            conn: Mutex::new(conn),
            has_ip_rules: std::sync::atomic::AtomicBool::new(has_ip_rules),
            ip_seen: Mutex::new(Default::default()),
            owner_session_hours: owner_session_hours.clamp(1, 24),
        }))
    }

    /// Выполнить работу с базой в пуле блокирующих потоков: запросы SQLite не должны
    /// занимать поток, который обслуживает сеть.
    pub async fn run<R, F>(self: &Arc<Self>, f: F) -> Result<R>
    where
        R: Send + 'static,
        F: FnOnce(&IdentityStore) -> Result<R> + Send + 'static,
    {
        let me = Arc::clone(self);
        tokio::task::spawn_blocking(move || f(&me)).await.map_err(|e| anyhow!("задача базы прервана: {e}"))?
    }

    fn with<R>(&self, f: impl FnOnce(&mut Connection) -> rusqlite::Result<R>) -> Result<R> {
        let mut guard = self.conn.lock().map_err(|_| anyhow!("база недоступна: замок повреждён"))?;
        Ok(f(&mut guard)?)
    }

    pub fn find_user_by_telegram_id(&self, telegram_id: i64) -> Result<Option<(i64, UserRole)>> {
        self.with(|c| {
            c.query_row("SELECT id, role FROM users WHERE telegram_id=?1", [telegram_id], |r| {
                Ok((r.get(0)?, UserRole::parse(&r.get::<_, String>(1)?).unwrap_or(UserRole::User)))
            })
            .optional()
        })
    }

    pub fn create_user(&self, telegram_id: Option<i64>, display_name: &str, role: UserRole) -> Result<i64> {
        self.with(|c| {
            c.execute(
                "INSERT INTO users(telegram_id,display_name,role,created_at) VALUES(?1,?2,?3,?4)",
                params![telegram_id, clean_display_name(Some(display_name)), role.as_str(), now_o()],
            )?;
            Ok(c.last_insert_rowid())
        })
    }

    /// Владелец задаётся конфигурацией: настроенный Telegram ID становится Owner,
    /// посторонние Owner понижаются до User.
    pub fn ensure_configured_owner(&self, telegram_id: i64) -> Result<Option<i64>> {
        self.with(|c| {
            let tx = c.transaction()?;
            let demoted = tx.execute("UPDATE users SET role='User' WHERE role='Owner' AND (telegram_id IS NULL OR telegram_id!=?1)", [telegram_id])?;
            if demoted > 0 {
                add_audit(&tx, None, "owner.others.demoted", Some(&telegram_id.to_string()), Some(&demoted.to_string()))?;
            }
            if let Some(id) =
                tx.query_row("SELECT id FROM users WHERE role='Owner' AND telegram_id=?1 LIMIT 1", [telegram_id], |r| r.get::<_, i64>(0)).optional()?
            {
                tx.commit()?;
                return Ok(Some(id));
            }
            if let Some(id) = tx.query_row("SELECT id,role FROM users WHERE telegram_id=?1 LIMIT 1", [telegram_id], |r| r.get::<_, i64>(0)).optional()? {
                tx.execute("UPDATE users SET role='Owner',is_blocked=0 WHERE id=?1", [id])?;
                add_audit(&tx, Some(id), "owner.configured", Some(&id.to_string()), None)?;
                tx.commit()?;
                return Ok(Some(id));
            }
            tx.execute(
                "INSERT INTO users(telegram_id,display_name,role,created_at) VALUES(?1,?2,'Owner',?3)",
                params![telegram_id, format!("Owner {telegram_id}"), now_o()],
            )?;
            let id = tx.last_insert_rowid();
            add_audit(&tx, Some(id), "owner.configured", Some(&id.to_string()), None)?;
            tx.commit()?;
            Ok(Some(id))
        })
    }

    pub fn bootstrap_owner(&self, display_name: &str, telegram_id: Option<i64>) -> Result<(bool, Option<i64>)> {
        self.with(|c| {
            let tx = c.transaction()?;
            let count: i64 = tx.query_row("SELECT COUNT(*) FROM users WHERE role='Owner'", [], |r| r.get(0))?;
            if count > 0 {
                return Ok((false, None));
            }
            tx.execute(
                "INSERT INTO users(telegram_id,display_name,role,created_at) VALUES(?1,?2,'Owner',?3)",
                params![telegram_id, clean_display_name(Some(display_name)), now_o()],
            )?;
            let id = tx.last_insert_rowid();
            add_audit(&tx, Some(id), "owner.bootstrap", Some(&id.to_string()), Some("Development bootstrap"))?;
            tx.commit()?;
            Ok((true, Some(id)))
        })
    }

    // ------------------------------------------------------------ язык бота

    /// Язык бота, выбранный человеком (ru, en). По Telegram ID, а не по аккаунту: бот
    /// говорит и с теми, кто ещё ни разу не входил в приложение.
    pub fn get_bot_language(&self, telegram_id: i64) -> Result<Option<String>> {
        self.with(|c| Ok(c.query_row("SELECT language FROM bot_languages WHERE telegram_id=?1", [telegram_id], |r| r.get::<_, String>(0)).optional()?))
    }

    pub fn set_bot_language(&self, telegram_id: i64, language: &str) -> Result<()> {
        if !matches!(language, "ru" | "en") {
            anyhow::bail!("unsupported language");
        }
        self.with(|c| {
            c.execute(
                "INSERT INTO bot_languages(telegram_id,language,updated_at) VALUES(?1,?2,?3) ON CONFLICT(telegram_id) DO UPDATE SET language=excluded.language,updated_at=excluded.updated_at",
                params![telegram_id, language, now_o()],
            )?;
            Ok(())
        })
    }

    // ------------------------------------------------------------ устройства

    pub fn get_device(&self, user_id: i64) -> Result<Option<DeviceBinding>> {
        self.with(|c| get_device_binding(c, user_id))
    }

    /// Отвязка устройства пользователя. Самостоятельной отвязки нет: пользователь пишет в
    /// поддержку, а отвязывает владелец (роль проверяется по базе на каждый вызов). Снимается
    /// только привязка и сессии этого пользователя; аккаунт, подписка, блокировка, роли и
    /// настройки не меняются, событие остаётся в журнале аудита (кто, кого, какое устройство).
    pub fn unbind_device_by_owner(&self, actor_id: i64, target_id: i64) -> Result<Outcome> {
        self.with(|c| {
            let tx = c.transaction()?;
            if get_user(&tx, actor_id)?.map(|u| u.role) != Some(UserRole::Owner) {
                tx.commit()?;
                return Ok((false, "Недостаточно прав.".into()));
            }
            let Some(binding) = get_device_binding(&tx, target_id)? else {
                tx.commit()?;
                return Ok((false, "У пользователя нет привязанного устройства.".into()));
            };
            tx.execute("DELETE FROM devices WHERE user_id=?1", [target_id])?;
            tx.execute("UPDATE sessions SET revoked_at=?1 WHERE user_id=?2 AND revoked_at IS NULL", params![now_o(), target_id])?;
            add_audit(&tx, Some(actor_id), "device.unbound.by_owner", Some(&target_id.to_string()), binding.device_label.as_deref())?;
            tx.commit()?;
            Ok((true, "Устройство пользователя отвязано, сессии закрыты.".into()))
        })
    }

    // ------------------------------------------------------------ вход для разработки

    pub fn start_development_login(&self, display_name: &str, lifetime: Duration) -> Result<LoginStartResult> {
        let request_id = random_hex(16);
        let code = random_hex(4);
        let expires = Utc::now() + lifetime;
        self.with(|c| {
            c.execute(
                "INSERT INTO login_challenges(request_id,code_hash,display_name,expires_at) VALUES(?1,?2,?3,?4)",
                params![request_id, hash(&code), clean_display_name(Some(display_name)), format_o(expires)],
            )
        })?;
        Ok(LoginStartResult { request_id, code, expires_at: expires, development_only: true })
    }

    pub fn complete_development_login(&self, request_id: &str, code: &str) -> Result<Option<LoginResult>> {
        let hours = self.owner_session_hours;
        self.with(|c| {
            let tx = c.transaction()?;
            let Some(name) = tx
                .query_row(
                    "SELECT display_name FROM login_challenges WHERE request_id=?1 AND code_hash=?2 AND consumed_at IS NULL AND expires_at>?3",
                    params![request_id, hash(code), now_o()],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            else {
                return Ok(None);
            };
            if tx.execute("UPDATE login_challenges SET consumed_at=?1 WHERE request_id=?2 AND consumed_at IS NULL", params![now_o(), request_id])? != 1 {
                return Ok(None);
            }
            let user_id = find_or_create_local_user(&tx, &name)?;
            let Some(user) = get_user(&tx, user_id)? else { return Ok(None) };
            if user.is_blocked {
                return Ok(None);
            }
            let session = create_session(&tx, user, hours)?;
            tx.commit()?;
            Ok(Some(session))
        })
    }

    pub fn create_local_development_session(&self, display_name: &str) -> Result<LoginResult> {
        let hours = self.owner_session_hours;
        self.with(|c| {
            let tx = c.transaction()?;
            let id = find_or_create_local_user(&tx, &clean_display_name(Some(display_name)))?;
            let user = get_user(&tx, id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
            let result = create_session(&tx, user, hours)?;
            tx.commit()?;
            Ok(result)
        })
    }

    // ------------------------------------------------------------ сессии

    pub fn authenticate(&self, token: &str) -> Result<Option<AuthSession>> {
        self.with(|c| {
            let row = c
                .query_row(
                    "SELECT u.id,u.telegram_id,u.display_name,u.role,u.is_blocked,u.is_beta_tester,u.created_at,u.last_login_at,s.expires_at
                     FROM sessions s JOIN users u ON u.id=s.user_id WHERE s.token_hash=?1 AND s.revoked_at IS NULL AND s.expires_at>?2
                     AND NOT EXISTS (SELECT 1 FROM user_access a WHERE a.user_id=u.id AND a.status<>'Active')",
                    params![hash(token), now_o()],
                    |r| Ok((read_user(r)?, r.get::<_, String>(8)?)),
                )
                .optional()?;
            let Some((mut user, expires)) = row else { return Ok(None) };
            if user.is_blocked || !super::account_scope::authenticate_scope(c, &hash(token))? {
                return Ok(None);
            }
            user.custom_roles = load_custom_role_names(c, user.id)?;
            Ok(Some(AuthSession { token: token.to_string(), user, expires_at: parse_time(&expires) }))
        })
    }

    pub fn revoke_session(&self, token: &str) -> Result<()> {
        self.with(|c| {
            let tx=c.transaction()?;
            tx.execute("UPDATE sessions SET revoked_at=?1 WHERE revoked_at IS NULL AND (token_hash=?2 OR token_hash IN(SELECT token_hash FROM session_scopes WHERE owner_hash=?2))", params![now_o(), hash(token)])?;
            tx.commit()?;
            Ok(())
        })
    }

    // ------------------------------------------------------------ избранное

    pub fn get_favorites(&self, user_id: i64) -> Result<Vec<String>> {
        self.with(|c| {
            let mut st = c.prepare("SELECT resource_id FROM favorites WHERE user_id=?1 ORDER BY created_at DESC")?;
            let r = st.query_map([user_id], |r| r.get(0))?.collect();
            r
        })
    }

    pub fn add_favorite(&self, user_id: i64, resource_id: &str) -> Result<bool> {
        self.with(|c| {
            Ok(c.execute("INSERT OR IGNORE INTO favorites(user_id,resource_id,created_at) VALUES(?1,?2,?3)", params![user_id, resource_id, now_o()])? > 0)
        })
    }

    pub fn remove_favorite(&self, user_id: i64, resource_id: &str) -> Result<bool> {
        self.with(|c| Ok(c.execute("DELETE FROM favorites WHERE user_id=?1 AND resource_id=?2", params![user_id, resource_id])? > 0))
    }

    // ------------------------------------------------------------ пользователи

    pub fn list_users(&self, query: Option<&str>) -> Result<Vec<AuthUser>> {
        self.with(|c| {
            let mut st = c.prepare(&format!(
                "SELECT {USER_COLUMNS} FROM users WHERE (?1 IS NULL OR CAST(telegram_id AS TEXT)=?1 OR display_name LIKE '%' || ?1 || '%') ORDER BY id LIMIT 200"
            ))?;
            let mut users = st.query_map([query], read_user)?.collect::<rusqlite::Result<Vec<_>>>()?;
            // Роли всех пользователей одним запросом: N+1 запросов был бы заметен
            let mut roles = c.prepare("SELECT ur.user_id, r.name FROM user_roles ur JOIN custom_roles r ON r.id=ur.role_id ORDER BY r.name COLLATE NOCASE")?;
            let pairs = roles.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
            for u in &mut users {
                u.custom_roles = pairs.iter().filter(|(id, _)| *id == u.id).map(|(_, n)| n.clone()).collect();
            }
            Ok(users)
        })
    }

    /// Смена роли: только Owner и только на User (VIP упразднён, Owner — конфигурацией).
    pub fn change_role(&self, actor_id: i64, target_id: i64, role: UserRole) -> Result<Outcome> {
        self.with(|c| {
            let tx = c.transaction()?;
            let actor = get_user(&tx, actor_id)?;
            let target = get_user(&tx, target_id)?;
            if actor.map(|a| a.role) != Some(UserRole::Owner) {
                return Ok((false, "Только Owner может менять роли.".into()));
            }
            let Some(target) = target else { return Ok((false, "Пользователь не найден.".into())) };
            if role != UserRole::User {
                return Ok((
                    false,
                    if role == UserRole::Vip {
                        "Роль VIP упразднена. Для бета-доступа включите бету пользователю.".into()
                    } else {
                        "Можно назначить только User.".into()
                    },
                ));
            }
            if actor_id == target_id {
                return Ok((false, "Нельзя менять собственную роль.".into()));
            }
            if target.role == UserRole::Owner {
                return Ok((false, "Роль Owner не изменяется.".into()));
            }
            tx.execute("UPDATE users SET role=?1 WHERE id=?2", params![role.as_str(), target_id])?;
            add_audit(&tx, Some(actor_id), "user.role.changed", Some(&target_id.to_string()), Some(role.as_str()))?;
            tx.commit()?;
            Ok((true, "Роль обновлена.".into()))
        })
    }

    pub fn change_beta_access(&self, actor_id: i64, target_id: i64, allowed: bool) -> Result<Outcome> {
        self.with(|c| {
            let tx = c.transaction()?;
            if get_user(&tx, actor_id)?.map(|a| a.role) != Some(UserRole::Owner) {
                return Ok((false, "Только Owner может управлять бета-доступом.".into()));
            }
            if get_user(&tx, target_id)?.is_none() {
                return Ok((false, "Пользователь не найден.".into()));
            }
            tx.execute("UPDATE users SET is_beta_tester=?1 WHERE id=?2", params![allowed as i64, target_id])?;
            add_audit(&tx, Some(actor_id), if allowed { "beta.access.granted" } else { "beta.access.revoked" }, Some(&target_id.to_string()), None)?;
            tx.commit()?;
            Ok((true, if allowed { "Доступ к бета-каналу выдан." } else { "Доступ к бета-каналу отозван." }.into()))
        })
    }

    pub fn set_blocked(&self, actor_id: i64, target_id: i64, blocked: bool) -> Result<Outcome> {
        self.set_access(
            actor_id,
            target_id,
            if blocked { super::access::UserStatus::Banned } else { super::access::UserStatus::Active },
            "Administrative restriction (legacy API)",
            None,
        )
    }

    pub fn revoke_all_sessions(&self, actor_id: i64, target_id: i64) -> Result<Outcome> {
        self.with(|c| {
            let tx = c.transaction()?;
            if get_user(&tx, actor_id)?.map(|a| a.role) != Some(UserRole::Owner) {
                return Ok((false, "Недостаточно прав.".into()));
            }
            if get_user(&tx, target_id)?.is_none() {
                return Ok((false, "Пользователь не найден.".into()));
            }
            let count = tx.execute("UPDATE sessions SET revoked_at=?1 WHERE user_id=?2 AND revoked_at IS NULL", params![now_o(), target_id])?;
            add_audit(&tx, Some(actor_id), "user.sessions.revoked", Some(&target_id.to_string()), Some(&count.to_string()))?;
            tx.commit()?;
            Ok((true, format!("Отозвано сессий: {count}.")))
        })
    }

    /// Пользователь по внутреннему id или по Telegram ID.
    pub fn find_user(&self, key: &str) -> Result<Option<AuthUser>> {
        self.with(|c| {
            let user = c
                .query_row(&format!("SELECT {USER_COLUMNS} FROM users WHERE CAST(id AS TEXT)=?1 OR CAST(telegram_id AS TEXT)=?1 LIMIT 1"), [key], read_user)
                .optional()?;
            match user {
                None => Ok(None),
                Some(mut u) => {
                    u.custom_roles = load_custom_role_names(c, u.id)?;
                    Ok(Some(u))
                }
            }
        })
    }

    pub fn list_audit(&self) -> Result<Vec<AuditEvent>> {
        self.with(|c| {
            let mut st = c.prepare("SELECT id,actor_user_id,action,target,details,created_at FROM audit_events ORDER BY id DESC LIMIT 200")?;
            let r = st
                .query_map([], |r| {
                    Ok(AuditEvent {
                        id: r.get(0)?,
                        actor_user_id: r.get(1)?,
                        action: r.get(2)?,
                        target: r.get(3)?,
                        details: r.get(4)?,
                        created_at: parse_time(&r.get::<_, String>(5)?),
                    })
                })?
                .collect();
            r
        })
    }

    pub fn add_audit(&self, actor: Option<i64>, action: &str, target: Option<&str>, details: Option<&str>) -> Result<()> {
        self.with(|c| add_audit(c, actor, action, target, details))
    }

    // ------------------------------------------------------------ рассылки бота

    /// Кому бот может написать: аккаунты с Telegram ID и те, кто открывал бота (выбрал
    /// язык). Без заблокированных и приостановленных аккаунтов и без тех, кто заблокировал
    /// бота (bot_unreachable — до их следующего сообщения боту).
    pub fn broadcast_recipients(&self, exclude: Option<i64>) -> Result<Vec<i64>> {
        self.with(|c| {
            let mut ids: Vec<i64> = c
                .prepare("SELECT telegram_id FROM users WHERE telegram_id IS NOT NULL UNION SELECT telegram_id FROM bot_languages")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let unreachable: std::collections::HashSet<i64> = c.prepare("SELECT telegram_id FROM bot_unreachable")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            let mut out = Vec::with_capacity(ids.len());
            ids.sort_unstable();
            ids.dedup();
            for tg in ids {
                if tg <= 0 || Some(tg) == exclude || unreachable.contains(&tg) {
                    continue;
                }
                let user: Option<i64> = c.query_row("SELECT id FROM users WHERE telegram_id=?1", [tg], |r| r.get(0)).optional()?;
                if let Some(id) = user {
                    if super::access::effective(c, id)?.status != super::access::UserStatus::Active {
                        continue;
                    }
                }
                out.push(tg);
            }
            Ok(out)
        })
    }

    /// Telegram ответил «бот заблокирован» / «чат не найден»: рассылки этого человека пропускают.
    pub fn mark_bot_unreachable(&self, telegram_id: i64, reason: &str) -> Result<()> {
        self.with(|c| {
            c.execute(
                "INSERT INTO bot_unreachable(telegram_id,reason,since) VALUES(?1,?2,?3) ON CONFLICT(telegram_id) DO UPDATE SET reason=excluded.reason",
                params![telegram_id, reason, now_o()],
            )?;
            Ok(())
        })
    }

    /// Человек снова написал боту — снова получает рассылки.
    pub fn clear_bot_unreachable(&self, telegram_id: i64) -> Result<()> {
        self.with(|c| c.execute("DELETE FROM bot_unreachable WHERE telegram_id=?1", [telegram_id]).map(|_| ()))
    }

    // ------------------------------------------------------------ кастомные роли

    pub fn list_custom_roles(&self) -> Result<Vec<CustomRole>> {
        self.with(|c| {
            let mut st = c.prepare("SELECT id,name,permissions,created_at FROM custom_roles ORDER BY name COLLATE NOCASE")?;
            let r = st
                .query_map([], |r| {
                    Ok(CustomRole {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        permissions: parse_permissions(&r.get::<_, String>(2)?),
                        created_at: parse_time(&r.get::<_, String>(3)?),
                    })
                })?
                .collect();
            r
        })
    }

    pub fn get_user_roles(&self, user_id: i64) -> Result<Vec<AssignedRole>> {
        self.with(|c| {
            let mut st = c.prepare(
                "SELECT r.name, r.permissions, ur.granted_at FROM user_roles ur JOIN custom_roles r ON r.id = ur.role_id WHERE ur.user_id=?1 ORDER BY r.name COLLATE NOCASE",
            )?;
            let r = st
                .query_map([user_id], |r| {
                    Ok(AssignedRole { name: r.get(0)?, permissions: parse_permissions(&r.get::<_, String>(1)?), granted_at: parse_time(&r.get::<_, String>(2)?) })
                })?
                .collect();
            r
        })
    }

    pub fn create_custom_role(&self, actor_id: i64, name: &str) -> Result<(bool, String, Option<CustomRole>)> {
        let Some(clean) = clean_role_name(name) else {
            return Ok((false, "Имя роли: 1–40 символов, буквы, цифры, дефис и подчёркивание.".into(), None));
        };
        if is_system_role_name(&clean) {
            return Ok((false, "Это имя зарезервировано системной ролью (User, VIP, Owner).".into(), None));
        }
        self.with(|c| {
            let tx = c.transaction()?;
            if !is_owner(&tx, actor_id)? {
                return Ok((false, "Только Owner может создавать роли.".into(), None));
            }
            match tx.execute("INSERT INTO custom_roles(name,permissions,created_at) VALUES(?1,'',?2)", params![clean, now_o()]) {
                Ok(_) => {}
                Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == rusqlite::ErrorCode::ConstraintViolation => {
                    return Ok((false, format!("Роль {clean} уже существует."), None));
                }
                Err(e) => return Err(e),
            }
            let id = tx.last_insert_rowid();
            add_audit(&tx, Some(actor_id), "role.created", Some(&clean), None)?;
            tx.commit()?;
            Ok((true, format!("Роль {clean} успешно создана."), Some(CustomRole { id, name: clean.clone(), permissions: vec![], created_at: Utc::now() })))
        })
    }

    pub fn delete_custom_role(&self, actor_id: i64, name: &str) -> Result<Outcome> {
        let Some(clean) = clean_role_name(name).filter(|n| !is_system_role_name(n)) else {
            return Ok((false, "Такой роли не существует.".into()));
        };
        self.with(|c| {
            let tx = c.transaction()?;
            if !is_owner(&tx, actor_id)? {
                return Ok((false, "Только Owner может удалять роли.".into()));
            }
            let Some(id) = find_custom_role_id(&tx, &clean)? else { return Ok((false, format!("Роль {clean} не найдена."))) };
            tx.execute("DELETE FROM custom_roles WHERE id=?1", [id])?;
            add_audit(&tx, Some(actor_id), "role.deleted", Some(&clean), None)?;
            tx.commit()?;
            Ok((true, format!("Роль {clean} удалена вместе со всеми назначениями.")))
        })
    }

    pub fn assign_role(&self, actor_id: i64, target_id: i64, role_name: &str) -> Result<Outcome> {
        let Some(clean) = clean_role_name(role_name) else { return Ok((false, "Некорректное имя роли.".into())) };
        self.with(|c| {
            let tx = c.transaction()?;
            if !is_owner(&tx, actor_id)? {
                return Ok((false, "Только Owner может выдавать роли.".into()));
            }
            let Some(target) = get_user(&tx, target_id)? else { return Ok((false, "Пользователь не найден.".into())) };
            let Some(role_id) = find_custom_role_id(&tx, &clean)? else {
                return Ok((false, format!("Роль {clean} не найдена. Создайте её: /role create {clean}")));
            };
            let count: i64 = tx.query_row("SELECT COUNT(*) FROM user_roles WHERE user_id=?1 AND role_id=?2", params![target_id, role_id], |r| r.get(0))?;
            if count > 0 {
                return Ok((false, format!("У пользователя уже есть роль {clean}.")));
            }
            tx.execute("INSERT INTO user_roles(user_id,role_id,granted_by,granted_at) VALUES(?1,?2,?3,?4)", params![target_id, role_id, actor_id, now_o()])?;
            add_audit(&tx, Some(actor_id), "role.assigned", Some(&clean), Some(&target.id.to_string()))?;
            tx.commit()?;
            Ok((true, format!("Пользователю {} успешно выдана роль {clean}.", target.display_name)))
        })
    }

    pub fn unassign_role(&self, actor_id: i64, target_id: i64, role_name: &str) -> Result<Outcome> {
        let Some(clean) = clean_role_name(role_name) else { return Ok((false, "Некорректное имя роли.".into())) };
        self.with(|c| {
            let tx = c.transaction()?;
            if !is_owner(&tx, actor_id)? {
                return Ok((false, "Только Owner может снимать роли.".into()));
            }
            let Some(target) = get_user(&tx, target_id)? else { return Ok((false, "Пользователь не найден.".into())) };
            let Some(role_id) = find_custom_role_id(&tx, &clean)? else { return Ok((false, format!("Роль {clean} не найдена."))) };
            if tx.execute("DELETE FROM user_roles WHERE user_id=?1 AND role_id=?2", params![target_id, role_id])? == 0 {
                return Ok((false, format!("У пользователя нет роли {clean}.")));
            }
            add_audit(&tx, Some(actor_id), "role.unassigned", Some(&clean), Some(&target.id.to_string()))?;
            tx.commit()?;
            Ok((true, format!("С пользователя {} снята роль {clean}.", target.display_name)))
        })
    }

    pub fn change_role_permission(&self, actor_id: i64, role_name: &str, permission: &str, grant: bool) -> Result<Outcome> {
        let Some(role) = clean_role_name(role_name) else { return Ok((false, "Некорректное имя роли.".into())) };
        let Some(perm) = clean_permission_name(permission) else {
            return Ok((false, "Имя права: 1–64 символа, буквы, цифры, дефис и подчёркивание.".into()));
        };
        self.with(|c| {
            let tx = c.transaction()?;
            if !is_owner(&tx, actor_id)? {
                return Ok((false, "Только Owner может управлять правами ролей.".into()));
            }
            let Some(role_id) = find_custom_role_id(&tx, &role)? else { return Ok((false, format!("Роль {role} не найдена."))) };
            let stored: Option<String> = tx.query_row("SELECT permissions FROM custom_roles WHERE id=?1", [role_id], |r| r.get(0)).optional()?;
            let mut permissions = parse_permissions(&stored.unwrap_or_default());
            if grant {
                if permissions.iter().any(|p| p.eq_ignore_ascii_case(&perm)) {
                    return Ok((false, format!("У роли {role} уже есть право {perm}.")));
                }
                permissions.push(perm.clone());
            } else {
                let before = permissions.len();
                permissions.retain(|p| !p.to_lowercase().eq(&perm));
                if before - permissions.len() != 1 {
                    return Ok((false, format!("У роли {role} нет права {perm}.")));
                }
            }
            tx.execute("UPDATE custom_roles SET permissions=?1 WHERE id=?2", params![permissions.join(","), role_id])?;
            add_audit(&tx, Some(actor_id), if grant { "role.permission.granted" } else { "role.permission.revoked" }, Some(&role), Some(&perm))?;
            tx.commit()?;
            Ok((true, if grant { format!("Роли {role} выдано право {perm}.") } else { format!("С роли {role} снято право {perm}.") }))
        })
    }

    /// Owner имеет всё; остальные — по спискам прав своих кастомных ролей.
    pub fn has_permission(&self, user_id: i64, permission: &str) -> Result<bool> {
        self.with(|c| {
            let Some(user) = get_user(c, user_id)? else { return Ok(false) };
            if user.role == UserRole::Owner {
                return Ok(true);
            }
            let count: i64 = c.query_row(
                "SELECT COUNT(*) FROM user_roles ur JOIN custom_roles r ON r.id = ur.role_id WHERE ur.user_id=?1 AND instr(',' || r.permissions || ',', ',' || ?2 || ',') > 0",
                params![user_id, permission],
                |r| r.get(0),
            )?;
            Ok(count > 0)
        })
    }

    pub fn find_custom_role(&self, name: &str) -> Result<Option<CustomRole>> {
        let Some(clean) = clean_role_name(name) else { return Ok(None) };
        self.with(|c| {
            c.query_row("SELECT id,name,permissions,created_at FROM custom_roles WHERE name=?1 COLLATE NOCASE", [clean], |r| {
                Ok(CustomRole {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    permissions: parse_permissions(&r.get::<_, String>(2)?),
                    created_at: parse_time(&r.get::<_, String>(3)?),
                })
            })
            .optional()
        })
    }

    pub(crate) fn session_hours(&self) -> i64 {
        self.owner_session_hours
    }

    pub(crate) fn with_conn<R>(&self, f: impl FnOnce(&mut Connection) -> rusqlite::Result<R>) -> Result<R> {
        self.with(f)
    }
}

/// Сессия: 32 случайных байта в base64; в базе только хеш. У владельца сессия короче.
pub(crate) fn create_session(tx: &Transaction<'_>, mut user: AuthUser, owner_hours: i64) -> rusqlite::Result<LoginResult> {
    use base64::Engine;
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let token = base64::engine::general_purpose::STANDARD.encode(bytes);
    let expires = Utc::now() + Duration::hours(if user.role == UserRole::Owner { owner_hours } else { 12 });
    let now = now_o();
    tx.execute("INSERT INTO sessions(token_hash,user_id,created_at,expires_at) VALUES(?1,?2,?3,?4)", params![hash(&token), user.id, now, format_o(expires)])?;
    tx.execute("UPDATE users SET last_login_at=?1 WHERE id=?2", params![now, user.id])?;
    user.last_login_at = Some(Utc::now());
    Ok(LoginResult { token, expires_at: expires, user })
}

fn initialize(c: &Connection) -> Result<()> {
    // e_sqlite3 у C#-сервера собран с FOREIGN_KEYS=1: каскадные удаления ролей рассчитаны на это
    c.execute_batch("PRAGMA foreign_keys=ON;")?;
    c.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))?;
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS users (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            telegram_id INTEGER NULL UNIQUE,
            display_name TEXT NOT NULL,
            role TEXT NOT NULL CHECK(role IN ('User','VIP','Owner')),
            is_blocked INTEGER NOT NULL DEFAULT 0,
            is_beta_tester INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL,
            last_login_at TEXT NULL
        );
        CREATE TABLE IF NOT EXISTS login_challenges (
            request_id TEXT PRIMARY KEY,
            code_hash TEXT NOT NULL,
            display_name TEXT NOT NULL,
            expires_at TEXT NOT NULL,
            consumed_at TEXT NULL
        );
        CREATE TABLE IF NOT EXISTS telegram_auth_challenges (
            request_id TEXT PRIMARY KEY,
            code_hash TEXT NOT NULL,
            telegram_id INTEGER NULL,
            username TEXT NULL,
            first_name TEXT NULL,
            bot_chat_id TEXT NULL,
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            expires_at TEXT NOT NULL,
            consumed_at TEXT NULL,
            confirmed_at TEXT NULL,
            declined_at TEXT NULL,
            subscription_checked INTEGER NULL
        );
        CREATE INDEX IF NOT EXISTS ix_telegram_auth_challenges_expiry ON telegram_auth_challenges(expires_at);
        CREATE TABLE IF NOT EXISTS sessions (
            token_hash TEXT PRIMARY KEY,
            user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            created_at TEXT NOT NULL,
            expires_at TEXT NOT NULL,
            revoked_at TEXT NULL
        );
        CREATE INDEX IF NOT EXISTS ix_sessions_user_id ON sessions(user_id);
        CREATE TABLE IF NOT EXISTS favorites (
            user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            resource_id TEXT NOT NULL,
            created_at TEXT NOT NULL,
            PRIMARY KEY(user_id, resource_id)
        );
        CREATE INDEX IF NOT EXISTS ix_favorites_user_id ON favorites(user_id);
        CREATE TABLE IF NOT EXISTS audit_events (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            actor_user_id INTEGER NULL,
            action TEXT NOT NULL,
            target TEXT NULL,
            details TEXT NULL,
            created_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS ix_audit_created_at ON audit_events(created_at DESC);
        CREATE TABLE IF NOT EXISTS devices (
            user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
            device_id_hash TEXT NOT NULL,
            device_label TEXT NULL,
            bound_at TEXT NOT NULL,
            last_seen_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS device_unbind_attempts (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            telegram_id INTEGER NOT NULL,
            created_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS ix_device_unbind_attempts ON device_unbind_attempts(telegram_id,created_at);
        CREATE TABLE IF NOT EXISTS bot_unreachable (
            telegram_id INTEGER PRIMARY KEY,
            reason TEXT NOT NULL,
            since TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS bot_languages (
            telegram_id INTEGER PRIMARY KEY,
            language TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS custom_roles (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL UNIQUE COLLATE NOCASE,
            permissions TEXT NOT NULL DEFAULT '',
            created_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS user_roles (
            user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
            role_id INTEGER NOT NULL REFERENCES custom_roles(id) ON DELETE CASCADE,
            granted_by INTEGER NULL,
            granted_at TEXT NOT NULL,
            PRIMARY KEY(user_id, role_id)
        );
        CREATE INDEX IF NOT EXISTS ix_user_roles_role_id ON user_roles(role_id);",
    )?;
    add_missing_columns(
        c,
        "telegram_auth_challenges",
        &[
            ("bot_chat_id", "TEXT NULL"),
            ("declined_at", "TEXT NULL"),
            ("attempts", "INTEGER NOT NULL DEFAULT 0"),
            ("device_hash", "TEXT NULL"),
            ("device_label", "TEXT NULL"),
            ("request_ip", "TEXT NULL"),
            ("match_number", "INTEGER NULL"),
            ("decline_reason", "TEXT NULL"),
        ],
    )?;
    add_missing_columns(c, "users", &[("is_beta_tester", "INTEGER NOT NULL DEFAULT 0")])?;
    upgrade_role_schema(c)?;
    // VIP упразднён: бывшие VIP становятся обычными пользователями
    c.execute("UPDATE users SET role='User' WHERE role='VIP'", [])?;
    Ok(())
}

fn add_missing_columns(c: &Connection, table: &str, columns: &[(&str, &str)]) -> Result<()> {
    let existing: Vec<String> = {
        let mut st = c.prepare(&format!("PRAGMA table_info({table})"))?;
        let r = st.query_map([], |r| r.get::<_, String>(1))?.collect::<rusqlite::Result<Vec<_>>>()?;
        r
    };
    for (name, ty) in columns {
        if !existing.iter().any(|e| e.eq_ignore_ascii_case(name)) {
            c.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {name} {ty}"))?;
        }
    }
    Ok(())
}

/// Исторические схемы знали роли User/Admin/Owner и User/Admin/BetaTester/Creator.
/// Текущая — User/VIP/Owner. Перестройка таблицы идёт в транзакции и с выключенными
/// внешними ключами, иначе DROP TABLE users унёс бы избранное и сессии.
fn upgrade_role_schema(c: &Connection) -> Result<()> {
    let sql: Option<String> = c.query_row("SELECT sql FROM sqlite_master WHERE type='table' AND name='users'", [], |r| r.get(0)).optional()?;
    let Some(sql) = sql else { return Ok(()) };
    if sql.to_lowercase().contains(&"CHECK(role IN ('User','VIP','Owner'))".to_lowercase()) {
        return Ok(());
    }
    c.execute_batch("PRAGMA foreign_keys=OFF;")?;
    let result = c.execute_batch(
        "BEGIN;
        CREATE TABLE users_new (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            telegram_id INTEGER NULL UNIQUE,
            display_name TEXT NOT NULL,
            role TEXT NOT NULL CHECK(role IN ('User','VIP','Owner')),
            is_blocked INTEGER NOT NULL DEFAULT 0,
            is_beta_tester INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL,
            last_login_at TEXT NULL
        );
        INSERT INTO users_new(id,telegram_id,display_name,role,is_blocked,is_beta_tester,created_at,last_login_at)
            SELECT id,telegram_id,display_name,
                   CASE role WHEN 'BetaTester' THEN 'VIP' WHEN 'Creator' THEN 'Owner' WHEN 'Owner' THEN 'Owner' WHEN 'VIP' THEN 'VIP' ELSE 'User' END,
                   is_blocked,
                   CASE WHEN is_beta_tester IS NULL THEN 0 ELSE is_beta_tester END,
                   created_at,last_login_at FROM users;
        DROP TABLE users;
        ALTER TABLE users_new RENAME TO users;
        CREATE INDEX IF NOT EXISTS ix_sessions_user_id ON sessions(user_id);
        COMMIT;",
    );
    if result.is_err() {
        let _ = c.execute_batch("ROLLBACK;");
    }
    // Соединение живёт дальше: внешние ключи возвращаются
    c.execute_batch("PRAGMA foreign_keys=ON;")?;
    result?;
    Ok(())
}
