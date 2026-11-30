//! Подписанная политика обновлений: остановка распространения, проблемные версии и
//! глобальный откат на стабильную версию.
//!
//! Политику подписывает сервер отдельным ключом (не ключом релизов). Клиент принимает
//! её, только если подпись сходится с ключом, вшитым в приложение, срок не истёк и номер
//! не меньше уже виденного (старую политику нельзя подсунуть повторно). Команда отката
//! не содержит ничего исполняемого: только версию, имя и SHA-256 установщика. Сам
//! установщик клиент проверяет как обычное обновление — своей подписью релиза, поэтому
//! даже владелец ключа политики не заставит поставить файл, который не выпускался.
//!
//! Подписывается сообщение `EHPOL1\n<payload>`, где payload — JSON политики в том виде,
//! в каком он передаётся: никакой канонизации, подпись проверяется по тем же байтам.

use base64::{engine::general_purpose::STANDARD as B64, Engine};
use p256::ecdsa::signature::{Signer, Verifier};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use p256::pkcs8::DecodePublicKey;
use serde::{Deserialize, Serialize};

use crate::SemVer;

pub const SCHEME: &str = "EHPOL1";
/// Сколько живёт подписанная политика. Сервер переподписывает её при выдаче, так что
/// подключённые клиенты всегда получают свежую; старую копию после срока не примут.
pub const LIFETIME_SECONDS: i64 = 7 * 24 * 3600;
/// Допуск на расхождение часов клиента и сервера.
pub const CLOCK_SKEW_SECONDS: i64 = 15 * 60;

