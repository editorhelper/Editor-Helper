//! Автоимпорт целиком: фейковый канал Telegram с настоящими архивами (фикстуры WinRAR и
//! крейта unrar), изолированная папка данных, сервер в процессе. Ничего не запускается —
//! «установщики» здесь — свой безопасный DemoApp-Setup.exe и cmd.exe с подменённой подписью.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use bytes::Bytes;
use futures_util::stream::{self, BoxStream, StreamExt};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use eh_server::autoimport::model::status;
use eh_server::config::ServerConfig;
use eh_server::storage::PackageFile;
use eh_server::telegram::posts::{ChannelMessage, PostContent, PostError, PostStore, TelegramPostLink};

const CHAT: &str = "c:777";

// ---------------------------------------------------------------- фейковый канал

#[derive(Default)]
struct Channel {
    messages: Mutex<Vec<ChannelMessage>>,
    data: Mutex<HashMap<i64, Vec<u8>>>,
    /// Обход канала падает (недоступен API).
    scan_fails: Mutex<bool>,
    /// Файлы не отдаются (ошибка скачивания).
    open_fails: Mutex<bool>,
    next_doc: Mutex<i64>,
}

impl Channel {
    fn post(&self, id: i32, group: Option<i64>, text: &str, file: Option<(&str, Vec<u8>)>) -> i64 {
        let mut doc = 0;
        let files = match file {
            Some((name, bytes)) => {
                let mut n = self.next_doc.lock().unwrap();
                *n += 1;
                doc = 90_000 + *n;
                let f = PackageFile { name: name.into(), size_bytes: bytes.len() as i64, message_id: id as i64, chat_id: Some(CHAT.into()), document_id: doc, sha256: None };
                self.data.lock().unwrap().insert(doc, bytes);
                vec![f]
            }
            None => vec![],
        };
        let mut m = self.messages.lock().unwrap();
        m.retain(|x| x.id != id);
        m.push(ChannelMessage { id, grouped_id: group, date: chrono::Utc::now().timestamp() - 7200, text: text.into(), files, ..Default::default() });
        doc
    }

    /// Тот же документ в другом сообщении (пересланный файл).
    fn forward(&self, id: i32, from: i32, text: &str) {
        let mut m = self.messages.lock().unwrap();
        let mut copy = m.iter().find(|x| x.id == from).unwrap().clone();
        copy.id = id;
        copy.text = text.into();
        copy.grouped_id = None;
        for f in copy.files.iter_mut() {
            f.message_id = id as i64;
        }
        m.push(copy);
    }

    fn edit_text(&self, id: i32, text: &str) {
        let mut m = self.messages.lock().unwrap();
        let x = m.iter_mut().find(|x| x.id == id).unwrap();
        x.text = text.into();
        x.edit_date = Some(chrono::Utc::now().timestamp());
    }
}

#[async_trait::async_trait]
impl PostStore for Channel {
    fn is_configured(&self) -> bool {
        true
    }
    async fn read_post(&self, link: &TelegramPostLink) -> Result<Vec<PackageFile>, PostError> {
        Ok(self.read_post_content(link).await?.files)
    }
    async fn read_post_content(&self, link: &TelegramPostLink) -> Result<PostContent, PostError> {
        let m = self.messages.lock().unwrap();
        let target = m.iter().find(|x| x.id == link.message_id).ok_or_else(|| PostError("Пост не найден.".into()))?;
        let album: Vec<&ChannelMessage> = match target.grouped_id {
            Some(g) => m.iter().filter(|x| x.grouped_id == Some(g)).collect(),
            None => vec![target],
        };
        let files: Vec<PackageFile> = album.iter().flat_map(|x| x.files.clone()).collect();
        let text = album.iter().map(|x| x.text.trim()).filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n\n");
        Ok(PostContent { text, files, photo: None })
    }
    async fn open(&self, file: &PackageFile, offset: i64, count: i64) -> Result<BoxStream<'static, Result<Bytes, PostError>>, PostError> {
        if *self.open_fails.lock().unwrap() {
            return Err(PostError("Ошибка Telegram: FILE_REFERENCE_EXPIRED".into()));
        }
        let data = self.data.lock().unwrap().get(&file.document_id).cloned().ok_or_else(|| PostError("нет файла".into()))?;
        let start = (offset.max(0) as usize).min(data.len());
        let end = (start + count.max(0) as usize).min(data.len());
        let chunks: Vec<Result<Bytes, PostError>> = data[start..end].chunks(64 * 1024).map(|c| Ok(Bytes::copy_from_slice(c))).collect();
        Ok(stream::iter(chunks).boxed())
    }
    async fn scan(&self, chat_key: &str, from: i32, count: i32) -> Result<Vec<ChannelMessage>, PostError> {
        if *self.scan_fails.lock().unwrap() {
            return Err(PostError("Ошибка Telegram: Connection reset".into()));
        }
        assert_eq!(chat_key, CHAT);
        let m = self.messages.lock().unwrap();
        let mut out: Vec<ChannelMessage> = m.iter().filter(|x| x.id >= from && x.id < from + count).cloned().collect();
        out.sort_by_key(|x| x.id);
        Ok(out)
    }
}

