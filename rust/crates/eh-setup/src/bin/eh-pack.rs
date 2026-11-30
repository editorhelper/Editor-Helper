//! Сборка дистрибутива установщика.
//!   eh-pack pack <папка приложения> <payload.ehp>
//!   eh-pack attach <EditorHelperSetup.exe> <payload.ehp> <выход.exe>
//!   eh-pack list <payload.ehp | дистрибутив.exe>
//!   eh-pack sign <дистрибутив.exe> <версия> <выход.sig> [--key <private.pem>]
//!     ключ — из --key или из EH_UPDATE_SIGNING_KEY (содержимое PEM: CI не пишет секрет
//!     на диск); формат подписи тот же, что у C# Tools/UpdateSigner

use std::path::Path;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["sign", file, version, out, rest @ ..] => sign(Path::new(file), version, Path::new(out), rest),
        ["pack", src, out] => eh_setup::payload::pack(Path::new(src), Path::new(out)).map(|e| {
            let total: u64 = e.iter().map(|x| x.size).sum();
            println!(
                "упаковано файлов: {}, {:.1} МБ -> {:.1} МБ",
                e.len(),
                total as f64 / 1048576.0,
                std::fs::metadata(out).map(|m| m.len()).unwrap_or(0) as f64 / 1048576.0
            );
        }),
        ["attach", exe, payload, out] => eh_setup::embedded::attach(Path::new(exe), Path::new(payload), Path::new(out)).map(|_| println!("дистрибутив: {out}")),
        ["list", file] => list(Path::new(file)),
        _ => {
            eprintln!("использование: eh-pack pack <папка> <payload.ehp> | attach <setup.exe> <payload.ehp> <выход.exe> | list <файл> | sign <файл> <версия> <выход.sig> [--key <pem>]");
            std::process::exit(2);
        }
    };
    if let Err(e) = result {
        eprintln!("ошибка: {e}");
        std::process::exit(1);
    }
}

fn sign(file: &Path, version: &str, out: &Path, rest: &[&str]) -> std::io::Result<()> {
    // --trusted <public.pem>: подпись обязана проходить и проверку ключом, вшитым в клиент
    let (rest, trusted) = match rest {
        [head @ .., "--trusted", t] => (head, Some(std::fs::read_to_string(t)?)),
        other => (other, None),
    };
    let pem = match rest {
        ["--key", path] => std::fs::read_to_string(path)?,
        [] => std::env::var("EH_UPDATE_SIGNING_KEY").unwrap_or_default(),
        _ => return Err(std::io::Error::other("ожидалось: sign <файл> <версия> <выход> [--key <pem>] [--trusted <public.pem>]")),
    };
    if pem.trim().is_empty() {
        return Err(std::io::Error::other("нет приватного ключа: укажите --key или переменную EH_UPDATE_SIGNING_KEY"));
    }
    let key = eh_shared::update_signature::private_key_from_pem(&pem).map_err(std::io::Error::other)?;
    let (_, sha) = eh_setup::manifest::hash_file(file)?;
    let name = file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let signature = eh_shared::update_signature::sign(&key, version, &sha, &name);
    std::fs::write(out, &signature)?;
    // Сразу проверяем открытым ключом из того же приватного: подпись примет клиент
    let public = eh_shared::update_signature::public_key_to_pem(key.verifying_key()).map_err(std::io::Error::other)?;
    let check = eh_shared::update_signature::verify([public.as_str()], &signature, version, &sha, &name);
    println!("подпись: {} ({check:?})", out.display());
    if let Some(t) = trusted {
        let verdict = eh_shared::update_signature::verify([t.as_str()], &signature, version, &sha, &name);
        println!("проверка доверенным ключом клиента: {verdict:?}");
        if verdict != eh_shared::update_signature::VerifyResult::Valid {
            let _ = std::fs::remove_file(out);
            return Err(std::io::Error::other("ключ подписи не совпадает с ключом, которому доверяет клиент — подпись удалена"));
        }
    }
    Ok(())
}

fn list(file: &Path) -> std::io::Result<()> {
    let entries = match eh_setup::embedded::find(file)? {
        Some(loc) => {
            eh_setup::embedded::verify_hash(&loc)?;
            println!("вшитый payload: смещение {}, {} байт, сумма сходится", loc.offset, loc.length);
            eh_setup::payload::list(eh_setup::embedded::open(&loc)?)?
        }
        None => eh_setup::payload::list(std::io::BufReader::new(std::fs::File::open(file)?))?,
    };
    for e in &entries {
        println!("{:>12}  {}", e.size, e.path);
    }
    println!("файлов: {}", entries.len());
    Ok(())
}
