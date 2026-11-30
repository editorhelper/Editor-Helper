//! Статус аккаунта и отдельная ручная IP-политика. Старый is_blocked синхронизирован
//! для совместимости; схемы/данные пользователей не удаляются.
use super::{identity::IdentityStore, models::Outcome};
use crate::{app::IpRule, time::now_o};
use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::net::IpAddr;

pub const RESTRICTED: &str = "Ваш доступ к Editor Helper ограничен. Для уточнения причины обратитесь в поддержку";
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UserStatus {
    Active,
    Suspended,
    Banned,
}
impl UserStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "Active",
            Self::Suspended => "Suspended",
            Self::Banned => "Banned",
        }
    }
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccessState {
    pub status: UserStatus,
    pub reason: Option<String>,
    pub until: Option<String>,
    pub changed_by: Option<i64>,
    pub changed_at: Option<String>,
}
impl Default for AccessState {
    fn default() -> Self {
        Self { status: UserStatus::Active, reason: None, until: None, changed_by: None, changed_at: None }
    }
}

pub(crate) fn initialize(c: &Connection) -> Result<()> {
    let exists: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='user_access')", [], |r| r.get(0))?;
    if !exists {
        let users: i64 = c.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))?;
        if users > 0 {
            if let Some(path) = c.path().filter(|s| !s.is_empty() && *s != ":memory:") {
                let folder = std::path::Path::new(path).parent().unwrap().join("backups");
                std::fs::create_dir_all(&folder)?;
                let backup = folder.join(format!("identity-pre-access-{}.db", uuid::Uuid::new_v4()));
                c.backup("main", &backup, None::<fn(rusqlite::backup::Progress)>)?;
            }
        }
    }
    c.execute_batch(
        "BEGIN IMMEDIATE;
      CREATE TABLE IF NOT EXISTS user_access (
        user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
        status TEXT NOT NULL CHECK(status IN ('Active','Suspended','Banned')),
        reason TEXT, until_at TEXT, changed_by INTEGER, changed_at TEXT NOT NULL);
      CREATE INDEX IF NOT EXISTS ix_access_expiry ON user_access(status,until_at);
      INSERT OR IGNORE INTO user_access(user_id,status,reason,changed_at)
        SELECT id,'Banned','Imported existing restriction',strftime('%Y-%m-%dT%H:%M:%fZ','now') FROM users WHERE is_blocked<>0;
      CREATE TABLE IF NOT EXISTS user_ip_history (
        user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE, ip TEXT NOT NULL,
        first_seen TEXT NOT NULL,last_seen TEXT NOT NULL, PRIMARY KEY(user_id,ip));
      CREATE INDEX IF NOT EXISTS ix_user_ip_seen ON user_ip_history(last_seen);
      CREATE TABLE IF NOT EXISTS access_ip_rules (
        id INTEGER PRIMARY KEY AUTOINCREMENT,cidr TEXT NOT NULL,reason TEXT NOT NULL,
        created_by INTEGER NOT NULL,created_at TEXT NOT NULL,expires_at TEXT,revoked_at TEXT);
      CREATE INDEX IF NOT EXISTS ix_access_ip_active ON access_ip_rules(revoked_at,expires_at);
      COMMIT;",
    )?;
    Ok(())
}