// ---------------------------------------------------------------- стенд

struct Stand {
    state: eh_server::app::Shared,
    dir: std::path::PathBuf,
}

async fn stand_with(channel: Arc<Channel>, dir: &std::path::Path) -> Stand {
    stand_config(channel, dir, true).await
}

async fn stand_config(channel: Arc<Channel>, dir: &std::path::Path, autoimport: bool) -> Stand {
    let config = ServerConfig {
        autoimport,
        data_dir: dir.to_path_buf(),
        content_root: dir.to_path_buf(),
        is_development: true,
        enable_development_login: true,
        enable_rate_limiting: false,
        telegram_token: None,
        files_channel: Some("c:777".into()),
        owner_telegram_id: Some(777),
        update_cache_seconds: 0,
        ..ServerConfig::default()
    };
    let state = eh_server::build_state(config, Some(channel.clone())).await.unwrap();
    Stand { state, dir: dir.to_path_buf() }
}

impl Stand {
    async fn run(&self) -> eh_server::autoimport::model::RunRecord {
        eh_server::autoimport::run_once(&self.state, "manual").await
    }
    async fn items(&self) -> Vec<eh_server::autoimport::model::Item> {
        self.state.autoimport.load().await.unwrap().items
    }
    async fn item(&self, id: i32) -> eh_server::autoimport::model::Item {
        let key = format!("{CHAT}/{id}");
        self.items().await.into_iter().find(|i| i.key == key).unwrap_or_else(|| panic!("нет ресурса {key}"))
    }
    async fn card(&self, id: &str) -> eh_server::storage::ResourceRecord {
        self.state.catalog.find(id).await.unwrap().unwrap()
    }
    async fn call(&self, method: &str, path: &str, token: &str, body: Option<Value>) -> (StatusCode, Value) {
        let router = eh_server::app::build_router(self.state.clone());
        let mut req = Request::builder().method(method).uri(path).header("host", "test.local").header("authorization", format!("Bearer {token}"));
        let body = match body {
            Some(v) => {
                req = req.header("content-type", "application/json");
                Body::from(serde_json::to_vec(&v).unwrap())
            }
            None => Body::empty(),
        };
        let mut request = req.body(body).unwrap();
        request.extensions_mut().insert(ConnectInfo("127.0.0.1:5555".parse::<SocketAddr>().unwrap()));
        let response = router.oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }
    async fn owner(&self) -> String {
        let id = self.state.identity.clone();
        id.run(|s| s.bootstrap_owner("Хозяин", None)).await.unwrap();
        id.run(|s| s.create_local_development_session("Хозяин")).await.unwrap().token
    }
}

fn fixture(name: &str) -> Vec<u8> {
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    std::fs::read(base.join("tests/fixtures/archives").join(name)).or_else(|_| std::fs::read(base.join("../../vendor/unrar/data").join(name))).unwrap()
}

fn patch_utf16(data: &mut [u8], old: &str, new: &str) {
    let o: Vec<u8> = old.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
    let mut n: Vec<u8> = new.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
    n.resize(o.len(), 0);
    let i = data.windows(o.len()).position(|w| w == o.as_slice()).unwrap();
    data[i..i + o.len()].copy_from_slice(&n);
}

