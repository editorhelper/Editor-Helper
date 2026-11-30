//! Клиентская сторона управления обновлениями: подписанная политика с сервера, команда
//! отката, задание для обновлятора, признак здоровья и итоги для сервера.
//!
//! Что клиент помнит между запусками (`update-state.json` в папке данных):
//! наибольший принятый номер политики по каналу (старую политику повторно не примет) и
//! команды отката, которые уже выполнялись (каждая — один раз, петли нет).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use eh_shared::update_job::{Health, UpdaterJob, UpdaterResult, HEALTH_FILE, JOB_FILE, RESULT_FILE, UPDATER_EXE};
use eh_shared::update_policy::{self, Accepted, ClientContext, PolicyError, RollbackOrder, SignedPolicy};

use crate::updates::UpdateRelease;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RolloutMemory {
    pub stable_seq: Option<u64>,
    pub beta_seq: Option<u64>,
    pub done_orders: Vec<String>,
}

impl RolloutMemory {
    fn file(dir: &Path) -> PathBuf {
        dir.join("update-state.json")
    }

    pub fn load(dir: &Path) -> RolloutMemory {
        crate::safe_file::read_json(&Self::file(dir)).unwrap_or_default()
    }

    pub fn save(&self, dir: &Path) {
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = crate::safe_file::write_atomic(&Self::file(dir), &text);
        }
    }

    pub fn seq(&self, channel: &str) -> Option<u64> {
        if channel == "beta" {
            self.beta_seq
        } else {
            self.stable_seq
        }
    }

    pub fn remember_seq(&mut self, channel: &str, seq: u64) {
        let slot = if channel == "beta" { &mut self.beta_seq } else { &mut self.stable_seq };
        *slot = Some(slot.unwrap_or(0).max(seq));
    }

    pub fn mark_done(&mut self, order: &str) {
        if !self.done_orders.iter().any(|o| o == order) {
            self.done_orders.push(order.to_string());
            // Хватает последних команд: старые уже не придут (номер политики растёт)
            if self.done_orders.len() > 200 {
                self.done_orders.remove(0);
            }
        }
    }
}

/// Проверка политики ключами из приложения и решение для этого компьютера.
pub fn evaluate(
    trusted: &[String],
    signed: &SignedPolicy,
    memory: &RolloutMemory,
    channel: &str,
    current_version: &str,
    user_id: Option<i64>,
    now: i64,
) -> Result<Accepted, PolicyError> {
    let ctx = ClientContext {
        current_version,
        channel,
        user_id,
        now,
        last_seq: memory.seq(channel),
        done_orders: &memory.done_orders,
        floor: update_policy::ROLLBACK_FLOOR,
    };
    update_policy::accept(trusted.iter().map(String::as_str), signed, &ctx)
}

/// Тег в адресе: всё, кроме букв, цифр и «-._~».
const TAG: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');

/// Релиз отката: скачивается тем же путём, что обычное обновление (сумма + подпись).
pub fn rollback_release(order: &RollbackOrder, channel: &str) -> UpdateRelease {
    UpdateRelease {
        tag: order.target_tag.clone(),
        version: order.target_version.clone(),
        title: order.target_tag.clone(),
        notes: order.reason.clone(),
        installer_url: format!("/api/v1/updates/download?channel={channel}&tag={}", percent_encoding::utf8_percent_encode(&order.target_tag, TAG)),
        installer_name: order.installer_name.clone(),
        ..Default::default()
    }
}

// ------------------------------------------------------------------- здоровье

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// В начале запуска: версия стартовала, но ещё не подтвердила, что работает.
pub fn mark_started(dir: &Path, version: &str) {
    let h = Health { version: version.into(), pid: std::process::id(), started_at: now(), healthy_at: None };
    let _ = crate::safe_file::write_atomic(&dir.join(HEALTH_FILE), &serde_json::to_string(&h).unwrap_or_default());
}

/// Окно открыто и приложение проработало несколько секунд: обновлятор может спокойно
/// считать новую версию рабочей.
pub fn mark_healthy(dir: &Path, version: &str) {
    let mut h: Health = crate::safe_file::read_json(&dir.join(HEALTH_FILE)).unwrap_or_default();
    if h.version != version || h.pid != std::process::id() {
        h = Health { version: version.into(), pid: std::process::id(), started_at: now(), healthy_at: None };
    }
    h.healthy_at = Some(now());
    let _ = crate::safe_file::write_atomic(&dir.join(HEALTH_FILE), &serde_json::to_string(&h).unwrap_or_default());
}

