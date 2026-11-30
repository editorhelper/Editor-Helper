//! Обход канала по номерам сообщений тем же кодом, что у автоимпорта (только чтение).
//! Настройки — как у сервера: TELEGRAM_API_ID, TELEGRAM_API_HASH, TELEGRAM_BOT_TOKEN.
//! `cargo run -p eh-server --example scan_channel -- <канал> [с какого номера] [сколько]`

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let channel = args.first().cloned().unwrap_or_default();
    let from: i32 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(1);
    let count: i32 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(300);
    let Some(key) = eh_server::telegram::posts::channel_key(&channel) else {
        eprintln!("использование: scan_channel <-100…|@имя> [с] [сколько]");
        std::process::exit(2);
    };
    let config = std::sync::Arc::new(eh_server::config::ServerConfig::load());
    let store = eh_server::telegram::mtproto::MtprotoPostStore::new_dyn(config);
    let mut at = from;
    let mut empty = 0;
    while at < from + count {
        match store.scan(&key, at, 100).await {
            Ok(list) => {
                if list.is_empty() {
                    empty += 1;
                }
                let full = std::env::var("SCAN_FULL_TEXT").is_ok();
                for m in &list {
                    if full {
                        println!("===== {} g={:?}\n{}\n", m.id, m.grouped_id, m.text);
                        continue;
                    }
                    let title = m.text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").chars().take(90).collect::<String>();
                    let files: Vec<String> = m.files.iter().map(|f| format!("{} ({} Б)", f.name, f.size_bytes)).collect();
                    println!(
                        "{:>5} g={:<20} {} edit={} photo={} text={}ch «{}» files={:?}",
                        m.id,
                        m.grouped_id.map(|g| g.to_string()).unwrap_or_default(),
                        m.date,
                        m.edit_date.map(|d| d.to_string()).unwrap_or_default(),
                        m.has_photo,
                        m.text.chars().count(),
                        title,
                        files
                    );
                }
            }
            Err(e) => {
                eprintln!("ошибка с {at}: {}", e.0);
                break;
            }
        }
        if empty >= 2 {
            break;
        }
        at += 100;
    }
}