/// cmd.exe со сведениями о версии SFX-оболочки сборщика (как у репаков в канале).
fn repack_exe() -> Option<Vec<u8>> {
    let mut b = std::fs::read(r"C:\Windows\System32\cmd.exe").ok()?;
    patch_utf16(&mut b, "Microsoft Corporation", "KpoJIuK");
    patch_utf16(&mut b, "© Microsoft Corporation. All rights reserved.", "© KpoJIuK");
    patch_utf16(&mut b, "Windows Command Processor", "SFX module");
    Some(b)
}

/// Канал как в жизни: версии программы, плагин в RAR с папкой в тексте, многотомный архив
/// с установщиком внутри, скрипт, альбом из двух продуктов, активатор и файл лицензии.
fn fill(c: &Channel) -> bool {
    let Some(sfx) = repack_exe() else { return false };
    c.post(10, None, "w", Some(("Adobe.Media.Encoder.2024.v24.6.1.2.exe", sfx.clone())));
    c.post(11, None, "w", Some(("Adobe.Media.Encoder.2025.v25.6.0.98.exe", sfx)));
    c.post(
        12,
        None,
        "Effect Pro — это плагин, который добавляет красивое свечение.\n\nУстановка (AE): C:\\Program Files\\Adobe\\Adobe After Effects <версия>\\Support Files\\Plug-ins\\\n\n#effect",
        Some(("Effect Pro.rar", fixture("plugin5.rar"))),
    );
    c.post(13, Some(5), "", Some(("DemoApp 1.0.part1.rar", fixture("multi5.part1.rar"))));
    c.post(14, Some(5), "", Some(("DemoApp 1.0.part2.rar", fixture("multi5.part2.rar"))));
    c.post(15, Some(5), "DemoApp 1.0 RePack by Tester\nТестовая программа.", Some(("DemoApp 1.0.part3.rar", fixture("multi5.part3.rar"))));
    c.post(
        16,
        None,
        "Fast Tool — это скрипт-панель для After Effects, которая ускоряет работу со слоями.\nУстановка (AE): C:\\Program Files\\Adobe\\Adobe After Effects <версия>\\Support Files\\Scripts\\ScriptUI Panels\\",
        Some(("Fast Tool by Someone.jsx", b"// script\nalert(1);".to_vec())),
    );
    c.post(17, None, "АКТИВАТОР ДЛЯ Tool", Some(("Tool Activation Service Unlocker.exe", vec![1u8; 4096])));
    c.post(18, None, "Укажите данный файл в качестве лицензии — плагин будет активирован.", Some(("Effect.license", vec![2u8; 64])));
    c.post(19, Some(6), "", Some(("RedGiant-2026.1.0-Win.exe", b"MZ not really".to_vec())));
    c.post(20, Some(6), "Red Giant + Universe — набор плагинов.", Some(("Universe-2026.0.1_Win.exe", b"MZ not really either".to_vec())));
    true
}

// ---------------------------------------------------------------- тесты

