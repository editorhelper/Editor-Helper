//! Подпись установщика обновления (ECDSA P-256 / SHA-256), формат совместим с C#.
//!
//! Подписывается сообщение `EHUPD1\n<версия>\n<sha256 файла>\n<имя файла>`, поэтому
//! подпись привязана к версии и имени: старый подписанный установщик нельзя выдать за
//! новую версию. Сама подпись — P1363 (r||s, 64 байта) в base64.

use base64::{engine::general_purpose::STANDARD as B64, Engine};
use p256::ecdsa::signature::{Signer, Verifier};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use p256::pkcs8::{DecodePrivateKey, DecodePublicKey, EncodePrivateKey, EncodePublicKey, LineEnding};

use crate::SemVer;

pub const SCHEME: &str = "EHUPD1";

/// Ключи подписи релизов, которым доверяют клиент и обновлятор (тот же ключ, что в
/// C#-клиенте, Services/UpdateTrust.cs). Несколько — для ротации.
pub const TRUSTED_UPDATE_KEYS: &[&str] = &["-----BEGIN PUBLIC KEY-----
MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAExRE9viOBharDKMvzZlv3sfJtwRsn
TKdF+v1D+Y51YhR8PmUwzq/8VqCV02DNJnTlffA7rOmdjXMsvfndMmBMsQ==
-----END PUBLIC KEY-----"];
pub const SIGNATURE_BYTES: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyResult {
    Valid,
    /// Подпись не подходит ни под один доверенный ключ.
    Invalid,
    /// Подписи нет или она не разбирается.
    Malformed,
    /// Ни одного ключа: проверить нечем, обновлению доверять нельзя.
    NoTrustedKeys,
}

pub fn build_message(version: &str, sha256_hex: &str, file_name: &str) -> Vec<u8> {
    // «v1.2.0» и «1.2.0» — одна и та же версия
    let normalized = SemVer::parse(version).map(|v| v.to_string()).unwrap_or_else(|| version.trim().to_string());
    format!("{SCHEME}\n{normalized}\n{}\n{file_name}", sha256_hex.trim().to_lowercase()).into_bytes()
}

pub fn generate_key() -> SigningKey {
    SigningKey::random(&mut p256::elliptic_curve::rand_core::OsRng)
}

pub fn private_key_from_pem(pem: &str) -> Result<SigningKey, String> {
    SigningKey::from_pkcs8_pem(pem.trim()).map_err(|e| format!("приватный ключ не разбирается: {e}"))
}

pub fn private_key_to_pem(key: &SigningKey) -> Result<String, String> {
    key.to_pkcs8_pem(LineEnding::LF).map(|p| p.to_string()).map_err(|e| e.to_string())
}

pub fn public_key_to_pem(key: &VerifyingKey) -> Result<String, String> {
    key.to_public_key_pem(LineEnding::LF).map_err(|e| e.to_string())
}

pub fn sign(key: &SigningKey, version: &str, sha256_hex: &str, file_name: &str) -> String {
    let signature: Signature = key.sign(&build_message(version, sha256_hex, file_name));
    B64.encode(signature.to_bytes())
}

/// Проверка по списку доверенных ключей (PEM). Несколько ключей нужны для ротации:
/// новый ключ добавляется раньше, чем убирается старый.
pub fn verify<'a, I>(trusted_public_keys_pem: I, signature_base64: &str, version: &str, sha256_hex: &str, file_name: &str) -> VerifyResult
where
    I: IntoIterator<Item = &'a str>,
{
    let keys: Vec<&str> = trusted_public_keys_pem.into_iter().filter(|k| !k.trim().is_empty()).collect();
    if keys.is_empty() {
        return VerifyResult::NoTrustedKeys;
    }
    let Ok(bytes) = B64.decode(signature_base64.trim()) else {
        return VerifyResult::Malformed;
    };
    if bytes.len() != SIGNATURE_BYTES {
        return VerifyResult::Malformed;
    }
    let Ok(signature) = Signature::from_slice(&bytes) else {
        return VerifyResult::Malformed;
    };
    let message = build_message(version, sha256_hex, file_name);
    for pem in keys {
        // Повреждённый ключ в списке не отменяет проверку по остальным
        if let Ok(key) = VerifyingKey::from_public_key_pem(pem.trim()) {
            if key.verify(&message, &signature).is_ok() {
                return VerifyResult::Valid;
            }
        }
    }
    VerifyResult::Invalid
}
