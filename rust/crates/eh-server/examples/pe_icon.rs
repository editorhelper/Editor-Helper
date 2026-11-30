//! Иконка и сведения установщика из поста Telegram — тем же кодом, что у автоимпорта:
//! читаются только заголовок EXE и раздел ресурсов (кусками), файл не скачивается целиком
//! и не запускается. Настройки — как у сервера (TELEGRAM_API_ID, TELEGRAM_API_HASH,
//! TELEGRAM_BOT_TOKEN).
//! `cargo run -p eh-server --example pe_icon -- <папка> https://t.me/c/<канал>/<пост> …`

use std::sync::Arc;

use eh_server::autoimport::archive::{EntrySource, RangeSource};
use eh_server::autoimport::remote::{pe_info, Budget, RemoteSource};
use eh_server::telegram::posts::{PostStore, TelegramPostLink};

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((dir, links)) = args.split_first() else {
        eprintln!("использование: pe_icon <папка> <ссылка на пост>…");
        std::process::exit(2);
    };
    std::fs::create_dir_all(dir).expect("папка");
    let config = Arc::new(eh_server::config::ServerConfig::load());
    let store = eh_server::telegram::mtproto::MtprotoPostStore::new_dyn(config);
    for url in links {
        let Some(link) = TelegramPostLink::parse(Some(url)) else {
            eprintln!("{url}: не ссылка на пост");
            continue;
        };
        let files = match store.read_post(&link).await {
            Ok(f) => f,
            Err(e) => {
                eprintln!("{url}: {}", e.0);
                continue;
            }
        };
        // EXE, лежащие в zip/rar без сжатия: читаются по своим кускам архива
        for file in files.iter().filter(|f| [".zip", ".rar"].iter().any(|e| f.name.to_lowercase().ends_with(e))).cloned() {
            let (store, link_id) = (store.clone(), link.message_id);
            let rt = tokio::runtime::Handle::current();
            let dir = dir.clone();
            let done = tokio::task::spawn_blocking(move || {
                let budget = Budget::new(400, 64 * 1024 * 1024);
                let mut src = RemoteSource::new(store, file.clone(), rt, budget);
                let listing = {
                    let mut refs: Vec<&mut dyn RangeSource> = vec![&mut src];
                    eh_server::autoimport::archive::list(&mut refs)
                };
                let Ok(listing) = listing else { return vec![format!("{}: архив не прочитан", file.name)] };
                let mut out = vec![];
                for e in listing.entries.iter().filter(|e| e.name.to_lowercase().ends_with(".exe")) {
                    if !e.stored {
                        out.push(format!("{} / {}: сжат, ресурсы без распаковки не прочитать", file.name, e.name));
                        continue;
                    }
                    let mut refs: Vec<&mut dyn RangeSource> = vec![&mut src];
                    let mut es = EntrySource { volumes: &mut refs, segments: e.segments.clone() };
                    match pe_info(&mut es, &e.name) {
                        Some((meta, icon)) => {
                            out.push(format!("{} / {}: {meta:?}", file.name, e.name));
                            if let Some(png) = icon {
                                let path = format!("{dir}/{link_id}-{}.png", e.name.replace(['/', '\\', ' '], "_"));
                                std::fs::write(&path, &png).expect("иконка");
                                out.push(format!("  иконка: {path}"));
                            }
                        }
                        None => out.push(format!("{} / {}: сведения не прочитаны", file.name, e.name)),
                    }
                }
                out
            })
            .await
            .unwrap_or_default();
            for line in done {
                println!("{line}");
            }
        }
        for file in files.into_iter().filter(|f| f.name.to_lowercase().ends_with(".exe")) {
            let (store, name) = (store.clone(), file.name.clone());
            let rt = tokio::runtime::Handle::current();
            let budget = Budget::new(400, 64 * 1024 * 1024);
            let b = budget.clone();
            let result = tokio::task::spawn_blocking(move || {
                let mut src = RemoteSource::new(store, file, rt, b);
                pe_info(&mut src, &name)
            })
            .await
            .ok()
            .flatten();
            let (requests, bytes) = budget.used();
            match result {
                Some((meta, icon)) => {
                    println!("{url} «{}»: {meta:?} (запросов {requests}, прочитано {} КБ)", file_name(url), bytes / 1024);
                    if let Some(png) = icon {
                        let out = format!("{dir}/{}.png", link.message_id);
                        std::fs::write(&out, &png).expect("запись иконки");
                        println!("  иконка: {out} ({} КБ)", png.len() / 1024);
                    } else {
                        println!("  иконки в ресурсах нет");
                    }
                }
                None => println!("{url}: сведения не прочитаны (запросов {requests}, {} КБ)", bytes / 1024),
            }
        }
    }
}

fn file_name(url: &str) -> &str {
    url.rsplit('/').next().unwrap_or(url)
}