#[tokio::test]
async fn discovers_analyzes_and_creates_drafts_without_duplicates_across_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let channel = Arc::new(Channel::default());
    if !fill(&channel) {
        eprintln!("SKIP: нет cmd.exe");
        return;
    }
    let s = stand_with(channel.clone(), dir.path()).await;
    let run = s.run().await;
    assert!(run.ok, "{run:?}");
    assert_eq!(run.new_items, 9, "{run:?}");

    // Две версии Media Encoder — одна карточка, черновик, описание по справочнику
    let a = s.item(10).await;
    let b = s.item(11).await;
    assert_eq!((a.status.as_str(), b.status.as_str()), (status::IMPORTED, status::IMPORTED), "{a:#?}\n{b:#?}");
    assert_eq!(a.card_id, b.card_id);
    assert!(a.card_created && !b.card_created);
    assert_eq!(a.build.as_deref(), Some("RePack by KpoJIuK"), "автор из метаданных установщика: {a:#?}");
    let ame = s.card(a.card_id.as_deref().unwrap()).await;
    assert_eq!((ame.title.as_str(), ame.status.as_str(), ame.kind.as_str()), ("Adobe Media Encoder", "draft", "Program"));
    assert_eq!(ame.author.as_deref(), Some("Adobe"));
    let long = ame.long_description.clone().unwrap();
    assert!(long.starts_with("**Adobe Media Encoder** — ") && long.contains("**Основные возможности:**") && long.contains("**Версии:** Adobe Media Encoder 2024–2025"), "{long}");
    assert!(ame.all_packages().iter().all(|p| p.pending), "версии не публикуются без проверки");
    assert_eq!(ame.all_packages().len(), 2);
    let banner = ame.banner.clone().expect("обложка");
    assert!(s.state.sources.local_files_root().join(banner.local_path.unwrap()).is_file(), "файл обложки на месте");
    assert!(s.dir.exists());

    // Плагин в RAR: состав прочитан, копирование в Plug-ins
    let fx = s.item(12).await;
    assert_eq!(fx.status, status::IMPORTED, "{fx:#?}");
    assert_eq!(fx.method.as_deref(), Some("copy"));
    assert!(fx.archive.as_ref().is_some_and(|x| x.complete && x.notable.iter().any(|n| n.ends_with("Effect.aex"))), "{fx:#?}");
    let card = s.card(fx.card_id.as_deref().unwrap()).await;
    assert_eq!((card.kind.as_str(), card.title.as_str()), ("Plugin", "Effect Pro"));
    let p = card.package.as_ref().unwrap();
    assert_eq!(p.target.as_ref().unwrap().kind, eh_shared::install_recipe::TargetKind::AePlugins);
    assert!(p.inner_files.iter().any(|n| n == "Plugin/Effect.aex"));
    assert!(card.description.starts_with("Плагин, который добавляет"), "{}", card.description);

    // Многотомный архив: установщик внутри найден, сведения EXE прочитаны из несжатых данных
    let demo = s.item(13).await;
    assert_eq!(demo.files.len(), 3);
    assert_eq!(demo.installer.as_deref().map(|p| p.replace('\\', "/")), Some("App/setup.exe".into()), "{demo:#?}");
    assert_eq!(demo.build.as_deref(), Some("RePack by Tester"));
    let card = s.card(demo.card_id.as_deref().unwrap()).await;
    assert!(card.package.as_ref().unwrap().installer_meta.as_ref().is_some_and(|m| m.file == "App/setup.exe"), "{:?}", card.package);

    // Скрипт: разработчик из имени файла (не автор репака), папка ScriptUI Panels
    let script = s.item(16).await;
    let card = s.card(script.card_id.as_deref().unwrap()).await;
    assert_eq!((card.kind.as_str(), card.author.as_deref()), ("Script", Some("Someone")));
    assert_eq!(card.package.as_ref().unwrap().target.as_ref().unwrap().kind, eh_shared::install_recipe::TargetKind::AeScriptUiPanels);

    // Активатор и файл лицензии не импортируются
    assert_eq!(s.item(17).await.status, status::BLOCKED);
    assert_eq!(s.item(18).await.status, status::BLOCKED);
    // Альбом из двух продуктов — две карточки
    let (rg, uni) = (s.item(19).await, s.item(20).await);
    assert_ne!(rg.card_id, uni.card_id, "{rg:#?}\n{uni:#?}");
    assert_eq!((rg.card_title.as_deref(), rg.version.as_deref()), (Some("Red Giant"), Some("2026.1.0")));
    let rg_card = s.card(rg.card_id.as_deref().unwrap()).await;
    assert_eq!(rg_card.package.as_ref().unwrap().detection.uninstall_name.as_deref(), Some("Red Giant 2026.1.0"), "имя от продукта, не от заголовка альбома");
    assert_eq!((uni.card_title.as_deref(), uni.version.as_deref()), (Some("Red Giant Universe"), Some("2026.0.1")));

    let cards_before = s.state.catalog.load_catalog().await.unwrap().resources.len();
    assert_eq!(cards_before, 6, "AME, Effect Pro, DemoApp, Fast Tool, Red Giant, Universe");

    // Повторный обход: ничего нового, дубликатов нет
    let run = s.run().await;
    assert!(run.ok && run.new_items == 0 && run.analyzed == 0, "{run:?}");
    assert_eq!(s.state.catalog.load_catalog().await.unwrap().resources.len(), cards_before);

    // «Перезапуск сервера»: новый экземпляр на тех же данных продолжает с того же места
    drop(s);
    channel.post(21, None, "w", Some(("Adobe.Media.Encoder.2026.v26.0.0.60.exe", repack_exe().unwrap())));
    let s = stand_with(channel.clone(), dir.path()).await;
    let run = s.run().await;
    assert!(run.ok, "{run:?}");
    assert_eq!((run.new_items, run.analyzed), (1, 1), "обработан только новый файл: {run:?}");
    let new = s.item(21).await;
    assert_eq!(new.card_id, a.card_id, "новая версия — в ту же карточку");
    let ame = s.card(a.card_id.as_deref().unwrap()).await;
    assert_eq!(ame.all_packages().len(), 3);
    assert_eq!(ame.version, "2026");
    assert!(ame.long_description.unwrap().contains("**Версии:** Adobe Media Encoder 2024–2026"), "автотекст обновлён: строка версий");
    assert_eq!(s.state.catalog.load_catalog().await.unwrap().resources.len(), cards_before);
    let st = s.state.autoimport.load().await.unwrap();
    assert_eq!(st.scanned_to, 21);
    assert!(st.runs.len() >= 3 && st.last_success_at.is_some());
}

