//! One account per installation scope unless a live server-side Owner session sponsors it.
//! Scope is the existing random device identity, never an IP/HWID or a cached client role.
use super::{
    identity::{hash, IdentityStore},
    models::{LoginResult, UserRole},
};
use crate::time::now_o;
use rusqlite::{params, Connection, OptionalExtension, Transaction};

pub(crate) fn initialize(c: &Connection) -> rusqlite::Result<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS session_scopes (
        token_hash TEXT PRIMARY KEY, device_hash TEXT NOT NULL, owner_hash TEXT NULL);
        CREATE INDEX IF NOT EXISTS ix_session_scopes_device ON session_scopes(device_hash);
        CREATE INDEX IF NOT EXISTS ix_session_scopes_owner ON session_scopes(owner_hash);
        CREATE INDEX IF NOT EXISTS ix_devices_device_hash ON devices(device_id_hash);
        CREATE TABLE IF NOT EXISTS challenge_scopes (request_id TEXT PRIMARY KEY, owner_hash TEXT NOT NULL);",
    )
}

fn valid_owner(c: &Connection, owner_hash: &str, device_hash: Option<&str>) -> rusqlite::Result<bool> {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM sessions s JOIN users u ON u.id=s.user_id
        JOIN devices d ON d.user_id=u.id WHERE s.token_hash=?1 AND s.revoked_at IS NULL AND s.expires_at>?2
        AND u.role='Owner' AND u.is_blocked=0 AND (?3 IS NULL OR d.device_id_hash=?3)
        AND NOT EXISTS(SELECT 1 FROM user_access a WHERE a.user_id=u.id AND a.status<>'Active'))",
        params![owner_hash, now_o(), device_hash],
        |r| r.get(0),
    )
}

