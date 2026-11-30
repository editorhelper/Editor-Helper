//! Утилита сборки дистрибутива: упаковка, вшивание, список и подпись обновления.

use std::process::Command;

use eh_shared::update_signature::{self, VerifyResult};

fn pack() -> Command {
    Command::new(env!("CARGO_BIN_EXE_eh-pack"))
}

#[test]
fn pack_attach_list_and_sign() {
    let dir = tempfile::tempdir().unwrap();
    let app = dir.path().join("payload");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(app.join("EditorHelper.exe"), b"MZ app").unwrap();
    let setup = dir.path().join("EditorHelperSetup.exe");
    std::fs::write(&setup, b"MZ setup").unwrap();
    let payload = dir.path().join("payload.ehp");
    let dist = dir.path().join("EditorHelper-Setup-1.2.3.exe");

    assert!(pack().args(["pack", app.to_str().unwrap(), payload.to_str().unwrap()]).status().unwrap().success());
    assert!(pack().args(["attach", setup.to_str().unwrap(), payload.to_str().unwrap(), dist.to_str().unwrap()]).status().unwrap().success());
    let out = pack().args(["list", dist.to_str().unwrap()]).output().unwrap();
    assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("EditorHelper.exe"));

    // Подпись своим тестовым ключом; клиент проверяет её тем же кодом
    let key = update_signature::generate_key();
    let pem_path = dir.path().join("test-private.pem");
    std::fs::write(&pem_path, update_signature::private_key_to_pem(&key).unwrap()).unwrap();
    let sig = dir.path().join("dist.sig");
    let out = pack().args(["sign", dist.to_str().unwrap(), "1.2.3", sig.to_str().unwrap(), "--key", pem_path.to_str().unwrap()]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let public = update_signature::public_key_to_pem(key.verifying_key()).unwrap();
    let (_, sha) = eh_setup::manifest::hash_file(&dist).unwrap();
    let signature = std::fs::read_to_string(&sig).unwrap();
    assert_eq!(update_signature::verify([public.as_str()], &signature, "1.2.3", &sha, "EditorHelper-Setup-1.2.3.exe"), VerifyResult::Valid);
    assert_ne!(
        update_signature::verify([public.as_str()], &signature, "1.2.4", &sha, "EditorHelper-Setup-1.2.3.exe"),
        VerifyResult::Valid,
        "другая версия — подпись не подходит"
    );

    // Без ключа — понятная ошибка, а не пустая подпись
    let out = pack().args(["sign", dist.to_str().unwrap(), "1.2.3", sig.to_str().unwrap()]).env_remove("EH_UPDATE_SIGNING_KEY").output().unwrap();
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("нет приватного ключа"));
}