#[tokio::test]
async fn manual_cards_are_linked_and_owner_edits_survive_reanalysis() {
    let dir = tempfile::tempdir().unwrap();
    let channel = Arc::new(Channel::default());
    let Some(sfx) = repack_exe() else { return };
    // Карточка, заведённая вручную из поста 30 (эталон After Effects)
    let doc = channel.post(30, None, "Adobe After Effects 2020", Some(("Adobe After Effects 2020.exe", sfx.clone())));
    let manual = eh_server::storage::ResourceRecord {
        id: "ae-manual".into(),
        slug: "ae".into(),
        title: "Adobe After Effects".into(),
        description: "Моё описание".into(),
        kind: "Program".into(),
        application: "After Effects".into(),
        status: "published".into(),
        package: Some(eh_server::storage::InstallPackage {
            id: "p1".into(),
            version: Some("2020".into()),
            post_url: "https://t.me/c/777/30".into(),
            files: vec![PackageFile { name: "Adobe After Effects 2020.exe".into(), size_bytes: sfx.len() as i64, message_id: 30, chat_id: Some(CHAT.into()), document_id: doc, sha256: None }],
            ..Default::default()
        }),
        ..Default::default()
    };
    let s = stand_with(channel.clone(), dir.path()).await;
    s.state.catalog.upsert(manual).await.unwrap();
    let before = serde_json::to_string(&s.card("ae-manual").await).unwrap();
    // Пересланный тот же файл и повторная загрузка того же файла другим документом
    channel.forward(31, 30, "Adobe After Effects 2020 — ещё раз");
    channel.post(32, None, "Adobe After Effects 2020", Some(("Adobe After Effects 2020.exe", sfx.clone())));
    let run = s.run().await;
    assert!(run.ok, "{run:?}");
    assert_eq!(s.item(30).await.status, status::LINKED);
    assert_eq!(s.item(31).await.status, status::LINKED, "тот же документ — та же версия");
    assert_eq!(s.item(32).await.status, status::DUPLICATE, "{:#?}", s.item(32).await);
    assert_eq!(serde_json::to_string(&s.card("ae-manual").await).unwrap(), before, "ручная карточка не изменилась ни на байт");
    assert_eq!(s.state.catalog.load_catalog().await.unwrap().resources.len(), 1);

    // Карточка автоимпорта, которую владелец поправил
    channel.post(40, None, "Element 3D — 3D-плагин для After Effects.", Some(("Element 3D 2.2.3.zip", fixture("plugin.zip"))));
    let run = s.run().await;
    assert!(run.ok, "{run:?}");
    let e3d = s.item(40).await;
    let id = e3d.card_id.clone().unwrap();
    let mut card = s.card(&id).await;
    assert_eq!(card.title, "Element 3D");
    let auto_long = card.long_description.clone().unwrap();
    card.description = "Описание владельца".into();
    let mut p = card.package.clone().unwrap();
    p.version = Some("2.2.3-ручная".into());
    p.locked.push("version".into());
    card.package = Some(p);
    card.banner = Some(eh_server::storage::FileSourceRef { kind: "local".into(), local_path: Some("banners/own.png".into()), ..Default::default() });
    s.state.catalog.upsert(card).await.unwrap();
    // Пост поправили — ресурс разбирается заново
    channel.edit_text(40, "Element 3D — 3D-плагин для After Effects. Версия 2.2.4");
    let run = s.run().await;
    assert!(run.ok && run.analyzed == 1, "{run:?}");
    let card = s.card(&id).await;
    assert_eq!(card.description, "Описание владельца", "ручное описание не заменено");
    assert_eq!(card.package.as_ref().unwrap().version.as_deref(), Some("2.2.3-ручная"), "зафиксированная версия не тронута");
    assert_eq!(card.banner.as_ref().unwrap().local_path.as_deref(), Some("banners/own.png"), "своя обложка не заменена");
    // Полное описание владелец не трогал: автотекст следует за данными (строка версии)
    assert_eq!(card.long_description.clone().unwrap(), auto_long.replace("Element 3D 2.2.3\n", "Element 3D 2.2.3-ручная\n"));
    // А теперь владелец правит и его — больше автоимпорт его не меняет
    let mut edited = card.clone();
    edited.long_description = Some("Полное описание владельца".into());
    s.state.catalog.upsert(edited).await.unwrap();
    channel.edit_text(40, "Element 3D — 3D-плагин для After Effects. Версия 2.2.5");
    assert!(s.run().await.ok);
    assert_eq!(s.card(&id).await.long_description.as_deref(), Some("Полное описание владельца"));
    assert_eq!(card.all_packages().len(), 1, "версия не задвоилась");
}

