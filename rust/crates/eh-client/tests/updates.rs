//! Загрузка обновления с фейкового сервера: файл принимается только с верными суммой и
//! подписью, а при любой ошибке на диске не остаётся ни установщика, ни «.part».

use std::sync::Arc;
use std::time::Duration;

use axum::extract::Path as UrlPath;
use axum::routing::get;
use axum::Router;
use sha2::Digest;

use eh_client::cancel::CancelFlag;
use eh_client::session::{MemorySecrets, SessionService};
use eh_client::updates::{UpdateRelease, UpdateService};
use eh_shared::update_signature;

const NAME: &str = "EditorHelper-Setup-9.9.9.exe";

struct Fixture {
    payload: Vec<u8>,
    good_sig: String,
    foreign_sig: String,
    public_pem: String,
}

fn fixture() -> Fixture {
    let payload: Vec<u8> = (0..200_000u32).map(|i| (i * 31 % 251) as u8).collect();
    let hash = hex::encode(sha2::Sha256::digest(&payload));
    let key = update_signature::generate_key();
    let other = update_signature::generate_key();
    Fixture {
        good_sig: update_signature::sign(&key, "9.9.9", &hash, NAME),
        foreign_sig: update_signature::sign(&other, "9.9.9", &hash, NAME),
        public_pem: update_signature::public_key_to_pem(key.verifying_key()).unwrap(),
        payload,
    }
}

async fn serve(f: &Fixture) -> String {
    let payload = Arc::new(f.payload.clone());
    let hash = hex::encode(sha2::Sha256::digest(&f.payload));
    let (good, foreign) = (f.good_sig.clone(), f.foreign_sig.clone());
    let check = serde_json::json!({
        "stable": { "tag": "v9.9.9", "title": null, "notes": "n", "prerelease": false, "installerUrl": format!("/dl/ok/{NAME}"), "installerName": NAME, "sizeBytes": f.payload.len(), "htmlUrl": "https://example.org", "publishedAt": "2026-11-01T00:00:00Z" },
        "beta": null
    });
    let app = Router::new().route("/api/v1/updates/check", get(move || async move { axum::Json(check) })).route(
        "/dl/{scenario}/{file}",
        get(move |UrlPath((scenario, file)): UrlPath<(String, String)>| {
            let (payload, hash, good, foreign) = (payload.clone(), hash.clone(), good.clone(), foreign.clone());
            async move {
                use axum::http::StatusCode;
                use axum::response::IntoResponse;
                let body = |b: Vec<u8>| (StatusCode::OK, b).into_response();
                let missing = StatusCode::NOT_FOUND.into_response();
                if file.ends_with(".sha256") {
                    return match scenario.as_str() {
                        "nosum" => missing,
                        "badsum" => body(format!("{}  {NAME}", "0".repeat(64)).into_bytes()),
                        _ => body(format!("{}  {NAME}\n", hash.to_uppercase()).into_bytes()),
                    };
                }
                if file.ends_with(".sig") {
                    return match scenario.as_str() {
                        "nosig" => missing,
                        "foreign" => body(foreign.into_bytes()),
                        "garbage" => body(b"not-base64!!".to_vec()),
                        _ => body(good.into_bytes()),
                    };
                }
                let mut data = payload.as_ref().clone();
                if scenario == "tampered" {
                    data[1000] ^= 1;
                }
                body(data)
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://127.0.0.1:{}", addr.port())
}

fn release(scenario: &str, size: usize) -> UpdateRelease {
    UpdateRelease {
        tag: "v9.9.9".into(),
        version: "9.9.9".into(),
        installer_url: format!("/dl/{scenario}/{NAME}"),
        installer_name: NAME.into(),
        size_bytes: size as i64,
        ..Default::default()
    }
}

#[tokio::test]
async fn installer_accepted_only_with_valid_checksum_and_signature() {
    let f = fixture();
    let base = serve(&f).await;
    let session = SessionService::new(&base, Arc::new(MemorySecrets::default()), "d".repeat(20), "pc".into());
    let svc = UpdateService::with(&base, session, vec![f.public_pem.clone()], vec![Duration::from_millis(10)]).unwrap();

    let check = svc.check(false).await.unwrap();
    let stable = check.candidate().unwrap();
    assert_eq!((stable.version.as_str(), stable.title.as_str(), stable.size_bytes), ("9.9.9", "v9.9.9", f.payload.len() as i64));
    assert!(!check.beta_allowed);

    let dir = tempfile::tempdir().unwrap();
    let last = std::sync::Mutex::new((0i64, 0i64));
    let path = svc.download_installer(stable, dir.path(), &|r, t| *last.lock().unwrap() = (r, t), &CancelFlag::default()).await.unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), f.payload);
    assert_eq!(*last.lock().unwrap(), (f.payload.len() as i64, f.payload.len() as i64));

    for (scenario, expect) in [
        ("nosum", "нет контрольной суммы"),
        ("badsum", "не совпала"),
        ("tampered", "Контрольная сумма"),
        ("nosig", "не подписан"),
        ("foreign", "Подпись обновления не совпала"),
        ("garbage", "повреждена"),
    ] {
        let d = tempfile::tempdir().unwrap();
        let err = svc.download_installer(&release(scenario, f.payload.len()), d.path(), &|_, _| {}, &CancelFlag::default()).await.unwrap_err();
        assert!(err.contains(expect), "{scenario}: {err}");
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 0, "{scenario}: на диске ничего не должно остаться");
    }

    let bad_name = UpdateRelease { installer_name: "..\\evil.exe".into(), ..release("ok", 10) };
    assert!(svc.download_installer(&bad_name, dir.path(), &|_, _| {}, &CancelFlag::default()).await.is_err());
    assert!(
        UpdateService::with(
            "http://example.org",
            SessionService::new("https://h", Arc::new(MemorySecrets::default()), "d".repeat(20), "pc".into()),
            vec![],
            vec![]
        )
        .is_err(),
        "http не на localhost запрещён"
    );
}

#[test]
fn embedded_key_accepts_real_published_signature() {
    // Настоящий подписанный установщик 0.0.2-beta, если он собран локально
    let release = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../Setup/output");
    let Some(exe) = std::fs::read_dir(&release).ok().and_then(|d| {
        d.filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("EditorHelper-Setup-0.0.2-beta.exe")))
    }) else {
        eprintln!("SKIP: нет локального установщика 0.0.2-beta");
        return;
    };
    let sig = std::fs::read_to_string(format!("{}.sig", exe.display())).unwrap();
    let hash = hex::encode(sha2::Sha256::digest(std::fs::read(&exe).unwrap()));
    let verdict = update_signature::verify(eh_client::updates::TRUSTED_KEYS.iter().copied(), &sig, "0.0.2-beta", &hash, "EditorHelper-Setup-0.0.2-beta.exe");
    assert_eq!(verdict, update_signature::VerifyResult::Valid);
}