// ------------------------------------------------------------------- обновлятор

/// Обновлятор лежит рядом с приложением (его ставит установщик).
pub fn bundled_updater() -> Option<PathBuf> {
    let p = crate::paths::root().join(UPDATER_EXE);
    p.is_file().then_some(p)
}

/// Копия обновлятора в папке данных и задание для него. Из папки установки его не
/// запускаем: установщик будет менять именно её.
pub fn launch_updater(dir: &Path, bundled: &Path, job: &UpdaterJob) -> std::io::Result<()> {
    let folder = dir.join("updater");
    std::fs::create_dir_all(&folder)?;
    let exe = folder.join(UPDATER_EXE);
    std::fs::copy(bundled, &exe)?;
    let job_path = dir.join(JOB_FILE);
    crate::safe_file::write_atomic(&job_path, &serde_json::to_string_pretty(job).map_err(std::io::Error::other)?)?;
    std::process::Command::new(&exe).arg("--job").arg(&job_path).current_dir(&folder).spawn().map(|_| ())
}

/// Итог прошлого задания обновлятора (читается один раз и удаляется).
pub fn take_result(dir: &Path) -> Option<UpdaterResult> {
    let path = dir.join(RESULT_FILE);
    let r: UpdaterResult = crate::safe_file::read_json(&path)?;
    let _ = std::fs::remove_file(&path);
    Some(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use eh_shared::update_policy::{sign, Decision, UpdatePolicy};
    use eh_shared::update_signature::{generate_key, public_key_to_pem};

    fn signed(key: &p256::ecdsa::SigningKey, seq: u64) -> SignedPolicy {
        let order = RollbackOrder {
            id: "rb-beta-9".into(),
            target_version: "0.6.0-beta.11".into(),
            target_tag: "v0.6.0-beta.11".into(),
            installer_name: "EditorHelper-Setup-0.6.0-beta.11.exe".into(),
            installer_sha256: "cd".repeat(32),
            affected: vec!["0.6.0-beta.12".into()],
            reason: "r".into(),
            test: false,
        };
        let now = now();
        sign(key, &UpdatePolicy { seq, channel: "beta".into(), issued_at: now, expires_at: now + 3600, rollback: Some(order), ..Default::default() })
    }

    #[test]
    fn memory_blocks_replay_and_repeat() {
        let dir = tempfile::tempdir().unwrap();
        let key = generate_key();
        let keys = vec![public_key_to_pem(key.verifying_key()).unwrap()];
        let mut m = RolloutMemory::load(dir.path());
        let a = evaluate(&keys, &signed(&key, 7), &m, "beta", "0.6.0-beta.12", Some(1), now()).unwrap();
        let Decision::Rollback(order) = a.decision else { panic!() };
        m.remember_seq("beta", a.policy.seq);
        m.mark_done(&order.id);
        m.save(dir.path());
        let m = RolloutMemory::load(dir.path());
        // Та же команда после перезапуска не выполняется второй раз
        assert_eq!(evaluate(&keys, &signed(&key, 7), &m, "beta", "0.6.0-beta.12", Some(1), now()).unwrap().decision, Decision::Nothing);
        // Старая политика (меньший номер) не принимается вовсе
        assert!(matches!(evaluate(&keys, &signed(&key, 6), &m, "beta", "0.6.0-beta.12", Some(1), now()), Err(PolicyError::Replayed { .. })));
        let r = rollback_release(&order, "beta");
        assert_eq!(r.installer_url, "/api/v1/updates/download?channel=beta&tag=v0.6.0-beta.11");
        assert!(crate::updates::is_safe_installer_name(&r.installer_name));
    }

    #[test]
    fn health_marker_and_result_file() {
        let dir = tempfile::tempdir().unwrap();
        mark_started(dir.path(), "0.6.0-beta.12");
        let h: Health = crate::safe_file::read_json(&dir.path().join(HEALTH_FILE)).unwrap();
        assert!(h.healthy_at.is_none() && h.pid == std::process::id());
        mark_healthy(dir.path(), "0.6.0-beta.12");
        let h: Health = crate::safe_file::read_json(&dir.path().join(HEALTH_FILE)).unwrap();
        assert!(h.healthy_at.is_some());
        assert!(take_result(dir.path()).is_none());
        std::fs::write(dir.path().join(RESULT_FILE), r#"{"id":"rb-1","status":"failed","restored":true}"#).unwrap();
        let r = take_result(dir.path()).unwrap();
        assert!(r.restored && r.status == "failed");
        assert!(take_result(dir.path()).is_none(), "итог читается один раз");
    }
}