/// Ключи, которыми клиент проверяет политику (несколько — для ротации).
pub const TRUSTED_POLICY_KEYS: &[&str] = &["-----BEGIN PUBLIC KEY-----
MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAERaacKpNiFoF6PrgvkmBCAvHw5oqm
FKNtrniP9TgKKTezGLQAMkPXufIVEIXMuZmN0jpcwrIv+rDWqUBJTcOqQw==
-----END PUBLIC KEY-----"];

/// Ниже этой версии откат не уводит ни при какой политике: даже с украденным ключом
/// политики нельзя вернуть пользователей на древнюю версию с известными ошибками.
/// Поднимается вместе с выпусками, когда старые версии перестают быть безопасными.
pub const ROLLBACK_FLOOR: &str = "0.6.0-beta.10";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct RollbackOrder {
    /// Уникальный номер команды: одна и та же команда выполняется клиентом один раз.
    pub id: String,
    pub target_version: String,
    pub target_tag: String,
    pub installer_name: String,
    pub installer_sha256: String,
    /// С каких версий откатываться. Явный список: сборки, которых в нём нет, не трогаются.
    pub affected: Vec<String>,
    pub reason: String,
    /// Тестовый откат (только для выбранных аккаунтов).
    pub test: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdatePolicy {
    pub seq: u64,
    pub channel: String,
    pub issued_at: i64,
    pub expires_at: i64,
    /// Политика выписана для одного аккаунта (тестовый откат). None — для всех.
    pub audience: Option<i64>,
    /// Распространение остановлено: новые обновления не ставятся.
    pub paused: bool,
    /// Проблемные версии: не предлагаются и не ставятся.
    pub blocked: Vec<String>,
    pub rollback: Option<RollbackOrder>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct SignedPolicy {
    pub payload: String,
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyError {
    NoTrustedKeys,
    Malformed(String),
    BadSignature,
    Expired,
    FromTheFuture,
    /// Номер меньше уже принятого: повтор старой политики.
    Replayed { seen: u64, got: u64 },
    WrongChannel,
    WrongAudience,
}

impl std::fmt::Display for PolicyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PolicyError::NoTrustedKeys => write!(f, "нет ключей для проверки политики обновлений"),
            PolicyError::Malformed(m) => write!(f, "политика обновлений не разбирается: {m}"),
            PolicyError::BadSignature => write!(f, "подпись политики обновлений не сходится"),
            PolicyError::Expired => write!(f, "срок политики обновлений истёк"),
            PolicyError::FromTheFuture => write!(f, "политика обновлений выписана в будущем"),
            PolicyError::Replayed { seen, got } => write!(f, "политика №{got} старше уже принятой №{seen}"),
            PolicyError::WrongChannel => write!(f, "политика для другого канала обновлений"),
            PolicyError::WrongAudience => write!(f, "политика выписана для другого аккаунта"),
        }
    }
}

fn message(payload: &str) -> Vec<u8> {
    format!("{SCHEME}\n{payload}").into_bytes()
}

/// Подписывает политику: payload — ровно те байты, что уйдут клиенту.
pub fn sign(key: &SigningKey, policy: &UpdatePolicy) -> SignedPolicy {
    let payload = serde_json::to_string(policy).unwrap_or_default();
    let signature: Signature = key.sign(&message(&payload));
    SignedPolicy { payload, signature: B64.encode(signature.to_bytes()) }
}

/// Проверка подписи и разбор. Сроки, номер и адресата проверяет `accept`.
pub fn verify<'a, I>(trusted_public_keys_pem: I, signed: &SignedPolicy) -> Result<UpdatePolicy, PolicyError>
where
    I: IntoIterator<Item = &'a str>,
{
    let keys: Vec<&str> = trusted_public_keys_pem.into_iter().filter(|k| !k.trim().is_empty()).collect();
    if keys.is_empty() {
        return Err(PolicyError::NoTrustedKeys);
    }
    let bytes = B64.decode(signed.signature.trim()).map_err(|_| PolicyError::Malformed("подпись не base64".into()))?;
    let signature = Signature::from_slice(&bytes).map_err(|_| PolicyError::Malformed("подпись не той длины".into()))?;
    let msg = message(&signed.payload);
    let valid = keys.iter().filter_map(|pem| VerifyingKey::from_public_key_pem(pem.trim()).ok()).any(|k| k.verify(&msg, &signature).is_ok());
    if !valid {
        return Err(PolicyError::BadSignature);
    }
    serde_json::from_str::<UpdatePolicy>(&signed.payload).map_err(|e| PolicyError::Malformed(e.to_string()))
}

/// Что известно клиенту о себе.
#[derive(Debug, Clone)]
pub struct ClientContext<'a> {
    pub current_version: &'a str,
    pub channel: &'a str,
    pub user_id: Option<i64>,
    pub now: i64,
    /// Наибольший номер политики, принятый раньше (для этого канала).
    pub last_seq: Option<u64>,
    /// Команды отката, которые этот компьютер уже выполнил или отклонил.
    pub done_orders: &'a [String],
    pub floor: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Делать нечего.
    Nothing,
    /// Откатиться: команда прошла все проверки.
    Rollback(RollbackOrder),
    /// Команда есть, но этому клиенту её выполнять нельзя (причина для отчёта).
    Refused { order_id: String, reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Accepted {
    pub policy: UpdatePolicy,
    pub decision: Decision,
    /// Текущая версия помечена проблемной.
    pub current_blocked: bool,
}

fn same_version(a: &str, b: &str) -> bool {
    match (SemVer::parse(a), SemVer::parse(b)) {
        (Some(x), Some(y)) => x == y,
        _ => a.trim().eq_ignore_ascii_case(b.trim()),
    }
}

pub fn is_blocked(policy: &UpdatePolicy, version: &str) -> bool {
    policy.blocked.iter().any(|b| same_version(b, version))
}

/// Имя установщика, которое допускается в команде: только наш установщик этой версии.
pub fn expected_installer_name(version: &str) -> String {
    let v = SemVer::parse(version).map(|v| v.to_string()).unwrap_or_else(|| version.trim().to_string());
    format!("EditorHelper-Setup-{v}.exe")
}

/// Полная проверка: подпись, сроки, номер, канал, адресат, затем решение по команде.
pub fn accept<'a, I>(trusted: I, signed: &SignedPolicy, ctx: &ClientContext<'_>) -> Result<Accepted, PolicyError>
where
    I: IntoIterator<Item = &'a str>,
{
    let policy = verify(trusted, signed)?;
    if !policy.channel.eq_ignore_ascii_case(ctx.channel) {
        return Err(PolicyError::WrongChannel);
    }
    if policy.expires_at + CLOCK_SKEW_SECONDS < ctx.now {
        return Err(PolicyError::Expired);
    }
    if policy.issued_at > ctx.now + CLOCK_SKEW_SECONDS {
        return Err(PolicyError::FromTheFuture);
    }
    if let Some(seen) = ctx.last_seq {
        if policy.seq < seen {
            return Err(PolicyError::Replayed { seen, got: policy.seq });
        }
    }
    if policy.audience.is_some() && policy.audience != ctx.user_id {
        return Err(PolicyError::WrongAudience);
    }
    let current_blocked = is_blocked(&policy, ctx.current_version);
    let decision = match &policy.rollback {
        None => Decision::Nothing,
        Some(order) => decide(&policy, order, ctx),
    };
    Ok(Accepted { policy, decision, current_blocked })
}

fn decide(policy: &UpdatePolicy, order: &RollbackOrder, ctx: &ClientContext<'_>) -> Decision {
    let refuse = |reason: &str| Decision::Refused { order_id: order.id.clone(), reason: reason.into() };
    if order.id.trim().is_empty() || ctx.done_orders.iter().any(|d| d == &order.id) {
        return Decision::Nothing;
    }
    // Сборки вне списка (своя, тестовая, уже откатанная) команду не исполняют
    if !order.affected.iter().any(|a| same_version(a, ctx.current_version)) {
        return Decision::Nothing;
    }
    let (Some(target), Some(current)) = (SemVer::parse(&order.target_version), SemVer::parse(ctx.current_version)) else {
        return refuse("версия в команде не разбирается");
    };
    if target >= current {
        return refuse("команда отката ведёт не на более старую версию");
    }
    if SemVer::parse(ctx.floor).is_some_and(|floor| target < floor) {
        return refuse("целевая версия ниже минимально допустимой для отката");
    }
    if is_blocked(policy, &order.target_version) {
        return refuse("целевая версия сама помечена проблемной");
    }
    if order.installer_name != expected_installer_name(&order.target_version) {
        return refuse("имя установщика не совпадает с версией");
    }
    let sha = order.installer_sha256.trim();
    if sha.len() != 64 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return refuse("в команде нет SHA-256 установщика");
    }
    Decision::Rollback(order.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update_signature::{generate_key, public_key_to_pem};

    fn order() -> RollbackOrder {
        RollbackOrder {
            id: "rb-1".into(),
            target_version: "0.6.0-beta.11".into(),
            target_tag: "v0.6.0-beta.11".into(),
            installer_name: "EditorHelper-Setup-0.6.0-beta.11.exe".into(),
            installer_sha256: "ab".repeat(32),
            affected: vec!["0.6.0-beta.12".into()],
            reason: "ошибка входа".into(),
            test: false,
        }
    }

    fn policy() -> UpdatePolicy {
        UpdatePolicy { seq: 5, channel: "beta".into(), issued_at: 1000, expires_at: 1000 + LIFETIME_SECONDS, rollback: Some(order()), ..Default::default() }
    }

    fn ctx<'a>(done: &'a [String]) -> ClientContext<'a> {
        ClientContext { current_version: "0.6.0-beta.12", channel: "beta", user_id: Some(7), now: 2000, last_seq: Some(4), done_orders: done, floor: "0.6.0-beta.10" }
    }

    #[test]
    fn signed_rollback_is_accepted_once() {
        let key = generate_key();
        let public = public_key_to_pem(key.verifying_key()).unwrap();
        let signed = sign(&key, &policy());
        let a = accept([public.as_str()], &signed, &ctx(&[])).unwrap();
        assert_eq!(a.decision, Decision::Rollback(order()));
        // Уже выполненная команда не повторяется: нет петли откатов
        let done = vec!["rb-1".to_string()];
        assert_eq!(accept([public.as_str()], &signed, &ctx(&done)).unwrap().decision, Decision::Nothing);
    }

    #[test]
    fn forged_or_tampered_policy_is_rejected() {
        let key = generate_key();
        let other = generate_key();
        let public = public_key_to_pem(key.verifying_key()).unwrap();
        // Подписано чужим ключом
        let forged = sign(&other, &policy());
        assert_eq!(accept([public.as_str()], &forged, &ctx(&[])).unwrap_err(), PolicyError::BadSignature);
        // Подпись настоящая, содержимое подменено (другая целевая версия)
        let mut tampered = sign(&key, &policy());
        tampered.payload = tampered.payload.replace("0.6.0-beta.11", "0.5.0");
        assert_eq!(accept([public.as_str()], &tampered, &ctx(&[])).unwrap_err(), PolicyError::BadSignature);
        // Подписи нет или она мусорная
        let mut empty = sign(&key, &policy());
        empty.signature = "AAAA".into();
        assert!(matches!(accept([public.as_str()], &empty, &ctx(&[])), Err(PolicyError::Malformed(_))));
        assert_eq!(accept(Vec::<&str>::new(), &sign(&key, &policy()), &ctx(&[])).unwrap_err(), PolicyError::NoTrustedKeys);
    }

    #[test]
    fn replay_expiry_channel_and_audience() {
        let key = generate_key();
        let public = public_key_to_pem(key.verifying_key()).unwrap();
        let k = [public.as_str()];
        let mut old = policy();
        old.seq = 3;
        assert_eq!(accept(k, &sign(&key, &old), &ctx(&[])).unwrap_err(), PolicyError::Replayed { seen: 4, got: 3 });
        let mut expired = policy();
        expired.expires_at = 100;
        assert_eq!(accept(k, &sign(&key, &expired), &ctx(&[])).unwrap_err(), PolicyError::Expired);
        let mut future = policy();
        future.issued_at = 2000 + CLOCK_SKEW_SECONDS + 60;
        assert_eq!(accept(k, &sign(&key, &future), &ctx(&[])).unwrap_err(), PolicyError::FromTheFuture);
        let mut stable = policy();
        stable.channel = "stable".into();
        assert_eq!(accept(k, &sign(&key, &stable), &ctx(&[])).unwrap_err(), PolicyError::WrongChannel);
        let mut personal = policy();
        personal.audience = Some(99);
        assert_eq!(accept(k, &sign(&key, &personal), &ctx(&[])).unwrap_err(), PolicyError::WrongAudience);
        personal.audience = Some(7);
        assert!(matches!(accept(k, &sign(&key, &personal), &ctx(&[])).unwrap().decision, Decision::Rollback(_)));
    }

    #[test]
    fn unsafe_orders_are_refused() {
        let key = generate_key();
        let public = public_key_to_pem(key.verifying_key()).unwrap();
        let run = |o: RollbackOrder| {
            let mut p = policy();
            p.rollback = Some(o);
            accept([public.as_str()], &sign(&key, &p), &ctx(&[])).unwrap().decision
        };
        // «Откат» на более новую версию — это не откат
        let mut up = order();
        up.target_version = "0.6.0".into();
        up.installer_name = expected_installer_name("0.6.0");
        assert!(matches!(run(up), Decision::Refused { .. }));
        // Ниже пола: древняя версия недопустима даже с настоящей подписью
        let mut ancient = order();
        ancient.target_version = "0.5.3".into();
        ancient.installer_name = expected_installer_name("0.5.3");
        assert!(matches!(run(ancient), Decision::Refused { reason, .. } if reason.contains("минимально")));
        // Имя файла не наше
        let mut evil = order();
        evil.installer_name = "evil.exe".into();
        assert!(matches!(run(evil), Decision::Refused { .. }));
        let mut nosha = order();
        nosha.installer_sha256 = "zz".into();
        assert!(matches!(run(nosha), Decision::Refused { .. }));
        // Версия не в списке затронутых — ничего не делаем
        let mut other = order();
        other.affected = vec!["0.6.0-beta.13".into()];
        assert_eq!(run(other), Decision::Nothing);
        // Цель сама проблемная
        let mut p = policy();
        p.blocked = vec!["0.6.0-beta.11".into()];
        assert!(matches!(accept([public.as_str()], &sign(&key, &p), &ctx(&[])).unwrap().decision, Decision::Refused { .. }));
        p.blocked = vec!["v0.6.0-beta.12".into()];
        assert!(accept([public.as_str()], &sign(&key, &p), &ctx(&[])).unwrap().current_blocked);
    }
}