#[tokio::test]
async fn waits_for_missing_volumes_and_merges_late_parts() {
    let dir = tempfile::tempdir().unwrap();
    let channel = Arc::new(Channel::default());
    channel.post(50, None, "DemoApp 1.0", Some(("DemoApp 1.0.part1.rar", fixture("multi5.part1.rar"))));
    channel.post(51, None, "", Some(("DemoApp 1.0.part2.rar", fixture("multi5.part2.rar"))));
    // Части только что загружены: ждём остальные
    for m in channel.messages.lock().unwrap().iter_mut() {
        m.date = chrono::Utc::now().timestamp();
    }
    let s = stand_with(channel.clone(), dir.path()).await;
    let run = s.run().await;
    assert!(run.ok, "{run:?}");
    let item = s.item(50).await;
    assert_eq!(item.status, status::WAITING, "{item:#?}");
    assert_eq!(item.files.len(), 2, "догруженный том — в том же ресурсе");
    assert!(s.state.catalog.load_catalog().await.unwrap().resources.is_empty(), "без всех томов карточки нет");
    // Догрузили последний том отдельным сообщением
    channel.post(52, None, "", Some(("DemoApp 1.0.part3.rar", fixture("multi5.part3.rar"))));
    let run = s.run().await;
    assert!(run.ok, "{run:?}");
    let item = s.item(50).await;
    assert_eq!(item.status, status::IMPORTED, "{item:#?}");
    assert_eq!(item.files.len(), 3);
    assert_eq!(item.message_ids, vec![50, 51, 52]);
    assert!(item.archive.as_ref().unwrap().complete);
    assert!(s.items().await.iter().all(|i| i.key != format!("{CHAT}/52")), "у тома нет своей карточки");
}