pub(crate) fn effective(c: &Connection, id: i64) -> rusqlite::Result<AccessState> {
    let mut state = c
        .prepare_cached("SELECT status,reason,until_at,changed_by,changed_at FROM user_access WHERE user_id=?1")?
        .query_row([id], |r| {
            let value: String = r.get(0)?;
            Ok(AccessState {
                status: match value.as_str() {
                    "Suspended" => UserStatus::Suspended,
                    "Banned" => UserStatus::Banned,
                    _ => UserStatus::Active,
                },
                reason: r.get(1)?,
                until: r.get(2)?,
                changed_by: r.get(3)?,
                changed_at: r.get(4)?,
            })
        })
        .optional()?
        .unwrap_or_default();
    if state.status == UserStatus::Suspended && state.until.as_ref().and_then(|s| DateTime::parse_from_rfc3339(s).ok()).is_some_and(|t| t <= Utc::now()) {
        // Старые сессии не восстанавливаются: после окончания ограничения нужен новый вход.
        c.execute("UPDATE user_access SET status='Active',until_at=NULL,changed_by=NULL,changed_at=?1 WHERE user_id=?2", params![now_o(), id])?;
        c.execute("UPDATE users SET is_blocked=0 WHERE id=?1", [id])?;
        audit(c, None, "user.suspension.expired", &id.to_string(), None)?;
        state.status = UserStatus::Active;
        state.until = None;
        state.changed_by = None;
    }
    // Старый /block или старый сервер также не должны обходить ограничения.
    let legacy: bool = c.query_row("SELECT is_blocked<>0 FROM users WHERE id=?1", [id], |r| r.get(0)).optional()?.unwrap_or(false);
    if legacy && state.status == UserStatus::Active {
        state.status = UserStatus::Banned;
    }
    Ok(state)
}
fn audit(c: &Connection, actor: Option<i64>, action: &str, target: &str, details: Option<&str>) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO audit_events(actor_user_id,action,target,details,created_at) VALUES(?1,?2,?3,?4,?5)",
        params![actor, action, target, details, now_o()],
    )?;
    Ok(())
}
fn owner(c: &Connection, actor: i64) -> rusqlite::Result<bool> {
    Ok(c.query_row("SELECT role='Owner' AND is_blocked=0 FROM users WHERE id=?1", [actor], |r| r.get(0)).optional()?.unwrap_or(false))
}
pub fn clean_reason(s: &str) -> Option<String> {
    let s = s.trim();
    (!s.is_empty() && s.chars().count() <= 500 && !s.chars().any(char::is_control)).then(|| s.to_string())
}
impl IdentityStore {
    pub fn has_ip_rules(&self) -> bool {
        self.has_ip_rules.load(std::sync::atomic::Ordering::Acquire)
    }
    pub fn mutate_favorite_checked(&self, token: &str, resource: &str, add: bool) -> Result<bool> {
        self.with_conn(|c| {
            let tx=c.transaction()?;
            let id=tx.query_row("SELECT s.user_id FROM sessions s JOIN users u ON u.id=s.user_id WHERE s.token_hash=?1 AND s.revoked_at IS NULL AND s.expires_at>?2 AND u.is_blocked=0 AND NOT EXISTS(SELECT 1 FROM user_access a WHERE a.user_id=u.id AND a.status<>'Active')",params![super::identity::hash(token),now_o()],|r|r.get::<_,i64>(0)).optional()?;
            let Some(id)=id else { return Ok(false); };
            if !super::account_scope::scope_is_valid(&tx,&super::identity::hash(token))? {return Ok(false);}
            if add { tx.execute("INSERT OR IGNORE INTO favorites(user_id,resource_id,created_at) VALUES(?1,?2,?3)",params![id,resource,now_o()])?; }
            else { tx.execute("DELETE FROM favorites WHERE user_id=?1 AND resource_id=?2",params![id,resource])?; }
            tx.commit()?;Ok(true)
        })
    }
    pub fn prune_ip_history(&self) -> Result<()> {
        self.with_conn(|c| {
            let cutoff = crate::time::format_o(Utc::now() - chrono::Duration::days(30));
            c.execute("DELETE FROM user_ip_history WHERE last_seen<?1", [cutoff])?;
            Ok(())
        })?;
        self.ip_seen.lock().unwrap_or_else(|e| e.into_inner()).retain(|_, t| t.elapsed() < std::time::Duration::from_secs(300));
        Ok(())
    }
    pub fn admin_access_states(&self, ids: &[i64]) -> Result<std::collections::HashMap<i64, AccessState>> {
        self.with_conn(|c| {
            let mut result = std::collections::HashMap::new();
            // The users search returns at most 200 rows. Look up only that page using
            // the primary key, rather than scanning every historical restriction.
            for &id in ids {
                result.insert(id, effective(c, id)?);
            }
            Ok(result)
        })
    }
    pub fn access_state(&self, id: i64) -> Result<AccessState> {
        self.with_conn(|c| effective(c, id))
    }
    pub fn access_for_telegram(&self, id: i64) -> Result<AccessState> {
        self.with_conn(|c| {
            let user = c.prepare_cached("SELECT id FROM users WHERE telegram_id=?1")?.query_row([id], |r| r.get(0)).optional()?;
            match user {
                Some(id) => effective(c, id),
                None => Ok(AccessState::default()),
            }
        })
    }
    /// Включает отозванные сессии: известный заблокированный токен получает понятный 423.
    pub fn access_for_token(&self, token: &str) -> Result<AccessState> {
        self.with_conn(|c| {
            let id = c
                .prepare_cached("SELECT user_id FROM sessions WHERE token_hash=?1 AND expires_at>?2")?
                .query_row(params![super::identity::hash(token), now_o()], |r| r.get(0))
                .optional()?;
            match id {
                Some(id) => effective(c, id),
                None => Ok(AccessState::default()),
            }
        })
    }
    pub fn set_access(&self, actor: i64, target: i64, status: UserStatus, reason: &str, until: Option<&str>) -> Result<Outcome> {
        let reason = if status == UserStatus::Active { Some(reason.trim().to_string()) } else { clean_reason(reason) };
        let Some(reason) = reason else { return Ok((false, "Укажите причину (1–500 символов).".into())) };
        let until = until.and_then(|s| DateTime::parse_from_rfc3339(s).ok()).map(|t| crate::time::format_o(t.with_timezone(&Utc)));
        if status == UserStatus::Suspended && !until.as_ref().and_then(|t| DateTime::parse_from_rfc3339(t).ok()).is_some_and(|t| t > Utc::now()) {
            return Ok((false, "Укажите будущую дату окончания ограничения.".into()));
        }
        self.with_conn(|c| {
            let tx=c.transaction()?;
            if !owner(&tx,actor)? { return Ok((false,"Требуется Owner.".into())); }
            let role:Option<String>=tx.query_row("SELECT role FROM users WHERE id=?1",[target],|r|r.get(0)).optional()?;
            if role.is_none() || role.as_deref()==Some("Owner") || target==actor { return Ok((false,"Нельзя ограничить этого пользователя.".into())); }
            let deadline=if status==UserStatus::Suspended { until.as_deref() } else { None };
            tx.execute("INSERT INTO user_access(user_id,status,reason,until_at,changed_by,changed_at) VALUES(?1,?2,?3,?4,?5,?6)
              ON CONFLICT(user_id) DO UPDATE SET status=excluded.status,reason=excluded.reason,until_at=excluded.until_at,changed_by=excluded.changed_by,changed_at=excluded.changed_at",
              params![target,status.as_str(),reason,deadline,actor,now_o()])?;
            tx.execute("UPDATE users SET is_blocked=?1 WHERE id=?2",params![(status!=UserStatus::Active) as i64,target])?;
            tx.execute("UPDATE sessions SET revoked_at=?1 WHERE user_id=?2 AND revoked_at IS NULL",params![now_o(),target])?;
            tx.execute("UPDATE telegram_auth_challenges SET declined_at=?1,consumed_at=?1 WHERE telegram_id=(SELECT telegram_id FROM users WHERE id=?2) AND consumed_at IS NULL",params![now_o(),target])?;
            audit(&tx,Some(actor),match status {UserStatus::Active=>"user.unblocked",UserStatus::Suspended=>"user.suspended",UserStatus::Banned=>"user.blocked"},&target.to_string(),Some(&json!({"status":status,"reason":reason,"until":deadline}).to_string()))?;
            tx.commit()?;
            Ok((true,"Статус доступа обновлён; прежние сессии отозваны.".into()))
        })
    }
    pub fn active_sessions(&self, id: i64) -> Result<Vec<Value>> {
        self.with_conn(|c| {
            c.prepare_cached(
                "SELECT created_at,expires_at FROM sessions WHERE user_id=?1 AND revoked_at IS NULL AND expires_at>?2 ORDER BY created_at DESC LIMIT 100",
            )?
            .query_map(params![id, now_o()], |r| Ok(json!({"createdAt":r.get::<_,String>(0)?,"expiresAt":r.get::<_,String>(1)?})))?
            .collect()
        })
    }
    pub fn record_ip(&self, id: i64, ip: IpAddr) -> Result<()> {
        {
            let cache = self.ip_seen.lock().unwrap_or_else(|e| e.into_inner());
            if cache.get(&(id, ip)).is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(300)) {
                return Ok(());
            }
        }
        self.with_conn(|c| {
            let ip = ip.to_string();
            let now = now_o();
            let cutoff = crate::time::format_o(Utc::now() - chrono::Duration::days(30));
            let touch = crate::time::format_o(Utc::now() - chrono::Duration::minutes(5));
            c.execute(
                "INSERT INTO user_ip_history(user_id,ip,first_seen,last_seen) VALUES(?1,?2,?3,?3)
              ON CONFLICT(user_id,ip) DO UPDATE SET last_seen=excluded.last_seen WHERE user_ip_history.last_seen<?4",
                params![id, ip, now, touch],
            )?;
            c.execute("DELETE FROM user_ip_history WHERE last_seen<?1", [cutoff])?;
            c.execute(
                "DELETE FROM user_ip_history WHERE user_id=?1 AND ip NOT IN (SELECT ip FROM user_ip_history WHERE user_id=?1 ORDER BY last_seen DESC LIMIT 64)",
                [id],
            )?;
            c.execute("DELETE FROM user_ip_history WHERE rowid NOT IN (SELECT rowid FROM user_ip_history ORDER BY last_seen DESC LIMIT 20000)", [])?;
            Ok(())
        })?;
        let mut cache = self.ip_seen.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() >= 20000 {
            cache.retain(|_, t| t.elapsed() < std::time::Duration::from_secs(300));
            if cache.len() >= 20000 {
                cache.clear();
            }
        }
        cache.insert((id, ip), std::time::Instant::now());
        Ok(())
    }
    pub fn ip_history(&self, id: i64) -> Result<Vec<Value>> {
        self.with_conn(|c| {
            let cutoff = crate::time::format_o(Utc::now() - chrono::Duration::days(30));
            c.execute("DELETE FROM user_ip_history WHERE last_seen<?1", [&cutoff])?;
            c.prepare_cached("SELECT ip,first_seen,last_seen FROM user_ip_history WHERE user_id=?1 ORDER BY last_seen DESC LIMIT 64")?
                .query_map([id], |r| Ok(json!({"ip":r.get::<_,String>(0)?,"firstSeen":r.get::<_,String>(1)?,"lastSeen":r.get::<_,String>(2)?})))?
                .collect()
        })
    }
    pub fn ip_denied(&self, ip: IpAddr) -> Result<bool> {
        if !self.has_ip_rules() {
            return Ok(false);
        }
        self.with_conn(|c| {
            let rules = c
                .prepare_cached("SELECT cidr FROM access_ip_rules WHERE revoked_at IS NULL AND (expires_at IS NULL OR expires_at>?1)")?
                .query_map([now_o()], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rules.iter().any(|s| IpRule::parse(s).is_ok_and(|r| r.contains(ip))))
        })
    }
    pub fn ip_rules(&self) -> Result<Vec<Value>> {
        self.with_conn(|c| c.prepare_cached("SELECT id,cidr,reason,created_by,created_at,expires_at,revoked_at FROM access_ip_rules ORDER BY id DESC LIMIT 256")?
          .query_map([],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"cidr":r.get::<_,String>(1)?,"reason":r.get::<_,String>(2)?,"createdBy":r.get::<_,i64>(3)?,"createdAt":r.get::<_,String>(4)?,"expiresAt":r.get::<_,Option<String>>(5)?,"revokedAt":r.get::<_,Option<String>>(6)?})))?.collect())
    }
    pub fn ip_impact(&self, cidr: &str) -> Result<Vec<Value>> {
        let rule = IpRule::parse(cidr).map_err(anyhow::Error::msg)?;
        self.with_conn(|c| {
            let cutoff = crate::time::format_o(Utc::now() - chrono::Duration::days(30));
            c.execute("DELETE FROM user_ip_history WHERE last_seen<?1", [cutoff])?;
            let rows = c
                .prepare_cached("SELECT user_id,ip FROM user_ip_history ORDER BY last_seen DESC LIMIT 20000")?
                .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows.into_iter().filter(|(_, s)| s.parse().is_ok_and(|ip| rule.contains(ip))).map(|(id, ip)| json!({"userId":id,"ip":ip})).collect())
        })
    }
    pub fn add_ip_rule(&self, actor: i64, cidr: &str, reason: &str, expires: Option<&str>) -> Result<Outcome> {
        if IpRule::parse(cidr).is_err() || clean_reason(reason).is_none() {
            return Ok((false, "Проверьте CIDR и причину.".into()));
        }
        if expires.is_some_and(|s| !DateTime::parse_from_rfc3339(s).is_ok_and(|t| t > Utc::now())) {
            return Ok((false, "Некорректный срок IP-ограничения.".into()));
        }
        let expires = expires.and_then(|s| DateTime::parse_from_rfc3339(s).ok()).map(|t| crate::time::format_o(t.with_timezone(&Utc)));
        self.with_conn(|c| {
            let tx = c.transaction()?;
            if !owner(&tx, actor)? {
                return Ok((false, "Требуется Owner.".into()));
            }
            let count: i64 =
                tx.query_row("SELECT COUNT(*) FROM access_ip_rules WHERE revoked_at IS NULL AND (expires_at IS NULL OR expires_at>?1)", [now_o()], |r| {
                    r.get(0)
                })?;
            if count >= 256 {
                return Ok((false, "Достигнут лимит IP-правил.".into()));
            }
            tx.execute(
                "INSERT INTO access_ip_rules(cidr,reason,created_by,created_at,expires_at) VALUES(?1,?2,?3,?4,?5)",
                params![cidr.trim(), reason.trim(), actor, now_o(), expires],
            )?;
            audit(&tx, Some(actor), "ip.blocked", cidr, Some(reason))?;
            tx.commit()?;
            self.has_ip_rules.store(true, std::sync::atomic::Ordering::Release);
            Ok((true, "Отдельное IP-ограничение добавлено.".into()))
        })
    }
    pub fn revoke_ip_rule(&self, actor: i64, id: i64) -> Result<Outcome> {
        self.with_conn(|c| {
            let tx = c.transaction()?;
            if !owner(&tx, actor)? {
                return Ok((false, "Требуется Owner.".into()));
            }
            let n = tx.execute("UPDATE access_ip_rules SET revoked_at=?1 WHERE id=?2 AND revoked_at IS NULL", params![now_o(), id])?;
            audit(&tx, Some(actor), "ip.unblocked", &id.to_string(), None)?;
            tx.commit()?;
            let any: bool = c.query_row(
                "SELECT EXISTS(SELECT 1 FROM access_ip_rules WHERE revoked_at IS NULL AND (expires_at IS NULL OR expires_at>?1))",
                [now_o()],
                |r| r.get(0),
            )?;
            self.has_ip_rules.store(any, std::sync::atomic::Ordering::Release);
            Ok((n > 0, "IP-ограничение снято.".into()))
        })
    }
}
