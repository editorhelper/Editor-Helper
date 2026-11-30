//! Проверка без окна: клиент разбирает каталог сервера, как в приложении, и печатает
//! карточки, подписи версий и способ установки. Для каждой версии — и то, что клиент
//! видит на этом компьютере: установлена ли она, чем это подтверждено, не стоит ли другая
//! версия той же программы. Запуск:
//! `cargo run -p eh-client --example catalog_check -- https://сервер`

fn main() {
    let base = std::env::args().nth(1).unwrap_or_else(|| "http://127.0.0.1:5080".into());
    let rt = tokio::runtime::Runtime::new().unwrap();
    let text = rt.block_on(async {
        // Сертификат IP-адреса выдан Let's Encrypt: обычная проверка TLS
        reqwest::get(format!("{base}/api/v1/catalog")).await.unwrap().text().await.unwrap()
    });
    let catalog: eh_client::model::CatalogResponse = eh_client::json::from_str_ci(&text).expect("каталог разбирается");
    let system = eh_client::install::detector::RealSystem::default();
    // Запомненное после установок не подмешиваем: проверяются только правила карточек
    let store = std::env::temp_dir().join(format!("eh-catalog-check-{}.json", std::process::id()));
    let detection = eh_client::install::program_detection::ProgramDetection::new(store);
    for card in &catalog.resources {
        let packages = card.install_packages();
        let labels = eh_client::card_versions::package_labels(card);
        println!("{} [{}] — {} версий", card.title, card.resource_type().as_str(), packages.len());
        for (p, label) in packages.iter().zip(&labels) {
            let names: Vec<&str> = p.files.iter().map(|f| f.name.as_str()).collect();
            let plan = eh_shared::package_plan::plan(&names, &p.mode, p.installer_path.as_deref());
            println!("   {label:<12} {:?} {:?} файлов: {} {}", p.install_method(), plan.scenario, p.files.len(), plan.problem.unwrap_or_default());
            let variant = card.for_package(p);
            let several = packages.len() > 1;
            let rule = match detection.rules_for(&variant, several) {
                Some(r) => {
                    let mut parts = vec![];
                    if let Some(n) = r.uninstall_name.as_deref() {
                        parts.push(format!("запись «{n}»{}", if r.whole_name { " (целиком)" } else { "" }));
                    }
                    if let Some(e) = r.exe_path.as_deref() {
                        parts.push(format!("exe {e}"));
                    }
                    if !r.files.is_empty() {
                        parts.push(format!("файлы {:?}", r.files));
                    }
                    parts.join(", ")
                }
                None => "нет правила".into(),
            };
            let seen = detection.detect(&variant, several, &system);
            let other = detection.other_version(&variant, several, &system);
            println!(
                "      на этом ПК: {:?}{}{}  [{rule}]",
                seen.state,
                seen.evidence.map(|e| format!(" — {e}")).unwrap_or_default(),
                other.map(|(e, v)| format!(" | стоит другая версия {v} ({e})")).unwrap_or_default(),
            );
        }
    }
}
