//! Вход через Telegram (перенос IdentityStore.Login.cs).
//!
//! Приложение начинает вход со своим идентификатором устройства. Человек жмёт Start в
//! боте, бот спрашивает «Войти? Да / Нет», а сервер и при Start, и при «Да» решает по
//! привязке устройства: совпало или не привязано — хватает «Да»; привязано к другому —
//! отказ без кнопки; первая привязка привилегированного аккаунта — выбор числа из окна
//! приложения. Завершить вход может только устройство, которое его начало.

use anyhow::{bail, Result};
use chrono::{Duration, Utc};
use rusqlite::{params, OptionalExtension, Transaction};

use super::identity::{clean_device_label, create_session, random_number, same_hash, IdentityStore};
use super::models::*;
use crate::time::{format_o, now_o, parse_any};

/// Одна попытка на выбор числа: промах отменяет вход.
pub const MAX_NUMBER_ATTEMPTS: i64 = 1;
/// Сколько минут после входа «Это не я» ещё отвязывает устройство этого входа.
pub const NOT_ME_UNBIND_MINUTES: i64 = 10;

struct AccountView {
    user_id: Option<i64>,
    blocked: bool,
    binding: Option<DeviceBinding>,
    privileged: bool,
}

#[derive(PartialEq)]
enum Decision {
    Ask,
    StepUp,
    Mismatch,
    Blocked,
}

fn purge_stale(c: &rusqlite::Connection) -> rusqlite::Result<()> {
    let challenge_cutoff = format_o(Utc::now() - Duration::hours(1));
    let session_cutoff = format_o(Utc::now() - Duration::days(7));
    c.execute("DELETE FROM telegram_auth_challenges WHERE expires_at < ?1", [&challenge_cutoff])?;
    c.execute("DELETE FROM login_challenges WHERE expires_at < ?1", [&challenge_cutoff])?;
    c.execute("DELETE FROM sessions WHERE expires_at < ?1 OR (revoked_at IS NOT NULL AND revoked_at < ?1)", [&session_cutoff])?;
    Ok(())
}

fn audit(tx: &Transaction<'_>, actor: Option<i64>, action: &str, target: &str, details: Option<&str>) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO audit_events(actor_user_id,action,target,details,created_at) VALUES(?1,?2,?3,?4,?5)",
        params![actor, action, target, details, now_o()],
    )?;
    Ok(())
}

fn binding(tx: &Transaction<'_>, user_id: i64) -> rusqlite::Result<Option<DeviceBinding>> {
    tx.query_row("SELECT user_id,device_id_hash,device_label,bound_at,last_seen_at FROM devices WHERE user_id=?1", [user_id], |r| {
        Ok(DeviceBinding {
            user_id: r.get(0)?,
            device_id_hash: r.get(1)?,
            device_label: r.get(2)?,
            bound_at: parse_any(&r.get::<_, String>(3)?).unwrap_or_else(Utc::now),
            last_seen_at: parse_any(&r.get::<_, String>(4)?).unwrap_or_else(Utc::now),
        })
    })
    .optional()
}

fn decline(tx: &Transaction<'_>, request_id: &str, telegram_id: i64, reason: &str) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE telegram_auth_challenges SET telegram_id=?1,declined_at=?2,decline_reason=?3 WHERE request_id=?4 AND consumed_at IS NULL AND confirmed_at IS NULL AND declined_at IS NULL",
        params![telegram_id, now_o(), reason, request_id],
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn confirm(
    tx: &Transaction<'_>,
    request_id: &str,
    telegram_id: i64,
    username: Option<&str>,
    first_name: Option<&str>,
    chat_id: Option<&str>,
) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE telegram_auth_challenges SET telegram_id=?1,username=?2,first_name=?3,confirmed_at=?4,subscription_checked=0,bot_chat_id=?5 WHERE request_id=?6 AND consumed_at IS NULL AND confirmed_at IS NULL AND declined_at IS NULL",
        params![telegram_id, username, first_name, now_o(), chat_id, request_id],
    )?;
    Ok(())
}

