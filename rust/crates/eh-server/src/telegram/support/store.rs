//! Хранилище техподдержки: `support.db` (SQLite, WAL) в папке данных сервера.
//!
//! Обращения, переписка (с привязкой «сообщение пользователя ⇄ сообщение в теме», чтобы
//! ответы по reply попадали куда надо), сотрудники, состояние диалога с пользователем,
//! ограничения, журнал действий и диагностические данные из приложения.
//! Повтор одного и того же обновления Telegram (сетевой сбой, перезапуск) не создаёт
//! дублей: сообщение уникально по (чат, id сообщения). Номера обращений с 1001.

use std::path::Path;
use std::sync::Mutex;

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    New,
    Waiting,
    InProgress,
    WaitingUser,
    Resolved,
    Closed,
}

impl Status {
    pub const ALL: [Status; 6] = [Status::New, Status::Waiting, Status::InProgress, Status::WaitingUser, Status::Resolved, Status::Closed];

    pub fn code(self) -> &'static str {
        match self {
            Status::New => "new",
            Status::Waiting => "waiting",
            Status::InProgress => "in_progress",
            Status::WaitingUser => "waiting_user",
            Status::Resolved => "resolved",
            Status::Closed => "closed",
        }
    }

    pub fn parse(s: &str) -> Option<Status> {
        Status::ALL.into_iter().find(|x| x.code() == s)
    }

    pub fn label(self) -> &'static str {
        match self {
            Status::New => "Новое",
            Status::Waiting => "Ожидает ответа",
            Status::InProgress => "В работе",
            Status::WaitingUser => "Ожидает пользователя",
            Status::Resolved => "Решено",
            Status::Closed => "Закрыто",
        }
    }

    pub fn is_open(self) -> bool {
        !matches!(self, Status::Closed)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Ticket {
    pub id: i64,
    pub user_tg: i64,
    pub user_chat: i64,
    pub user_name: String,
    pub category: String,
    pub status: Status,
    pub source: String,
    pub diagnostics: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub last_user_at: Option<DateTime<Utc>>,
    pub last_staff_at: Option<DateTime<Utc>>,
    pub closed_at: Option<DateTime<Utc>>,
    pub assignee: Option<i64>,
    pub topic_id: Option<i64>,
    pub card_message_id: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub id: i64,
    pub ticket_id: i64,
    /// user | staff | note | system
    pub direction: String,
    pub author_tg: Option<i64>,
    /// text | photo | video | document | animation | voice | audio
    pub kind: String,
    pub text: Option<String>,
    pub src_chat: i64,
    pub src_message: i64,
    pub dst_chat: Option<i64>,
    pub dst_message: Option<i64>,
    pub delivered: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NewMessage {
    pub direction: &'static str,
    pub author_tg: Option<i64>,
    pub kind: String,
    pub text: Option<String>,
    pub file_id: Option<String>,
    pub file_name: Option<String>,
    pub file_size: Option<i64>,
    pub media_group: Option<String>,
    pub src_chat: i64,
    pub src_message: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaffRole {
    Admin,
    Agent,
}

impl StaffRole {
    pub fn code(self) -> &'static str {
        match self {
            StaffRole::Admin => "admin",
            StaffRole::Agent => "agent",
        }
    }
    pub fn parse(s: &str) -> Option<StaffRole> {
        match s.trim().to_lowercase().as_str() {
            "admin" => Some(StaffRole::Admin),
            "agent" => Some(StaffRole::Agent),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Staff {
    pub tg: i64,
    pub role: StaffRole,
    pub name: String,
}

/// Что пользователь сейчас делает в поддержке.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UserState {
    /// menu (в меню поддержки), category (выбирает тему), compose (пишет новое обращение),
    /// ticket (пишет в существующее обращение)
    pub mode: String,
    pub category: Option<String>,
    pub ticket_id: Option<i64>,
    pub diagnostics: Option<String>,
}

pub struct SupportStore {
    conn: Mutex<Connection>,
}

fn now() -> String {
    Utc::now().to_rfc3339()
}

fn time(s: Option<String>) -> Option<DateTime<Utc>> {
    s.and_then(|v| DateTime::parse_from_rfc3339(&v).ok()).map(|d| d.with_timezone(&Utc))
}

const TICKET_COLUMNS: &str = "id,user_tg,user_chat,user_name,category,status,source,diagnostics,created_at,updated_at,last_user_at,last_staff_at,closed_at,assignee_tg,topic_id,card_message_id";

fn read_ticket(r: &rusqlite::Row<'_>) -> rusqlite::Result<Ticket> {
    Ok(Ticket {
        id: r.get(0)?,
        user_tg: r.get(1)?,
        user_chat: r.get(2)?,
        user_name: r.get(3)?,
        category: r.get(4)?,
        status: Status::parse(&r.get::<_, String>(5)?).unwrap_or(Status::Waiting),
        source: r.get(6)?,
        diagnostics: r.get(7)?,
        created_at: time(r.get(8)?).unwrap_or_else(Utc::now),
        updated_at: time(r.get(9)?).unwrap_or_else(Utc::now),
        last_user_at: time(r.get(10)?),
        last_staff_at: time(r.get(11)?),
        closed_at: time(r.get(12)?),
        assignee: r.get(13)?,
        topic_id: r.get(14)?,
        card_message_id: r.get(15)?,
    })
}

const MESSAGE_COLUMNS: &str = "id,ticket_id,direction,author_tg,kind,text,src_chat,src_message,dst_chat,dst_message,delivered,created_at";

fn read_message(r: &rusqlite::Row<'_>) -> rusqlite::Result<Message> {
    Ok(Message {
        id: r.get(0)?,
        ticket_id: r.get(1)?,
        direction: r.get(2)?,
        author_tg: r.get(3)?,
        kind: r.get(4)?,
        text: r.get(5)?,
        src_chat: r.get(6)?,
        src_message: r.get(7)?,
        dst_chat: r.get(8)?,
        dst_message: r.get(9)?,
        delivered: r.get::<_, i64>(10)? != 0,
        created_at: time(r.get(11)?).unwrap_or_else(Utc::now),
    })
}

impl SupportStore {
    pub fn open(data_dir: &Path) -> Result<SupportStore> {
        std::fs::create_dir_all(data_dir)?;
        let path = data_dir.join("support.db");
        let conn = Connection::open(&path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        conn.execute_batch("PRAGMA foreign_keys=ON;")?;
        conn.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        migrate(&conn)?;
        Ok(SupportStore { conn: Mutex::new(conn) })
    }

    fn with<R>(&self, f: impl FnOnce(&mut Connection) -> rusqlite::Result<R>) -> Result<R> {
        let mut c = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        Ok(f(&mut c)?)
    }

    // ------------------------------------------------------------ сотрудники

    pub fn staff(&self, tg: i64) -> Result<Option<Staff>> {
        self.with(|c| {
            c.query_row("SELECT tg,role,name FROM staff WHERE tg=?1", [tg], |r| {
                Ok(Staff { tg: r.get(0)?, role: StaffRole::parse(&r.get::<_, String>(1)?).unwrap_or(StaffRole::Agent), name: r.get(2)? })
            })
            .optional()
        })
    }

    pub fn list_staff(&self) -> Result<Vec<Staff>> {
        self.with(|c| {
            let mut st = c.prepare("SELECT tg,role,name FROM staff ORDER BY role, name")?;
            let r = st
                .query_map([], |r| Ok(Staff { tg: r.get(0)?, role: StaffRole::parse(&r.get::<_, String>(1)?).unwrap_or(StaffRole::Agent), name: r.get(2)? }))?
                .collect();
            r
        })
    }

    pub fn set_staff(&self, tg: i64, role: StaffRole, name: &str, by: i64) -> Result<()> {
        self.with(|c| {
            c.execute(
                "INSERT INTO staff(tg,role,name,added_by,added_at) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(tg) DO UPDATE SET role=excluded.role, name=excluded.name",
                params![tg, role.code(), name, by, now()],
            )?;
            Ok(())
        })
    }

    pub fn remove_staff(&self, tg: i64) -> Result<bool> {
        self.with(|c| Ok(c.execute("DELETE FROM staff WHERE tg=?1", [tg])? > 0))
    }

    // ------------------------------------------------------------ состояние диалога

    pub fn state(&self, tg: i64) -> Result<UserState> {
        self.with(|c| {
            Ok(c
                .query_row("SELECT mode,category,ticket_id,diagnostics FROM user_state WHERE tg=?1", [tg], |r| {
                    Ok(UserState { mode: r.get(0)?, category: r.get(1)?, ticket_id: r.get(2)?, diagnostics: r.get(3)? })
                })
                .optional()?
                .unwrap_or_default())
        })
    }

    pub fn set_state(&self, tg: i64, state: &UserState) -> Result<()> {
        self.with(|c| {
            c.execute(
                "INSERT INTO user_state(tg,mode,category,ticket_id,diagnostics,updated_at) VALUES(?1,?2,?3,?4,?5,?6)
                 ON CONFLICT(tg) DO UPDATE SET mode=excluded.mode, category=excluded.category, ticket_id=excluded.ticket_id, diagnostics=excluded.diagnostics, updated_at=excluded.updated_at",
                params![tg, state.mode, state.category, state.ticket_id, state.diagnostics, now()],
            )?;
            Ok(())
        })
    }

    pub fn clear_state(&self, tg: i64) -> Result<()> {
        self.with(|c| {
            c.execute("DELETE FROM user_state WHERE tg=?1", [tg])?;
            Ok(())
        })
    }

    // ------------------------------------------------------------ обращения

    pub fn ticket(&self, id: i64) -> Result<Option<Ticket>> {
        self.with(|c| c.query_row(&format!("SELECT {TICKET_COLUMNS} FROM tickets WHERE id=?1"), [id], read_ticket).optional())
    }

    pub fn ticket_by_topic(&self, topic_id: i64) -> Result<Option<Ticket>> {
        self.with(|c| c.query_row(&format!("SELECT {TICKET_COLUMNS} FROM tickets WHERE topic_id=?1"), [topic_id], read_ticket).optional())
    }

    /// Обращения пользователя: сначала открытые, затем по свежести.
    pub fn user_tickets(&self, tg: i64, open: bool, limit: usize) -> Result<Vec<Ticket>> {
        self.with(|c| {
            let sql = format!(
                "SELECT {TICKET_COLUMNS} FROM tickets WHERE user_tg=?1 AND (status='closed')=?2 ORDER BY updated_at DESC LIMIT ?3"
            );
            let mut st = c.prepare(&sql)?;
            let r = st.query_map(params![tg, !open, limit as i64], read_ticket)?.collect();
            r
        })
    }

    pub fn open_count(&self, tg: i64) -> Result<i64> {
        self.with(|c| c.query_row("SELECT COUNT(*) FROM tickets WHERE user_tg=?1 AND status!='closed'", [tg], |r| r.get(0)))
    }

    pub fn last_created(&self, tg: i64) -> Result<Option<DateTime<Utc>>> {
        self.with(|c| Ok(time(c.query_row("SELECT MAX(created_at) FROM tickets WHERE user_tg=?1", [tg], |r| r.get::<_, Option<String>>(0))?)))
    }

    pub fn create_ticket(&self, user_tg: i64, user_chat: i64, user_name: &str, category: &str, source: &str, diagnostics: Option<&str>) -> Result<Ticket> {
        self.with(|c| {
            let n = now();
            c.execute(
                "INSERT INTO tickets(user_tg,user_chat,user_name,category,status,source,diagnostics,created_at,updated_at) VALUES(?1,?2,?3,?4,'new',?5,?6,?7,?7)",
                params![user_tg, user_chat, user_name, category, source, diagnostics, n],
            )?;
            let id = c.last_insert_rowid();
            c.query_row(&format!("SELECT {TICKET_COLUMNS} FROM tickets WHERE id=?1"), [id], read_ticket)
        })
    }

    pub fn set_status(&self, id: i64, status: Status) -> Result<()> {
        self.with(|c| {
            let n = now();
            let closed = (status == Status::Closed).then(|| n.clone());
            c.execute("UPDATE tickets SET status=?1, updated_at=?2, closed_at=?3 WHERE id=?4", params![status.code(), n, closed, id])?;
            Ok(())
        })
    }

    pub fn assign(&self, id: i64, staff: Option<i64>) -> Result<()> {
        self.with(|c| {
            c.execute("UPDATE tickets SET assignee_tg=?1, updated_at=?2 WHERE id=?3", params![staff, now(), id])?;
            Ok(())
        })
    }

    pub fn set_topic(&self, id: i64, topic: i64) -> Result<()> {
        self.with(|c| {
            c.execute("UPDATE tickets SET topic_id=?1 WHERE id=?2", params![topic, id])?;
            Ok(())
        })
    }

    pub fn set_card(&self, id: i64, message: i64) -> Result<()> {
        self.with(|c| {
            c.execute("UPDATE tickets SET card_message_id=?1 WHERE id=?2", params![message, id])?;
            Ok(())
        })
    }

    /// Тикеты без темы: тема не создалась (Telegram был недоступен) — создать позже.
    pub fn without_topic(&self) -> Result<Vec<Ticket>> {
        self.with(|c| {
            let mut st = c.prepare(&format!("SELECT {TICKET_COLUMNS} FROM tickets WHERE topic_id IS NULL AND status!='closed' ORDER BY id LIMIT 20"))?;
            let r = st.query_map([], read_ticket)?.collect();
            r
        })
    }

    /// Обращения, которые давно ждут ответа сотрудника и о которых ещё не напоминали.
    pub fn waiting_since(&self, older_than: Duration) -> Result<Vec<Ticket>> {
        self.with(|c| {
            let edge = (Utc::now() - older_than).to_rfc3339();
            let mut st = c.prepare(&format!(
                "SELECT {TICKET_COLUMNS} FROM tickets WHERE status IN ('new','waiting') AND last_user_at IS NOT NULL AND last_user_at < ?1
                 AND (reminded_at IS NULL OR reminded_at < last_user_at) ORDER BY id LIMIT 50"
            ))?;
            let r = st.query_map([edge], read_ticket)?.collect();
            r
        })
    }

    pub fn mark_reminded(&self, id: i64) -> Result<()> {
        self.with(|c| {
            c.execute("UPDATE tickets SET reminded_at=?1 WHERE id=?2", params![now(), id])?;
            Ok(())
        })
    }

    // ------------------------------------------------------------ сообщения

    /// Новое сообщение переписки. None — такое сообщение уже было (повтор обновления).
    pub fn add_message(&self, ticket_id: i64, m: &NewMessage) -> Result<Option<i64>> {
        self.with(|c| {
            let tx = c.transaction()?;
            let n = now();
            let inserted = tx.execute(
                "INSERT OR IGNORE INTO messages(ticket_id,direction,author_tg,kind,text,file_id,file_name,file_size,media_group,src_chat,src_message,created_at)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
                params![ticket_id, m.direction, m.author_tg, m.kind, m.text, m.file_id, m.file_name, m.file_size, m.media_group, m.src_chat, m.src_message, n],
            )?;
            if inserted == 0 {
                return Ok(None);
            }
            let id = tx.last_insert_rowid();
            let column = match m.direction {
                "user" => Some("last_user_at"),
                "staff" => Some("last_staff_at"),
                _ => None,
            };
            if let Some(col) = column {
                tx.execute(&format!("UPDATE tickets SET {col}=?1, updated_at=?1 WHERE id=?2"), params![n, ticket_id])?;
            }
            tx.commit()?;
            Ok(Some(id))
        })
    }

    pub fn is_known(&self, src_chat: i64, src_message: i64) -> Result<bool> {
        self.with(|c| c.query_row("SELECT 1 FROM messages WHERE src_chat=?1 AND src_message=?2", params![src_chat, src_message], |_| Ok(())).optional().map(|o| o.is_some()))
    }

    pub fn set_delivered(&self, message: i64, dst_chat: i64, dst_message: i64) -> Result<()> {
        self.with(|c| {
            c.execute("UPDATE messages SET delivered=1, dst_chat=?1, dst_message=?2, error=NULL WHERE id=?3", params![dst_chat, dst_message, message])?;
            Ok(())
        })
    }

    pub fn set_failed(&self, message: i64, error: &str) -> Result<()> {
        self.with(|c| {
            c.execute("UPDATE messages SET attempts=attempts+1, error=?1 WHERE id=?2", params![error.chars().take(300).collect::<String>(), message])?;
            Ok(())
        })
    }

    /// Сообщение по его копии (для ответов «reply» в обе стороны).
    pub fn by_copy(&self, dst_chat: i64, dst_message: i64) -> Result<Option<Message>> {
        self.with(|c| c.query_row(&format!("SELECT {MESSAGE_COLUMNS} FROM messages WHERE dst_chat=?1 AND dst_message=?2"), params![dst_chat, dst_message], read_message).optional())
    }

    pub fn by_source(&self, src_chat: i64, src_message: i64) -> Result<Option<Message>> {
        self.with(|c| c.query_row(&format!("SELECT {MESSAGE_COLUMNS} FROM messages WHERE src_chat=?1 AND src_message=?2"), params![src_chat, src_message], read_message).optional())
    }

    pub fn recent_messages(&self, ticket_id: i64, limit: usize) -> Result<Vec<Message>> {
        self.with(|c| {
            let mut st = c.prepare(&format!("SELECT {MESSAGE_COLUMNS} FROM messages WHERE ticket_id=?1 AND direction IN ('user','staff') ORDER BY id DESC LIMIT ?2"))?;
            let mut r: Vec<Message> = st.query_map(params![ticket_id, limit as i64], read_message)?.collect::<rusqlite::Result<_>>()?;
            r.reverse();
            Ok(r)
        })
    }

    /// Сообщения пользователя, не дошедшие до сотрудников (повтор после сбоя Telegram).
    pub fn undelivered_user_messages(&self) -> Result<Vec<Message>> {
        self.with(|c| {
            let mut st = c.prepare(&format!(
                "SELECT {MESSAGE_COLUMNS} FROM messages WHERE direction='user' AND delivered=0 AND attempts<10 ORDER BY id LIMIT 50"
            ))?;
            let r = st.query_map([], read_message)?.collect();
            r
        })
    }

    pub fn last_text(&self, tg_chat: i64) -> Result<Option<(String, DateTime<Utc>)>> {
        self.with(|c| {
            c.query_row(
                "SELECT text, created_at FROM messages WHERE src_chat=?1 AND direction='user' AND text IS NOT NULL ORDER BY id DESC LIMIT 1",
                [tg_chat],
                |r| Ok((r.get::<_, String>(0)?, time(r.get(1)?).unwrap_or_else(Utc::now))),
            )
            .optional()
        })
    }

    // ------------------------------------------------------------ ограничения и журнал

    pub fn ban(&self, tg: i64, until: DateTime<Utc>, reason: &str, by: i64) -> Result<()> {
        self.with(|c| {
            c.execute(
                "INSERT INTO bans(tg,until,reason,by_tg,at) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(tg) DO UPDATE SET until=excluded.until, reason=excluded.reason, by_tg=excluded.by_tg, at=excluded.at",
                params![tg, until.to_rfc3339(), reason, by, now()],
            )?;
            Ok(())
        })
    }

    pub fn unban(&self, tg: i64) -> Result<bool> {
        self.with(|c| Ok(c.execute("DELETE FROM bans WHERE tg=?1", [tg])? > 0))
    }

    pub fn banned_until(&self, tg: i64) -> Result<Option<DateTime<Utc>>> {
        self.with(|c| {
            Ok(time(c.query_row("SELECT until FROM bans WHERE tg=?1", [tg], |r| r.get::<_, String>(0)).optional()?).filter(|u| *u > Utc::now()))
        })
    }

    pub fn audit(&self, actor: Option<i64>, ticket: Option<i64>, action: &str, details: &str) -> Result<()> {
        self.with(|c| {
            c.execute(
                "INSERT INTO audit(at,actor_tg,ticket_id,action,details) VALUES(?1,?2,?3,?4,?5)",
                params![now(), actor, ticket, action, details.chars().take(500).collect::<String>()],
            )?;
            Ok(())
        })
    }

    pub fn audit_count(&self, action: &str) -> Result<i64> {
        self.with(|c| c.query_row("SELECT COUNT(*) FROM audit WHERE action=?1", [action], |r| r.get(0)))
    }

    // ------------------------------------------------------------ диагностика из приложения

    pub fn put_diagnostics(&self, token: &str, user_id: i64, telegram_id: Option<i64>, payload: &str) -> Result<()> {
        self.with(|c| {
            c.execute(
                "INSERT INTO diagnostics(token,user_id,tg,payload,created_at) VALUES(?1,?2,?3,?4,?5)",
                params![token, user_id, telegram_id, payload, now()],
            )?;
            Ok(())
        })
    }

    /// Одноразово: данные отдаются тому Telegram-аккаунту, к которому привязан аккаунт приложения.
    pub fn take_diagnostics(&self, token: &str, telegram_id: i64, max_age: Duration) -> Result<Option<String>> {
        self.with(|c| {
            let tx = c.transaction()?;
            let row: Option<(Option<i64>, String, String)> = tx
                .query_row("SELECT tg,payload,created_at FROM diagnostics WHERE token=?1 AND used=0", [token], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .optional()?;
            let Some((tg, payload, created)) = row else { return Ok(None) };
            let fresh = time(Some(created)).is_some_and(|t| Utc::now() - t < max_age);
            if !fresh || tg != Some(telegram_id) {
                return Ok(None);
            }
            tx.execute("UPDATE diagnostics SET used=1 WHERE token=?1", [token])?;
            tx.commit()?;
            Ok(Some(payload))
        })
    }

    // ------------------------------------------------------------ хранение

    /// Политика хранения: у закрытых давно обращений стираются тексты и файлы переписки,
    /// у использованных или старых диагностик — всё. Номер, категория и даты остаются.
    pub fn purge(&self, closed_older_than: Duration) -> Result<(usize, usize)> {
        self.with(|c| {
            let edge = (Utc::now() - closed_older_than).to_rfc3339();
            let tx = c.transaction()?;
            let msgs = tx.execute(
                "UPDATE messages SET text=NULL, file_id=NULL, file_name=NULL WHERE (text IS NOT NULL OR file_id IS NOT NULL) AND ticket_id IN (SELECT id FROM tickets WHERE status='closed' AND closed_at < ?1)",
                [&edge],
            )?;
            tx.execute("UPDATE tickets SET diagnostics=NULL, purged=1 WHERE status='closed' AND closed_at < ?1 AND purged=0", [&edge])?;
            let day = (Utc::now() - Duration::days(1)).to_rfc3339();
            let diags = tx.execute("DELETE FROM diagnostics WHERE used=1 OR created_at < ?1", [&day])?;
            tx.commit()?;
            Ok((msgs, diags))
        })
    }
}

fn migrate(c: &Connection) -> Result<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS tickets(
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            user_tg INTEGER NOT NULL,
            user_chat INTEGER NOT NULL,
            user_name TEXT NOT NULL DEFAULT '',
            category TEXT NOT NULL,
            status TEXT NOT NULL,
            source TEXT NOT NULL DEFAULT 'telegram',
            diagnostics TEXT NULL,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            last_user_at TEXT NULL,
            last_staff_at TEXT NULL,
            closed_at TEXT NULL,
            assignee_tg INTEGER NULL,
            topic_id INTEGER NULL,
            card_message_id INTEGER NULL,
            reminded_at TEXT NULL,
            purged INTEGER NOT NULL DEFAULT 0);
         CREATE INDEX IF NOT EXISTS tickets_user ON tickets(user_tg, status);
         CREATE INDEX IF NOT EXISTS tickets_topic ON tickets(topic_id);
         CREATE TABLE IF NOT EXISTS messages(
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            ticket_id INTEGER NOT NULL REFERENCES tickets(id) ON DELETE CASCADE,
            direction TEXT NOT NULL,
            author_tg INTEGER NULL,
            kind TEXT NOT NULL,
            text TEXT NULL,
            file_id TEXT NULL,
            file_name TEXT NULL,
            file_size INTEGER NULL,
            media_group TEXT NULL,
            src_chat INTEGER NOT NULL,
            src_message INTEGER NOT NULL,
            dst_chat INTEGER NULL,
            dst_message INTEGER NULL,
            delivered INTEGER NOT NULL DEFAULT 0,
            attempts INTEGER NOT NULL DEFAULT 0,
            error TEXT NULL,
            created_at TEXT NOT NULL,
            UNIQUE(src_chat, src_message));
         CREATE INDEX IF NOT EXISTS messages_ticket ON messages(ticket_id);
         CREATE INDEX IF NOT EXISTS messages_copy ON messages(dst_chat, dst_message);
         CREATE TABLE IF NOT EXISTS staff(
            tg INTEGER PRIMARY KEY,
            role TEXT NOT NULL CHECK(role IN ('admin','agent')),
            name TEXT NOT NULL DEFAULT '',
            added_by INTEGER NULL,
            added_at TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS user_state(
            tg INTEGER PRIMARY KEY,
            mode TEXT NOT NULL,
            category TEXT NULL,
            ticket_id INTEGER NULL,
            diagnostics TEXT NULL,
            updated_at TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS bans(
            tg INTEGER PRIMARY KEY,
            until TEXT NOT NULL,
            reason TEXT NULL,
            by_tg INTEGER NULL,
            at TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS audit(
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            at TEXT NOT NULL,
            actor_tg INTEGER NULL,
            ticket_id INTEGER NULL,
            action TEXT NOT NULL,
            details TEXT NULL);
         CREATE TABLE IF NOT EXISTS diagnostics(
            token TEXT PRIMARY KEY,
            user_id INTEGER NOT NULL,
            tg INTEGER NULL,
            payload TEXT NOT NULL,
            created_at TEXT NOT NULL,
            used INTEGER NOT NULL DEFAULT 0);",
    )?;
    // Номера обращений с 1001: «#1» выглядит как пустая поддержка
    let seeded: Option<i64> = c.query_row("SELECT seq FROM sqlite_sequence WHERE name='tickets'", [], |r| r.get(0)).optional()?;
    if seeded.is_none() {
        c.execute("INSERT INTO sqlite_sequence(name, seq) VALUES('tickets', 1000)", [])?;
    }
    c.execute("INSERT OR IGNORE INTO meta(key,value) VALUES('schema','1')", [])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(src_chat: i64, src_message: i64, direction: &'static str) -> NewMessage {
        NewMessage {
            direction,
            author_tg: Some(src_chat),
            kind: "text".into(),
            text: Some("x".into()),
            file_id: None,
            file_name: None,
            file_size: None,
            media_group: None,
            src_chat,
            src_message,
        }
    }

    #[test]
    fn tickets_survive_reopen_and_duplicates_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let s = SupportStore::open(dir.path()).unwrap();
        let t = s.create_ticket(5, 5, "Иван", "install", "telegram", None).unwrap();
        assert_eq!(t.id, 1001, "номера с 1001");
        assert!(s.add_message(t.id, &msg(5, 10, "user")).unwrap().is_some());
        assert!(s.add_message(t.id, &msg(5, 10, "user")).unwrap().is_none(), "повтор обновления не дублирует");
        s.set_status(t.id, Status::InProgress).unwrap();
        drop(s);
        // Перезапуск: всё на месте, следующий номер — 1002
        let s = SupportStore::open(dir.path()).unwrap();
        let back = s.ticket(1001).unwrap().unwrap();
        assert_eq!(back.status, Status::InProgress);
        assert!(back.last_user_at.is_some());
        assert_eq!(s.recent_messages(1001, 10).unwrap().len(), 1);
        assert_eq!(s.create_ticket(5, 5, "Иван", "other", "telegram", None).unwrap().id, 1002);
        assert_eq!(s.open_count(5).unwrap(), 2);
    }

    #[test]
    fn diagnostics_only_for_own_account_once() {
        let dir = tempfile::tempdir().unwrap();
        let s = SupportStore::open(dir.path()).unwrap();
        s.put_diagnostics("tok", 1, Some(77), "{\"v\":1}").unwrap();
        assert_eq!(s.take_diagnostics("tok", 99, Duration::minutes(30)).unwrap(), None, "чужой Telegram — нет");
        assert!(s.take_diagnostics("tok", 77, Duration::minutes(30)).unwrap().is_some());
        assert_eq!(s.take_diagnostics("tok", 77, Duration::minutes(30)).unwrap(), None, "одноразово");
    }

    #[test]
    fn purge_keeps_ticket_but_drops_texts() {
        let dir = tempfile::tempdir().unwrap();
        let s = SupportStore::open(dir.path()).unwrap();
        let t = s.create_ticket(5, 5, "u", "other", "telegram", Some("diag")).unwrap();
        s.add_message(t.id, &msg(5, 1, "user")).unwrap();
        s.set_status(t.id, Status::Closed).unwrap();
        let (m, _) = s.purge(Duration::seconds(-1)).unwrap();
        assert_eq!(m, 1);
        let t = s.ticket(t.id).unwrap().unwrap();
        assert!(t.diagnostics.is_none() && s.recent_messages(t.id, 5).unwrap()[0].text.is_none());
    }
}
