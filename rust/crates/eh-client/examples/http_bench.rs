//! Нагрузочный замер HTTP для сравнения серверов (rust/tools/bench/bench.ps1):
//!   cargo run --release -p eh-client --example http_bench -- <url> <параллельно> <секунд>
//! Печатает одну строку JSON: запросы, ошибки, rps, p50/p95/p99 в мс, байт ответа.

use std::sync::Arc;
use std::time::{Duration, Instant};

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let url = args.first().cloned().expect("url");
    let concurrency: usize = args.get(1).and_then(|v| v.parse().ok()).unwrap_or(16);
    let seconds: u64 = args.get(2).and_then(|v| v.parse().ok()).unwrap_or(5);
    let client = reqwest::Client::builder().pool_max_idle_per_host(concurrency).build().unwrap();

    // Прогрев: соединения и кэши сервера
    for _ in 0..50 {
        let _ = client.get(&url).send().await.map(|r| r.status());
    }

    let deadline = Instant::now() + Duration::from_secs(seconds);
    let started = Instant::now();
    let results = Arc::new(tokio::sync::Mutex::new((Vec::<u32>::new(), 0u64, 0u64)));
    let mut tasks = vec![];
    for _ in 0..concurrency {
        let client = client.clone();
        let url = url.clone();
        let results = results.clone();
        tasks.push(tokio::spawn(async move {
            let mut lat = Vec::with_capacity(100_000);
            let (mut errors, mut bytes) = (0u64, 0u64);
            while Instant::now() < deadline {
                let t = Instant::now();
                match client.get(&url).send().await {
                    Ok(r) if r.status().is_success() => match r.bytes().await {
                        Ok(b) => {
                            bytes += b.len() as u64;
                            lat.push(t.elapsed().as_micros() as u32);
                        }
                        Err(_) => errors += 1,
                    },
                    _ => errors += 1,
                }
            }
            let mut r = results.lock().await;
            r.0.extend(lat);
            r.1 += errors;
            r.2 += bytes;
        }));
    }
    for t in tasks {
        let _ = t.await;
    }
    let elapsed = started.elapsed().as_secs_f64();
    let mut r = results.lock().await;
    r.0.sort_unstable();
    let pct = |p: f64| -> f64 {
        if r.0.is_empty() {
            return 0.0;
        }
        r.0[((r.0.len() as f64 - 1.0) * p) as usize] as f64 / 1000.0
    };
    println!(
        "{{\"requests\":{},\"errors\":{},\"rps\":{:.0},\"p50\":{:.3},\"p95\":{:.3},\"p99\":{:.3},\"bytes\":{}}}",
        r.0.len(),
        r.1,
        r.0.len() as f64 / elapsed,
        pct(0.50),
        pct(0.95),
        pct(0.99),
        if r.0.is_empty() { 0 } else { r.2 / r.0.len() as u64 }
    );
}