#[tokio::test]
async fn api_failures_damaged_archives_and_retries() {
    let dir = tempfile::tempdir().unwrap();
    let channel = Arc::new(Channel::default());
    let s = stand_with(channel.clone(), dir.path()).await;
    // Канал недоступен: ошибка записана, ничего не потеряно
    *channel.scan_fails.lock().unwrap() = true;
    channel.post(60, None, "Effect Pro 2.0 — плагин", Some(("Effect Pro 2.0.rar", fixture("plugin5.rar"))));
    let run = s.run().await;
    assert!(!run.ok && run.error.as_deref().unwrap().contains("Connection reset"), "{run:?}");
    let st = s.state.autoimport.load().await.unwrap();
    assert!(st.last_error.is_some() && st.items.is_empty() && st.scanned_to == 0);
    *channel.scan_fails.lock().unwrap() = false;

    // Повреждённый архив и оборванный (частично загруженный) файл
    let mut broken = fixture("plugin5.rar");
    broken[20] ^= 0x55;
    channel.post(61, None, "Broken Tool 1.0 — плагин", Some(("Broken Tool 1.0.rar", broken)));
    let mut cut = fixture("plugin.zip");
    cut.truncate(cut.len() - 300);
    channel.post(62, None, "Cut Tool 1.0 — плагин", Some(("Cut Tool 1.0.zip", cut)));
    // Название не определить (только цифры): ошибка с повтором
    channel.post(63, None, "", Some(("12345.exe", b"MZ".to_vec())));
    let run = s.run().await;
    assert!(run.ok, "{run:?}");
    assert_eq!(s.item(60).await.status, status::IMPORTED);
    let broken = s.item(61).await;
    assert!(broken.problems.iter().any(|p| p.contains("контрольная сумма")), "{broken:#?}");
    let cut = s.item(62).await;
    assert!(cut.problems.iter().any(|p| p.contains("ZIP")), "{cut:#?}");
    let card = s.card(cut.card_id.as_deref().unwrap()).await;
    assert!(card.package.as_ref().unwrap().review.iter().any(|r| r.reason.contains("ZIP")), "повреждение видно в карточке");
    let odd = s.item(63).await;
    assert_eq!(odd.status, status::RETRY, "{odd:#?}");
    assert!(odd.error.is_some() && odd.next_retry_at.is_some() && odd.attempts == 1);

    // Ошибка скачивания при разборе: состав не прочитан, это видно, ресурс не потерян
    *channel.open_fails.lock().unwrap() = true;
    channel.post(64, None, "Other Tool 3.0 — плагин", Some(("Other Tool 3.0.rar", fixture("plugin5.rar"))));
    let run = s.run().await;
    assert!(run.ok, "{run:?}");
    let other = s.item(64).await;
    assert!(other.problems.iter().any(|p| p.contains("FILE_REFERENCE_EXPIRED")), "{other:#?}");
    *channel.open_fails.lock().unwrap() = false;

    // Повторный разбор по просьбе владельца — через API
    let owner = s.owner().await;
    let (st, v) = s.call("POST", "/admin/api/autoimport/reanalyze", &owner, Some(json!({ "key": format!("{CHAT}/64") }))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{v}");
    let run = s.run().await;
    assert!(run.ok && run.analyzed >= 1, "{run:?}");
    let other = s.item(64).await;
    assert!(other.archive.as_ref().is_some_and(|a| a.complete), "после повтора состав прочитан: {other:#?}");
    let (st, v) = s.call("GET", "/admin/api/autoimport", &owner, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["channel"], CHAT);
    assert!(v["counts"]["imported"].as_u64().unwrap() >= 4, "{v}");
    assert_eq!(v["counts"]["errors"], 1, "{v}");
    assert!(v["items"].as_array().unwrap().iter().any(|i| i["key"] == format!("{CHAT}/61") && i["problems"].as_array().is_some_and(|p| !p.is_empty())));
    // Без владельца API закрыт
    let (st, _) = s.call("GET", "/admin/api/autoimport", "чужой", None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn full_download_check_records_sha256_and_catches_corruption() {
    let dir = tempfile::tempdir().unwrap();
    let channel = Arc::new(Channel::default());
    channel.post(70, Some(9), "", Some(("DemoApp 2.0.part1.rar", fixture("multi5.part1.rar"))));
    channel.post(71, Some(9), "", Some(("DemoApp 2.0.part2.rar", fixture("multi5.part2.rar"))));
    channel.post(72, Some(9), "DemoApp 2.0", Some(("DemoApp 2.0.part3.rar", fixture("multi5.part3.rar"))));
    channel.post(73, None, "Effect Zip 1.0 — плагин", Some(("Effect Zip 1.0.zip", fixture("plugin.zip"))));
    // Данные испорчены внутри несжатого файла (заголовки целы)
    let mut bad = fixture("multi5.part2.rar");
    let mid = bad.len() / 2;
    bad[mid] ^= 0xFF;
    channel.post(74, Some(10), "", Some(("DemoApp 3.0.part1.rar", fixture("multi5.part1.rar"))));
    channel.post(75, Some(10), "", Some(("DemoApp 3.0.part2.rar", bad)));
    channel.post(76, Some(10), "DemoApp 3.0", Some(("DemoApp 3.0.part3.rar", fixture("multi5.part3.rar"))));
    let s = stand_with(channel.clone(), dir.path()).await;
    assert!(s.run().await.ok);
    eh_server::autoimport::verify_cycle(&s.state).await;

    let good = s.item(70).await;
    let v = good.verify.as_ref().expect("проверка");
    assert!(v.ok, "{v:#?}");
    assert_eq!(v.bytes, good.size(), "скачано целиком");
    assert!(v.crc_checked >= 3, "CRC частей и файла: {v:#?}");
    assert_eq!(v.files.len(), 3);
    let card = s.card(good.card_id.as_deref().unwrap()).await;
    let files = &card.all_packages().iter().find(|p| Some(&p.id) == good.package_id.as_ref()).unwrap().files;
    for f in files {
        let expect = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(channel.data.lock().unwrap().get(&f.document_id).unwrap()));
        assert_eq!(f.sha256.as_deref(), Some(expect.as_str()), "SHA-256 в карточке: {}", f.name);
    }
    let zip = s.item(73).await;
    let v = zip.verify.as_ref().unwrap();
    assert!(v.ok && v.crc_checked >= 3, "ZIP распакован и проверен: {v:#?}");

    let broken = s.item(74).await;
    let v = broken.verify.as_ref().unwrap();
    assert!(!v.ok && v.crc_failed >= 1, "{v:#?}");
    let card = s.card(broken.card_id.as_deref().unwrap()).await;
    assert_eq!(broken.card_id, good.card_id, "DemoApp 2.0 и 3.0 — версии одной карточки");
    let bad_files = &card.all_packages().iter().find(|p| Some(&p.id) == broken.package_id.as_ref()).unwrap().files;
    assert!(bad_files.iter().all(|f| f.sha256.is_none()), "непроверенному SHA-256 не выдаётся");
    // Временных файлов не осталось
    let tmp = dir.path().join("autoimport-tmp");
    assert!(std::fs::read_dir(&tmp).map(|rd| rd.count() == 0).unwrap_or(true));
    // Публичный каталог отдаёт SHA-256 клиенту — после публикации проверенной версии
    let owner = s.owner().await;
    let id = good.card_id.clone().unwrap();
    let mut card = s.card(&id).await;
    for p in card.all_packages_mut() {
        p.pending = false;
    }
    s.state.catalog.upsert(card).await.unwrap();
    let (st, v) = s.call("POST", &format!("/admin/api/resources/{id}/publish"), &owner, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let (_, public) = s.call("GET", &format!("/api/v1/resources/{id}"), &owner, None).await;
    assert!(public["packages"][0]["files"][0]["sha256"].as_str().is_some_and(|h| h.len() == 64), "{public}");
}

#[tokio::test]
async fn disabled_autoimport_buttons_say_so_and_change_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let channel = Arc::new(Channel::default());
    let s = stand_config(channel, dir.path(), false).await;
    let owner = s.owner().await;
    let (st, v) = s.call("GET", "/admin/api/autoimport", &owner, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["enabled"], json!(false), "{v}");
    let (st, v) = s.call("POST", "/admin/api/autoimport/run", &owner, None).await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert!(v.to_string().contains("выключен"), "{v}");
    for path in ["/admin/api/autoimport/reanalyze", "/admin/api/autoimport/verify"] {
        let (st, v) = s.call("POST", path, &owner, Some(json!({ "key": format!("{CHAT}/1") }))).await;
        assert_eq!(st, StatusCode::CONFLICT, "{path}: {v}");
    }
    assert!(s.items().await.is_empty());
}
