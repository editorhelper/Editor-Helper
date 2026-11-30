//! Проверка подписи установщика перед публикацией — тем же кодом и тем же ключом, что у
//! клиента при обновлении: `cargo run -p eh-client --example verify_update -- <установщик.exe> <версия>`
//! (рядом должен лежать `<установщик.exe>.sig`).

use sha2::{Digest, Sha256};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [file, version] = args.as_slice() else {
        eprintln!("использование: verify_update <установщик.exe> <версия>");
        std::process::exit(2);
    };
    let bytes = std::fs::read(file).expect("установщик");
    let sha = hex::encode(Sha256::digest(&bytes));
    let signature = std::fs::read_to_string(format!("{file}.sig")).expect("файл .sig рядом с установщиком");
    let name = std::path::Path::new(file).file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let result = eh_shared::update_signature::verify(eh_client::updates::TRUSTED_KEYS.iter().copied(), signature.trim(), version, &sha, name);
    println!("{name} {version}: sha256 {sha}; подпись {result:?}");
    if result != eh_shared::update_signature::VerifyResult::Valid {
        std::process::exit(1);
    }
}
