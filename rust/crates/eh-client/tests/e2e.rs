//! Сквозной сценарий «Rust-клиент ↔ Rust-сервер» по настоящему TCP. Владелец входит,
//! через админ-API создаёт карточку программы из поста канала (настоящий двухтомный RAR),
//! публикует её. Обычный пользователь видит карточку в каталоге, добавляет в избранное
//! и ставит программу: файлы идут через пакетный API сервера, распаковка — в
//! процессе-исполнителе. Подменены только Telegram (посты и Bot API) и запуск установщика.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use bytes::Bytes;
use futures_util::stream::{self, BoxStream, StreamExt};
use serde_json::{json, Value};

use eh_client::admin::{AdminPackage, AdminResource, AdminService};
use eh_client::cancel::CancelFlag;
use eh_client::catalog::RemoteCatalog;
use eh_client::favorites::Favorites;
use eh_client::install::detector::SystemProbe;
use eh_client::install::downloader::Downloader;
use eh_client::install::installer::{install, InstallContext, InstallStage};
use eh_client::install::program_detection::ProgramDetection;
use eh_client::model::InstallDetection;
use eh_client::platform::signature::SignatureState;
use eh_client::session::{MemorySecrets, SessionService};
use eh_server::config::ServerConfig;
use eh_server::storage::PackageFile;
use eh_server::telegram::posts::{PostError, PostStore, TelegramPostLink};

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../Editor Helper Client/tests/EditorHelper.Tests/Fixtures/Packages")
}

/// Посты канала: настоящие файлы-фикстуры, отдаются кусками по 64 КБ.
struct FakePosts {
    posts: HashMap<i32, Vec<(String, Vec<u8>)>>,
}

#[async_trait::async_trait]
impl PostStore for FakePosts {
    fn is_configured(&self) -> bool {
        true
    }
    async fn read_post(&self, link: &TelegramPostLink) -> Result<Vec<PackageFile>, PostError> {
        let files = self.posts.get(&link.message_id).ok_or_else(|| PostError("Пост не найден.".into()))?;
        Ok(files
            .iter()
            .enumerate()
            .map(|(i, (name, data))| PackageFile {
                name: name.clone(),
                size_bytes: data.len() as i64,
                message_id: link.message_id as i64 + i as i64,
                chat_id: Some(link.chat_key()),
                document_id: 1000 + i as i64,
                sha256: None,
            })
            .collect())
    }
    async fn open(&self, file: &PackageFile, offset: i64, count: i64) -> Result<BoxStream<'static, Result<Bytes, PostError>>, PostError> {
        let data = self.posts.values().flatten().find(|(n, _)| *n == file.name).map(|(_, d)| d.clone()).ok_or_else(|| PostError("нет файла".into()))?;
        let slice = data[offset as usize..(offset + count) as usize].to_vec();
        let chunks: Vec<Result<Bytes, PostError>> = slice.chunks(64 * 1024).map(|c| Ok(Bytes::copy_from_slice(c))).collect();
        Ok(stream::iter(chunks).boxed())
    }
}

async fn start_fake_bot() -> String {
    async fn handle(axum::extract::Path((_t, method)): axum::extract::Path<(String, String)>) -> axum::Json<Value> {
        let result = match method.as_str() {
            "getMe" => json!({ "id": 42, "is_bot": true, "first_name": "Bot", "username": "eh_test_bot" }),
            "getChat" => json!({ "id": -100, "type": "channel", "title": "Канал" }),
            "getChatMember" => json!({ "status": "member", "user": { "id": 1 } }),
            "getUpdates" => json!([]),
            _ => json!(true),
        };
        axum::Json(json!({ "ok": true, "result": result }))
    }
    let app = Router::new().route("/{token}/{method}", axum::routing::post(handle).get(handle));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

async fn start_server(dir: &Path) -> (String, eh_server::app::Shared) {
    let mut posts = HashMap::new();
    let two = ["Two.part1.rar", "Two.part2.rar"].iter().map(|n| (n.to_string(), std::fs::read(fixtures().join(n)).unwrap())).collect();
    posts.insert(20, two);
    let config = ServerConfig {
        data_dir: dir.to_path_buf(),
        content_root: dir.to_path_buf(),
        is_development: true,
        enable_development_login: true,
        enable_rate_limiting: false,
        telegram_token: Some("TEST:TOKEN".into()),
        telegram_channel: Some("@channel".into()),
        telegram_api_base: start_fake_bot().await,
        update_cache_seconds: 0,
        ..ServerConfig::default()
    };
    let state = eh_server::build_state(config, Some(Arc::new(FakePosts { posts }))).await.unwrap();
    let router = eh_server::app::build_router(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap() });
    (format!("http://127.0.0.1:{}", addr.port()), state)
}

async fn login(base: &str, name: &str) -> Arc<SessionService> {
    let s = SessionService::new(base, Arc::new(MemorySecrets::default()), format!("device-{name}-0123456789"), "pc".into());
    let ch = s.start_development_login(name).await.unwrap();
    s.complete_development_login(&ch.request_id, ch.code.as_deref().unwrap()).await.unwrap();
    s
}

struct Probe {
    marker: PathBuf,
}

impl SystemProbe for Probe {
    fn uninstall_entries(&self) -> Vec<(String, Option<String>)> {
        vec![]
    }
    fn program_folders(&self) -> Vec<(String, PathBuf)> {
        vec![]
    }
    fn folder_has_exe(&self, _: &Path) -> bool {
        false
    }
    fn registry_exists(&self, _: &str, _: Option<&str>) -> bool {
        false
    }
    fn file_version(&self, _: &Path) -> Option<String> {
        None
    }
    fn expand(&self, path: &str) -> Vec<PathBuf> {
        vec![PathBuf::from(path)]
    }
    fn file_exists(&self, path: &Path) -> bool {
        path == self.marker && path.exists()
    }
}