pub(crate) fn scope_is_valid(c: &Connection, token_hash: &str) -> rusqlite::Result<bool> {
    let owner: Option<(Option<String>, String)> =
        c.query_row("SELECT owner_hash,device_hash FROM session_scopes WHERE token_hash=?1", [token_hash], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    match owner {
        Some((Some(owner), device)) => valid_owner(c, &owner, Some(&device)),
        _ => Ok(true), // Legacy unscoped tokens remain compatible until next completed login.
    }
}

/// Adopt an already authenticated legacy token at its first request, atomically.
/// No startup-wide logout: the account actually in use wins when no live Owner exists.
pub(crate) fn authenticate_scope(c:&mut Connection,token_hash:&str)->rusqlite::Result<bool> {
    let present:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM session_scopes WHERE token_hash=?1)",[token_hash],|r|r.get(0))?;
    if present {return scope_is_valid(c,token_hash);}
    let row:Option<(i64,Option<String>,Option<i64>)>=c.query_row("SELECT s.user_id,d.device_id_hash,u.telegram_id FROM sessions s JOIN users u ON u.id=s.user_id LEFT JOIN devices d ON d.user_id=u.id WHERE s.token_hash=?1",[token_hash],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
    let Some((user,Some(device),_))=row else {
        // Unbound Telegram tokens need real reauthentication. Local dev tokens are
        // issued only by development-only endpoints and carry no installation scope.
        return Ok(row.is_some_and(|(_,_,telegram)|telegram.is_none()));
    };
    let tx=c.transaction()?;
    let owner:Option<String>=tx.query_row("SELECT s.token_hash FROM sessions s JOIN users u ON u.id=s.user_id JOIN devices d ON d.user_id=u.id
        WHERE d.device_id_hash=?1 AND u.role='Owner' AND u.is_blocked=0 AND s.revoked_at IS NULL AND s.expires_at>?2
        AND NOT EXISTS(SELECT 1 FROM user_access a WHERE a.user_id=u.id AND a.status<>'Active') ORDER BY s.created_at DESC LIMIT 1",
        params![device,now_o()],|r|r.get(0)).optional()?;
    if owner.is_none() {
        tx.execute("UPDATE sessions SET revoked_at=?1 WHERE revoked_at IS NULL AND user_id<>?2 AND user_id IN(SELECT user_id FROM devices WHERE device_id_hash=?3)",params![now_o(),user,device])?;
    }
    tx.execute("INSERT OR IGNORE INTO session_scopes(token_hash,device_hash,owner_hash)
        SELECT s.token_hash,?1,?2 FROM sessions s JOIN devices d ON d.user_id=s.user_id
        WHERE d.device_id_hash=?1 AND s.revoked_at IS NULL AND s.expires_at>?3",params![device,owner,now_o()])?;
    tx.execute("INSERT INTO audit_events(actor_user_id,action,target,details,created_at) VALUES(?1,'session.scope.migrated',?2,?3,?4)",params![user,user.to_string(),if owner.is_some(){"verified legacy Owner group"}else{"single account"},now_o()])?;
    tx.commit()?;
    scope_is_valid(c,token_hash)
}

pub(crate) fn apply(tx: &Transaction<'_>, result: &LoginResult, device: &str, request_id: &str) -> rusqlite::Result<()> {
    let token_hash = hash(&result.token);
    let proof: Option<String> = tx.query_row("SELECT owner_hash FROM challenge_scopes WHERE request_id=?1", [request_id], |r| r.get(0)).optional()?;
    let controller = if result.user.role == UserRole::Owner {
        Some(token_hash.clone())
    } else if let Some(owner) = proof {
        if valid_owner(tx, &owner, Some(device))? {
            Some(owner)
        } else {
            None
        }
    } else {
        None
    };
    if controller.is_none() {
        // Enforced only after actual Telegram confirmation, never on unauthenticated start.
        tx.execute(
            "UPDATE sessions SET revoked_at=?1 WHERE revoked_at IS NULL AND token_hash<>?2
            AND (token_hash IN(SELECT token_hash FROM session_scopes WHERE device_hash=?3)
            OR user_id IN(SELECT user_id FROM devices WHERE device_id_hash=?3))",
            params![now_o(), token_hash, device],
        )?;
    } else {
        // Expired/revoked/demoted sponsors must not be resurrected by a later Owner login.
        tx.execute(
            "UPDATE sessions SET revoked_at=?1 WHERE revoked_at IS NULL AND token_hash IN(
            SELECT sc.token_hash FROM session_scopes sc LEFT JOIN sessions sponsor ON sponsor.token_hash=sc.owner_hash
            LEFT JOIN users u ON u.id=sponsor.user_id WHERE sc.device_hash=?2 AND sc.owner_hash IS NOT NULL AND
            (sponsor.token_hash IS NULL OR sponsor.revoked_at IS NOT NULL OR sponsor.expires_at<=?1 OR u.role<>'Owner' OR u.is_blocked<>0
            OR EXISTS(SELECT 1 FROM user_access a WHERE a.user_id=u.id AND a.status<>'Active')))",
            params![now_o(), device],
        )?;
        // Owner reauthentication transfers only already authenticated sessions of this installation.
        tx.execute(
            "INSERT OR IGNORE INTO session_scopes(token_hash,device_hash,owner_hash)
            SELECT s.token_hash,?1,?2 FROM sessions s JOIN devices d ON d.user_id=s.user_id
            WHERE d.device_id_hash=?1 AND s.revoked_at IS NULL AND s.expires_at>?3",
            params![device, controller, now_o()],
        )?;
        tx.execute("UPDATE session_scopes SET owner_hash=?1 WHERE device_hash=?2", params![controller, device])?;
    }
    tx.execute("INSERT OR REPLACE INTO session_scopes(token_hash,device_hash,owner_hash) VALUES(?1,?2,?3)", params![token_hash, device, controller])?;
    tx.execute("DELETE FROM challenge_scopes WHERE request_id=?1", [request_id])?;
    tx.execute("DELETE FROM challenge_scopes WHERE request_id NOT IN(SELECT request_id FROM telegram_auth_challenges)", [])?;
    tx.execute("DELETE FROM session_scopes WHERE token_hash NOT IN(SELECT token_hash FROM sessions)", [])?;
    Ok(())
}

impl IdentityStore {
    /// Validate the real Owner token and its device binding, store only its hash.
    pub fn sponsor_challenge(&self, request_id: &str, device: &str, owner_token: &str) -> anyhow::Result<bool> {
        self.with_conn(|c| {
            let owner = hash(owner_token);
            if !valid_owner(c, &owner, Some(device))? {
                return Ok(false);
            }
            let exists: bool = c.query_row(
                "SELECT EXISTS(SELECT 1 FROM telegram_auth_challenges WHERE request_id=?1 AND device_hash=?2 AND consumed_at IS NULL AND expires_at>?3)",
                params![request_id, device, now_o()],
                |r| r.get(0),
            )?;
            if !exists {
                return Ok(false);
            }
            c.execute("INSERT OR REPLACE INTO challenge_scopes(request_id,owner_hash) VALUES(?1,?2)", params![request_id, owner])?;
            Ok(true)
        })
    }

    pub fn can_use_several_accounts(&self, token: &str) -> anyhow::Result<bool> {
        self.with_conn(|c| {
            let token_hash=hash(token);
            let own:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM sessions s JOIN users u ON u.id=s.user_id WHERE s.token_hash=?1 AND s.revoked_at IS NULL AND s.expires_at>?2 AND u.role='Owner' AND u.is_blocked=0 AND NOT EXISTS(SELECT 1 FROM user_access a WHERE a.user_id=u.id AND a.status<>'Active'))",params![token_hash,now_o()],|r|r.get(0))?;
            if own {return Ok(true);}
            let scope:Option<(String,String)>=c.query_row("SELECT sc.owner_hash,sc.device_hash FROM session_scopes sc JOIN sessions s ON s.token_hash=sc.token_hash JOIN users u ON u.id=s.user_id WHERE sc.token_hash=?1 AND sc.owner_hash IS NOT NULL AND s.revoked_at IS NULL AND s.expires_at>?2 AND u.is_blocked=0 AND NOT EXISTS(SELECT 1 FROM user_access a WHERE a.user_id=u.id AND a.status<>'Active')",params![token_hash,now_o()],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
            match scope {Some((owner,device))=>valid_owner(c,&owner,Some(&device)),None=>Ok(false)}
        })
    }
}