impl IdentityStore {
    fn lookup_account(&self, tx: &Transaction<'_>, telegram_id: i64) -> rusqlite::Result<AccountView> {
        let mut view = AccountView { user_id: None, blocked: false, binding: None, privileged: self.owner_telegram_id == Some(telegram_id) };
        let row = tx
            .query_row("SELECT id,is_blocked,role,is_beta_tester FROM users WHERE telegram_id=?1", [telegram_id], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<i64>>(3)?))
            })
            .optional()?;
        if let Some((id, blocked, role, beta)) = row {
            view.user_id = Some(id);
            let _ = blocked;
            view.blocked = super::access::effective(tx, id)?.status != super::access::UserStatus::Active;
            if role != "User" || beta.unwrap_or(0) != 0 {
                view.privileged = true;
            }
            view.binding = binding(tx, id)?;
            let roles: i64 = tx.query_row("SELECT COUNT(*) FROM user_roles WHERE user_id=?1", [id], |r| r.get(0))?;
            if roles > 0 {
                view.privileged = true;
            }
        }
        Ok(view)
    }

    fn decide(&self, account: &AccountView, device_hash: &str) -> Decision {
        if account.blocked {
            return Decision::Blocked;
        }
        if let Some(b) = &account.binding {
            return if same_hash(Some(&b.device_id_hash), Some(device_hash)) { Decision::Ask } else { Decision::Mismatch };
        }
        if self.step_up_privileged && account.privileged {
            Decision::StepUp
        } else {
            Decision::Ask
        }
    }

    pub fn start_telegram_auth(
        &self,
        lifetime: Duration,
        device_hash: &str,
        device_label: Option<&str>,
        request_ip: Option<&str>,
    ) -> Result<TelegramAuthChallenge> {
        if device_hash.trim().is_empty() {
            bail!("Вход начинается только с идентификатором устройства.");
        }
        let request_id = {
            let mut b = [0u8; 16];
            rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut b);
            hex::encode(b)
        };
        let expires = Utc::now() + lifetime;
        let label = clean_device_label(device_label);
        let rid = request_id.clone();
        self.with_conn(|c| {
            purge_stale(c)?;
            c.execute(
                "INSERT INTO telegram_auth_challenges(request_id,code_hash,expires_at,device_hash,device_label,request_ip) VALUES(?1,'n/a',?2,?3,?4,?5)",
                params![rid, format_o(expires), device_hash.trim(), label, request_ip],
            )?;
            Ok(())
        })?;
        Ok(TelegramAuthChallenge { request_id, expires_at: expires })
    }

    /// Start в боте.
    pub fn begin_telegram_confirmation(
        &self,
        request_id: &str,
        telegram_id: i64,
        username: Option<&str>,
        first_name: Option<&str>,
        chat_id: Option<&str>,
    ) -> Result<TelegramStartResult> {
        self.with_conn(|c| {
            let tx = c.transaction()?;
            let row = tx
                .query_row(
                    "SELECT telegram_id,device_hash,device_label,request_ip,match_number FROM telegram_auth_challenges WHERE request_id=?1 AND consumed_at IS NULL AND confirmed_at IS NULL AND declined_at IS NULL AND expires_at>?2",
                    params![request_id, now_o()],
                    |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, Option<i32>>(4)?)),
                )
                .optional()?;
            let Some((owner_of_request, device_hash, device_label, request_ip, existing_number)) = row else {
                return Ok(TelegramStartResult::of(StartOutcome::NotFound));
            };
            // Запрос уже взял в работу другой пользователь
            if owner_of_request.is_some_and(|o| o != telegram_id) {
                return Ok(TelegramStartResult::of(StartOutcome::Taken));
            }
            let Some(device_hash) = device_hash.filter(|d| !d.is_empty()) else {
                return Ok(TelegramStartResult::of(StartOutcome::NotFound));
            };
            let account = self.lookup_account(&tx, telegram_id)?;
            let decision = self.decide(&account, &device_hash);
            match decision {
                Decision::Blocked => {
                    decline(&tx, request_id, telegram_id, "blocked")?;
                    tx.commit()?;
                    return Ok(TelegramStartResult { device_label, ..TelegramStartResult::of(StartOutcome::Blocked) });
                }
                Decision::Mismatch => {
                    decline(&tx, request_id, telegram_id, "device_mismatch")?;
                    let details = format!("{} ({})", device_label.clone().unwrap_or_default(), request_ip.clone().unwrap_or_default());
                    audit(&tx, account.user_id, "telegram.login.device_mismatch", &telegram_id.to_string(), Some(&details))?;
                    tx.commit()?;
                    return Ok(TelegramStartResult {
                        device_label,
                        bound_device_label: account.binding.and_then(|b| b.device_label),
                        ..TelegramStartResult::of(StartOutcome::DeviceMismatch)
                    });
                }
                _ => {}
            }
            // Для StepUp загадываем число; повторный Start даёт то же
            let number = if decision == Decision::StepUp { Some(existing_number.unwrap_or_else(|| random_number(10, 100))) } else { None };
            tx.execute(
                "UPDATE telegram_auth_challenges SET telegram_id=?1,username=?2,first_name=?3,bot_chat_id=?4,match_number=?5 WHERE request_id=?6 AND consumed_at IS NULL AND confirmed_at IS NULL AND declined_at IS NULL",
                params![telegram_id, username, first_name, chat_id, number, request_id],
            )?;
            tx.commit()?;
            Ok(if decision == Decision::StepUp {
                TelegramStartResult { number, device_label, ..TelegramStartResult::of(StartOutcome::NeedsNumber) }
            } else {
                TelegramStartResult { device_label, ..TelegramStartResult::of(StartOutcome::AskConfirm) }
            })
        })
    }

    /// «Да, войти». Всё проверяется заново: аккаунт мог измениться между Start и «Да».
    pub fn confirm_telegram_login(&self, request_id: &str, telegram_id: i64) -> Result<TelegramStartResult> {
        self.with_conn(|c| {
            let tx = c.transaction()?;
            type Row = (Option<String>, Option<String>, Option<String>, Option<String>, Option<String>, Option<i32>);
            let row: Option<Row> = tx
                .query_row(
                    "SELECT username,first_name,bot_chat_id,device_hash,device_label,match_number FROM telegram_auth_challenges WHERE request_id=?1 AND telegram_id=?2 AND consumed_at IS NULL AND confirmed_at IS NULL AND declined_at IS NULL AND expires_at>?3",
                    params![request_id, telegram_id, now_o()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
                )
                .optional()?;
            let Some((username, first_name, chat_id, device_hash, device_label, existing_number)) = row else {
                return Ok(TelegramStartResult::of(StartOutcome::NotFound));
            };
            let Some(device_hash) = device_hash.filter(|d| !d.is_empty()) else {
                return Ok(TelegramStartResult::of(StartOutcome::NotFound));
            };
            // Запрос уже ждёт число: кнопкой «Да» его не подтвердить
            if existing_number.is_some() {
                return Ok(TelegramStartResult { number: existing_number, device_label, ..TelegramStartResult::of(StartOutcome::NeedsNumber) });
            }
            let account = self.lookup_account(&tx, telegram_id)?;
            match self.decide(&account, &device_hash) {
                Decision::Blocked => {
                    decline(&tx, request_id, telegram_id, "blocked")?;
                    tx.commit()?;
                    Ok(TelegramStartResult { device_label, ..TelegramStartResult::of(StartOutcome::Blocked) })
                }
                Decision::Mismatch => {
                    decline(&tx, request_id, telegram_id, "device_mismatch")?;
                    audit(&tx, account.user_id, "telegram.login.device_mismatch", &telegram_id.to_string(), device_label.as_deref())?;
                    tx.commit()?;
                    Ok(TelegramStartResult {
                        device_label,
                        bound_device_label: account.binding.and_then(|b| b.device_label),
                        ..TelegramStartResult::of(StartOutcome::DeviceMismatch)
                    })
                }
                Decision::StepUp => {
                    // Права аккаунта выросли между Start и «Да»: теперь нужно число
                    let number = random_number(10, 100);
                    tx.execute("UPDATE telegram_auth_challenges SET match_number=?1 WHERE request_id=?2", params![number, request_id])?;
                    tx.commit()?;
                    Ok(TelegramStartResult { number: Some(number), device_label, ..TelegramStartResult::of(StartOutcome::NeedsNumber) })
                }
                Decision::Ask => {
                    confirm(&tx, request_id, telegram_id, username.as_deref(), first_name.as_deref(), chat_id.as_deref())?;
                    tx.commit()?;
                    Ok(TelegramStartResult { device_label, ..TelegramStartResult::of(StartOutcome::Confirmed) })
                }
            }
        })
    }

    /// Человек нажал число в боте. Попытка одна.
    pub fn confirm_telegram_number(&self, request_id: &str, telegram_id: i64, chosen: i32) -> Result<LoginCodeResult> {
        self.with_conn(|c| {
            let tx = c.transaction()?;
            let row = tx
                .query_row(
                    "SELECT match_number,attempts,username,first_name,bot_chat_id FROM telegram_auth_challenges WHERE request_id=?1 AND telegram_id=?2 AND match_number IS NOT NULL AND consumed_at IS NULL AND confirmed_at IS NULL AND declined_at IS NULL AND expires_at>?3",
                    params![request_id, telegram_id, now_o()],
                    |r| Ok((r.get::<_, i32>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, Option<String>>(4)?)),
                )
                .optional()?;
            let Some((expected, attempts, username, first_name, chat_id)) = row else { return Ok(LoginCodeResult::NotFound) };
            if attempts >= MAX_NUMBER_ATTEMPTS {
                return Ok(LoginCodeResult::Locked);
            }
            if chosen != expected {
                tx.execute(
                    "UPDATE telegram_auth_challenges SET attempts=attempts+1,declined_at=?1,decline_reason='wrong_number' WHERE request_id=?2",
                    params![now_o(), request_id],
                )?;
                audit(&tx, None, "telegram.login.wrong_number", &telegram_id.to_string(), None)?;
                tx.commit()?;
                return Ok(LoginCodeResult::WrongCode);
            }
            confirm(&tx, request_id, telegram_id, username.as_deref(), first_name.as_deref(), chat_id.as_deref())?;
            tx.commit()?;
            Ok(LoginCodeResult::Confirmed)
        })
    }

    /// Состояние входа только для устройства, которое его начало.
    pub fn get_telegram_login_state(&self, request_id: &str, device_hash: &str) -> Result<Option<TelegramLoginState>> {
        self.with_conn(|c| {
            type Row = (Option<String>, String, Option<String>, Option<String>, Option<String>, Option<String>, Option<i32>, Option<i64>);
            let row: Option<Row> = c
                .query_row(
                    "SELECT device_hash,expires_at,consumed_at,confirmed_at,declined_at,decline_reason,match_number,telegram_id FROM telegram_auth_challenges WHERE request_id=?1",
                    [request_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)),
                )
                .optional()?;
            let Some((stored, expires, consumed, confirmed, declined, reason, number, tg)) = row else { return Ok(None) };
            if !same_hash(stored.as_deref(), Some(device_hash)) {
                return Ok(None);
            }
            let expires = parse_any(&expires).unwrap_or_else(Utc::now);
            let state = |status: &'static str, number: Option<i32>, reason: Option<String>| TelegramLoginState { status, number, reason, expires_at: expires };
            Ok(Some(if consumed.is_some() {
                state("expired", None, None)
            } else if declined.is_some() {
                state("declined", None, Some(reason.unwrap_or_else(|| "user_declined".into())))
            } else if expires <= Utc::now() {
                state("expired", None, None)
            } else if confirmed.is_some() {
                state("confirmed", None, None)
            } else if number.is_some() && tg.is_some() {
                state("number", number, None)
            } else if tg.is_some() {
                state("confirm", None, None)
            } else {
                state("waiting", None, None)
            }))
        })
    }

    pub fn cancel_telegram_challenge(&self, request_id: &str, device_hash: &str) -> Result<()> {
        self.with_conn(|c| {
            c.execute(
                "UPDATE telegram_auth_challenges SET consumed_at=?1 WHERE request_id=?2 AND consumed_at IS NULL AND device_hash=?3",
                params![now_o(), request_id, device_hash.trim()],
            )?;
            Ok(())
        })
    }

    /// «Нет»/«Это не я» до завершения: отменить можно только свою или ещё ничью попытку.
    pub fn decline_telegram_challenge(&self, request_id: &str, telegram_id: i64, reason: &str) -> Result<bool> {
        self.with_conn(|c| {
            Ok(c.execute(
                "UPDATE telegram_auth_challenges SET declined_at=?1,decline_reason=?2 WHERE request_id=?3 AND consumed_at IS NULL AND declined_at IS NULL AND (telegram_id=?4 OR telegram_id IS NULL) AND expires_at>?1",
                params![now_o(), reason, request_id, telegram_id],
            )? > 0)
        })
    }

    /// «Это не я» из бота: отменить вход, закрыть сессии и — только сразу после входа
    /// (NOT_ME_UNBIND_MINUTES) — отвязать устройство, которое вошло по этому запросу.
    /// Позже кнопка из старого сообщения только закрывает сессии: иначе ею можно было бы
    /// отвязать свой компьютер самому, а отвязка устройств — только через владельца.
    pub fn revoke_login(&self, request_id: &str, telegram_id: i64) -> Result<(bool, usize, bool)> {
        self.with_conn(|c| {
            let tx = c.transaction()?;
            let row = tx
                .query_row(
                    "SELECT device_hash,consumed_at FROM telegram_auth_challenges WHERE request_id=?1 AND telegram_id=?2",
                    params![request_id, telegram_id],
                    |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?)),
                )
                .optional()?;
            let Some((challenge_device, consumed)) = row else {
                tx.commit()?;
                return Ok((false, 0, false));
            };
            let completed = consumed.is_some();
            // Вход по этому запросу был только что (тогда «Это не я» снимает и привязку)
            let fresh = consumed.as_deref().and_then(parse_any).is_some_and(|at| Utc::now() - at <= Duration::minutes(NOT_ME_UNBIND_MINUTES));
            let declined = tx.execute(
                "UPDATE telegram_auth_challenges SET declined_at=?1,decline_reason='user_declined' WHERE request_id=?2 AND consumed_at IS NULL AND declined_at IS NULL",
                params![now_o(), request_id],
            )? > 0;
            let user_id: Option<i64> = tx.query_row("SELECT id FROM users WHERE telegram_id=?1", [telegram_id], |r| r.get(0)).optional()?;
            let mut closed = 0;
            let mut unbound = false;
            if let Some(uid) = user_id {
                closed = tx.execute("UPDATE sessions SET revoked_at=?1 WHERE user_id=?2 AND revoked_at IS NULL", params![now_o(), uid])?;
                // Отвязываем только устройство, которое только что вошло по этому запросу
                if completed && fresh {
                    if let Some(b) = binding(&tx, uid)? {
                        if same_hash(Some(&b.device_id_hash), challenge_device.as_deref()) {
                            tx.execute("DELETE FROM devices WHERE user_id=?1", [uid])?;
                            unbound = true;
                        }
                    }
                }
                audit(&tx, Some(uid), "telegram.login.not_me", &telegram_id.to_string(), Some(&format!("sessions={closed}, unbound={}", if unbound { "True" } else { "False" })))?;
            }
            tx.commit()?;
            Ok((declined, closed, unbound))
        })
    }

    pub fn revoke_own_sessions(&self, telegram_id: i64) -> Result<usize> {
        self.with_conn(|c| {
            let tx = c.transaction()?;
            let count = tx.execute(
                "UPDATE sessions SET revoked_at=?1 WHERE revoked_at IS NULL AND user_id=(SELECT id FROM users WHERE telegram_id=?2)",
                params![now_o(), telegram_id],
            )?;
            if count > 0 {
                audit(&tx, None, "user.sessions.self_revoked", &telegram_id.to_string(), Some(&count.to_string()))?;
            }
            tx.commit()?;
            Ok(count)
        })
    }

    pub fn get_confirmed_login(&self, request_id: &str) -> Result<Option<ConfirmedLogin>> {
        self.with_conn(|c| {
            let row = c
                .query_row(
                    "SELECT telegram_id,device_hash FROM telegram_auth_challenges WHERE request_id=?1 AND consumed_at IS NULL AND confirmed_at IS NOT NULL AND expires_at>?2 AND declined_at IS NULL",
                    params![request_id, now_o()],
                    |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<String>>(1)?)),
                )
                .optional()?;
            Ok(row.and_then(|(tg, d)| tg.map(|telegram_id| ConfirmedLogin { telegram_id, device_hash: d })))
        })
    }

    /// Выдача сессии устройству, которое начало вход. Привязка проверяется заново.
    pub fn complete_telegram_auth(
        &self,
        request_id: &str,
        configured_owner: Option<i64>,
        device_hash: Option<&str>,
        device_label: Option<&str>,
    ) -> Result<TelegramAuthOutcome> {
        let Some(device_hash) = device_hash.filter(|d| !d.trim().is_empty()) else { return Ok(TelegramAuthOutcome::NeedDevice) };
        let hours = self.session_hours();
        let label = clean_device_label(device_label);
        self.with_conn(|c| {
            let tx = c.transaction()?;
            type Row = (Option<i64>, Option<String>, Option<String>, Option<String>, Option<String>);
            let row: Option<Row> = tx
                .query_row(
                    "SELECT telegram_id,username,first_name,device_hash,request_ip FROM telegram_auth_challenges WHERE request_id=?1 AND consumed_at IS NULL AND confirmed_at IS NOT NULL AND declined_at IS NULL AND expires_at>?2",
                    params![request_id, now_o()],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;
            let Some((Some(telegram_id), username, first_name, started_on, request_ip)) = row else { return Ok(TelegramAuthOutcome::Failed) };
            if !same_hash(started_on.as_deref(), Some(device_hash)) {
                return Ok(TelegramAuthOutcome::Failed);
            }
            if tx.execute("UPDATE telegram_auth_challenges SET consumed_at=?1 WHERE request_id=?2 AND consumed_at IS NULL", params![now_o(), request_id])? != 1 {
                return Ok(TelegramAuthOutcome::Failed);
            }
            let existing: Option<i64> = tx.query_row("SELECT id FROM users WHERE telegram_id=?1", [telegram_id], |r| r.get(0)).optional()?;
            let user_id = match existing {
                Some(id) => id,
                None => {
                    let display = match (&username, &first_name) {
                        (Some(u), _) if !u.trim().is_empty() => format!("@{u}"),
                        (_, Some(f)) if !f.trim().is_empty() => f.clone(),
                        _ => format!("Telegram {telegram_id}"),
                    };
                    let role = if configured_owner == Some(telegram_id) { UserRole::Owner } else { UserRole::User };
                    let id = tx.query_row("SELECT id FROM users WHERE telegram_id=?1", [telegram_id], |r| r.get::<_, i64>(0)).optional()?;
                    match id {
                        Some(id) => id,
                        None => {
                            tx.execute(
                                "INSERT INTO users(telegram_id,display_name,role,created_at) VALUES(?1,?2,?3,?4)",
                                params![telegram_id, super::identity::clean_display_name(Some(&display)), role.as_str(), now_o()],
                            )?;
                            tx.last_insert_rowid()
                        }
                    }
                }
            };
            let user = tx
                .query_row(
                    "SELECT id,telegram_id,display_name,role,is_blocked,is_beta_tester,created_at,last_login_at FROM users WHERE id=?1",
                    [user_id],
                    |r| {
                        Ok(AuthUser {
                            id: r.get(0)?,
                            telegram_id: r.get(1)?,
                            display_name: r.get(2)?,
                            role: UserRole::parse(&r.get::<_, String>(3)?).unwrap_or(UserRole::User),
                            is_blocked: r.get::<_, i64>(4)? != 0,
                            is_beta_tester: r.get::<_, Option<i64>>(5)?.unwrap_or(0) != 0,
                            created_at: parse_any(&r.get::<_, String>(6)?).unwrap_or_else(Utc::now),
                            last_login_at: r.get::<_, Option<String>>(7)?.as_deref().and_then(parse_any),
                            custom_roles: vec![],
                        })
                    },
                )?;
            let mut user = user;
            {
                let mut st = tx.prepare("SELECT r.name FROM user_roles ur JOIN custom_roles r ON r.id=ur.role_id WHERE ur.user_id=?1 ORDER BY r.name COLLATE NOCASE")?;
                user.custom_roles = st.query_map([user.id], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
            }
            if user.is_blocked {
                return Ok(TelegramAuthOutcome::Failed);
            }
            match binding(&tx, user.id)? {
                None => {
                    tx.execute(
                        "INSERT INTO devices(user_id,device_id_hash,device_label,bound_at,last_seen_at) VALUES(?1,?2,?3,?4,?4)
                         ON CONFLICT(user_id) DO UPDATE SET device_id_hash=?2, device_label=?3, bound_at=?4, last_seen_at=?4",
                        params![user.id, device_hash, label, now_o()],
                    )?;
                    audit(&tx, Some(user.id), "device.bound", &telegram_id.to_string(), None)?;
                }
                Some(b) if !same_hash(Some(&b.device_id_hash), Some(device_hash)) => {
                    // Привязка могла измениться между подтверждением и завершением: не пускаем
                    audit(&tx, Some(user.id), "device.conflict", &telegram_id.to_string(), b.device_label.as_deref())?;
                    tx.commit()?;
                    return Ok(TelegramAuthOutcome::Conflict(b));
                }
                Some(_) => {
                    tx.execute("UPDATE devices SET last_seen_at=?1, device_label=COALESCE(?2, device_label) WHERE user_id=?3", params![now_o(), label, user.id])?;
                }
            }
            let session = create_session(&tx, user, hours)?;
            super::account_scope::apply(&tx,&session,device_hash,request_id)?;
            let details = format!("{} ({})", label.clone().unwrap_or_default(), request_ip.unwrap_or_default());
            audit(&tx, Some(session.user.id), "telegram.auth.success", &telegram_id.to_string(), Some(&details))?;
            tx.commit()?;
            Ok(TelegramAuthOutcome::Session(session))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Обычный вход пользователя с устройства `device`; возвращает запрос и сессию.
    fn sign_in(store: &IdentityStore, device: &str, telegram_id: i64) -> (String, String) {
        let ch = store.start_telegram_auth(Duration::minutes(5), device, Some("Тестовый ПК"), None).unwrap();
        store.begin_telegram_confirmation(&ch.request_id, telegram_id, Some("not_me_fixture"), None, None).unwrap();
        store.confirm_telegram_login(&ch.request_id, telegram_id).unwrap();
        match store.complete_telegram_auth(&ch.request_id, None, Some(device), Some("Тестовый ПК")).unwrap() {
            TelegramAuthOutcome::Session(s) => (ch.request_id, s.token),
            _ => panic!("вход не завершился"),
        }
    }

    fn user_id(store: &IdentityStore, telegram_id: i64) -> i64 {
        store.find_user_by_telegram_id(telegram_id).unwrap().unwrap().0
    }

    #[test]
    fn not_me_unbinds_only_right_after_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let store = IdentityStore::open(dir.path(), 12, None, false).unwrap();
        let tg = 900_001;

        // Сразу после входа «Это не я» снимает привязку этого устройства
        let (rid, _) = sign_in(&store, "fresh-device-0123456789", tg);
        let uid = user_id(&store, tg);
        assert!(store.get_device(uid).unwrap().is_some());
        let (_, closed, unbound) = store.revoke_login(&rid, tg).unwrap();
        assert!(closed >= 1 && unbound, "свежий вход: сессии закрыты, устройство отвязано");
        assert!(store.get_device(uid).unwrap().is_none());

        // Кнопка из старого сообщения: сессии закрываются, привязка остаётся
        let (rid, token) = sign_in(&store, "old-device-0123456789", tg);
        let old = format_o(Utc::now() - Duration::minutes(NOT_ME_UNBIND_MINUTES + 5));
        store
            .with_conn(|c| Ok(c.execute("UPDATE telegram_auth_challenges SET consumed_at=?1 WHERE request_id=?2", params![old, rid])?))
            .unwrap();
        let (_, closed, unbound) = store.revoke_login(&rid, tg).unwrap();
        assert!(closed >= 1, "сессии всё равно закрываются");
        assert!(!unbound, "старой кнопкой устройство не отвязать");
        assert!(store.get_device(uid).unwrap().is_some());
        assert!(store.authenticate(&token).unwrap().is_none(), "сессия закрыта");
    }
}