#[tokio::test]
async fn owner_publishes_and_user_installs_through_real_server() {
    let temp = tempfile::tempdir().unwrap();
    let (base, state) = start_server(&temp.path().join("server")).await;
    state.identity.run(|s| s.bootstrap_owner("Хозяин", None)).await.unwrap();
    let marker = temp.path().join("Program Files").join("Two").join("two.exe");

    // Владелец: проверка поста, создание и публикация карточки
    let owner = login(&base, "Хозяин").await;
    assert!(owner.current_user().unwrap().is_owner());
    let admin = AdminService::new(&base, owner.clone());
    let check = admin.resolve_post("https://t.me/c/123/20", "rar", None).await.unwrap();
    assert_eq!(check.files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["Two.part1.rar", "Two.part2.rar"], "{check:?}");
    assert!(check.problem.is_none(), "{check:?}");
    let card = AdminResource {
        title: "Two Tool".into(),
        description: "Программа из двух томов".into(),
        kind: "Program".into(),
        application: "Photoshop".into(),
        installation_type: "Installer".into(),
        version: Some("1.0".into()),
        packages: Some(vec![AdminPackage {
            version: Some("1.0".into()),
            post_url: "https://t.me/c/123/20".into(),
            mode: "rar".into(),
            installer_path: Some("Setup/setup.exe".into()),
            detection: InstallDetection { exe_path: Some(marker.display().to_string()), ..Default::default() },
            ..Default::default()
        }]),
        ..Default::default()
    };
    let created = admin.create(&card).await.unwrap();
    assert_eq!((created.status.as_str(), created.package.as_ref().map(|p| p.files.len())), ("draft", Some(2)), "{created:?}");
    let published = admin.set_status(&created.id, "publish").await.unwrap();
    assert_eq!(published.status, "published");
    assert!(admin.list().await.unwrap().iter().any(|r| r.id == created.id));

    // Обычный пользователь: админка закрыта, каталог и избранное работают
    let user = login(&base, "Пользователь").await;
    let err = AdminService::new(&base, user.clone()).list().await.unwrap_err();
    assert_eq!(err.status, 403, "{err}");
    let catalog = RemoteCatalog::new(&base, user.clone(), temp.path().join("cache")).unwrap();
    let all = catalog.all().await.unwrap();
    let resource = all.iter().find(|r| r.id == created.id).cloned().expect("карточка видна в каталоге");
    assert_eq!(resource.package.as_ref().unwrap().files.len(), 2);
    let fav = Favorites::server(&base, user.clone());
    assert!(fav.toggle(&resource.id).await.unwrap());
    let fav2 = Favorites::server(&base, user.clone());
    fav2.load().await.unwrap();
    assert!(fav2.contains(&resource.id), "избранное хранится на сервере");

    // Установка из поста через пакетный API
    let session = user.clone();
    let downloader = Downloader::new(reqwest::Client::new(), Arc::new(move |r: reqwest::RequestBuilder| session.authorize(r)));
    let launched: Arc<Mutex<Option<PathBuf>>> = Arc::default();
    let (l2, m2) = (launched.clone(), marker.clone());
    let root = temp.path().join("client");
    let ctx = InstallContext {
        access: None,
        root: root.clone(),
        downloader: Arc::new(downloader),
        detection: Arc::new(ProgramDetection::new(root.join("installed-programs.json"))),
        system: Arc::new(Probe { marker: marker.clone() }),
        invalidate: Arc::new(|| {}),
        choose_installer: None,
        // Пользователь подтвердил запуск в окне с подписью и SHA-256
        confirm_launch: Some(Arc::new(|_| Box::pin(async { true }))),
        auto_launch: Arc::new(|| false),
        confirm_copy: None,
        choose_folder: None,
        choose_option: None,
        copy_files: Arc::new(|_, _| Box::pin(async { Err("не используется".to_string()) })),
        documents: root.join("docs"),
        appdata: root.join("appdata"),
        portable_root: root.join("portable"),
        check_signature: Arc::new(|_| SignatureState::Unsigned),
        run_installer: Arc::new(move |path: PathBuf, _args, _installed, _status, _cancel| {
            let (l, m) = (l2.clone(), m2.clone());
            Box::pin(async move {
                *l.lock().unwrap() = Some(path);
                std::fs::create_dir_all(m.parent().unwrap()).unwrap();
                std::fs::write(&m, b"installed").unwrap();
                Ok(Some(0))
            })
        }),
        detection_grace: Duration::from_millis(300),
        ledger: Arc::new(eh_client::install::ledger::Ledger::new(root.join("installed-apps.json"))),
        uninstall: Default::default(),
        extract_worker: Some(PathBuf::from(env!("CARGO_BIN_EXE_eh-extract-worker"))),
    };
    let stages: Arc<Mutex<Vec<InstallStage>>> = Arc::default();
    let s2 = stages.clone();
    let out = install(&ctx, &resource, Arc::new(move |s| s2.lock().unwrap().push(s.stage)), CancelFlag::default()).await;
    assert!(out.installed, "{}", out.message);
    let exe = launched.lock().unwrap().clone().unwrap();
    assert!(exe.ends_with(Path::new("Setup").join("setup.exe")), "{}", exe.display());
    assert!(stages.lock().unwrap().contains(&InstallStage::Downloading));

    // Удаление карточки владельцем убирает её из каталога
    admin.delete(&created.id).await.unwrap();
    catalog.clear_cache();
    assert!(!catalog.all().await.unwrap().iter().any(|r| r.id == created.id));
}
