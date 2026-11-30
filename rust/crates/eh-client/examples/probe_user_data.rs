//! Проверка чтения настоящих данных C#-клиента (только чтение, секреты не выводятся).
fn main() {
    let dir = eh_client::paths::user_data();
    for name in ["session.bin", "device.key", "accounts.bin"] {
        let ok = std::fs::read(dir.join(name)).ok().and_then(|b| eh_client::platform::dpapi::unprotect(&b).ok());
        println!(
            "{name}: {}",
            match ok {
                Some(v) => format!("расшифрован, {} байт", v.len()),
                None => "нет или не расшифровался".into(),
            }
        );
    }
    let s = eh_client::settings::AppSettings::load();
    println!("settings: remote={} https={} effects={}", s.is_remote(), s.api_base_url.starts_with("https://"), s.effects_enabled);
    let id = eh_client::device::device_id();
    println!("device id: {} символов", id.len());
    let session = eh_client::session::SessionService::system(&s.api_base_url);
    println!("token present: {}", session.token().is_some());
    let cat = eh_client::catalog::RemoteCatalog::new(&s.api_base_url, session, dir.clone()).unwrap();
    let path = cat.offline_copy_path();
    let offline: Option<eh_client::model::CatalogResponse> = eh_client::safe_file::read_json(&path);
    println!("offline copy {}: {:?}", path.file_name().unwrap().to_string_lossy(), offline.map(|c| c.resources.len()));
}
