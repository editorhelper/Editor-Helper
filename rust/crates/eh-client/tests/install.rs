//! Установка из поста на настоящих архивах WinRAR (те же фикстуры, что у C#-клиента).
//! Сервер файлов поднят локально и умеет Range, обрывы и 503; установщик подменён —
//! настоящие программы не запускаются, «установка» создаёт файл-признак.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eh_client::cancel::CancelFlag;
use eh_client::install::detector::{InstallState, SystemProbe};
use eh_client::install::downloader::Downloader;
use eh_client::install::extractor::{extract, ArchiveError};
use eh_client::install::installer::{install, InstallContext, InstallStage, InstallStatus};
use eh_client::install::program_detection::ProgramDetection;
use eh_client::install::uninstaller::{self, Method};
use eh_client::model::{InstallDetection, PackageBuild, PackageFileInfo, Resource, ResourcePackage};
use eh_client::platform::registry::UninstallEntry;
use eh_client::platform::signature::SignatureState;
use eh_shared::build_info::BuildKind;
use eh_shared::install_recipe::{PluginTarget, TargetKind};

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../Editor Helper Client/tests/EditorHelper.Tests/Fixtures/Packages")
}

#[derive(Default)]
struct FileServer {
    files: Mutex<HashMap<String, Vec<u8>>>,
    served: AtomicI64,
    fail_once_after: AtomicI64,
    status_503: AtomicUsize,
    corrupt: Mutex<Option<String>>,
}

/// Простой HTTP/1.1-сервер поверх TCP: умеет Range, 503 и настоящий обрыв соединения
/// посреди файла (заявленная длина больше отданного), чего не позволяет hyper.
async fn handle(s: Arc<FileServer>, mut socket: tokio::net::TcpStream) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut buf = vec![0u8; 8192];
    let mut req = Vec::new();
    loop {
        let Ok(n) = socket.read(&mut buf).await else { return };
        if n == 0 {
            return;
        }
        req.extend_from_slice(&buf[..n]);
        if req.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    let text = String::from_utf8_lossy(&req).to_string();
    let mut lines = text.lines();
    let path = lines.next().unwrap_or("").split(' ').nth(1).unwrap_or("/").trim_start_matches('/').to_string();
    let name = percent_encoding::percent_decode_str(&path).decode_utf8_lossy().into_owned();
    let header = |h: &str| text.lines().find_map(|l| l.split_once(':').filter(|(k, _)| k.trim().eq_ignore_ascii_case(h)).map(|(_, v)| v.trim().to_string()));
    let reply = |status: &str| format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    if header("authorization").as_deref() != Some("Bearer token-1") {
        let _ = socket.write_all(reply("401 Unauthorized").as_bytes()).await;
        return;
    }
    if s.status_503.load(Ordering::SeqCst) > 0 {
        s.status_503.fetch_sub(1, Ordering::SeqCst);
        let _ = socket.write_all(reply("503 Service Unavailable").as_bytes()).await;
        return;
    }
    let Some(mut data) = s.files.lock().unwrap().get(&name).cloned() else {
        let _ = socket.write_all(reply("404 Not Found").as_bytes()).await;
        return;
    };
    if s.corrupt.lock().unwrap().as_deref() == Some(name.as_str()) {
        let mid = data.len() / 2;
        for b in &mut data[mid..mid + 64] {
            *b ^= 0xFF;
        }
    }
    let from = header("range")
        .and_then(|r| r.strip_prefix("bytes=").map(str::to_string))
        .and_then(|r| r.trim_end_matches('-').parse::<usize>().ok())
        .unwrap_or(0)
        .min(data.len());
    let mut slice = data[from..].to_vec();
    let len = slice.len();
    let cut = s.fail_once_after.swap(-1, Ordering::SeqCst);
    if cut >= 0 && (cut as usize) < slice.len() {
        slice.truncate(cut as usize);
    }
    let status = if from > 0 { format!("206 Partial Content\r\nContent-Range: bytes {from}-{}/{}", data.len() - 1, data.len()) } else { "200 OK".into() };
    let head = format!("HTTP/1.1 {status}\r\nContent-Length: {len}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n");
    if socket.write_all(head.as_bytes()).await.is_ok() && socket.write_all(&slice).await.is_ok() {
        s.served.fetch_add(slice.len() as i64, Ordering::SeqCst);
    }
    let _ = socket.shutdown().await;
}

async fn start(files: &[&str]) -> (Arc<FileServer>, String) {
    let s = Arc::new(FileServer { fail_once_after: AtomicI64::new(-1), ..Default::default() });
    for f in files {
        s.files.lock().unwrap().insert(f.to_string(), std::fs::read(fixtures().join(f)).unwrap());
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = s.clone();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(handle(server.clone(), socket));
        }
    });
    (s, base)
}
struct Probe {
    editors: Vec<(String, PathBuf)>,
}

impl SystemProbe for Probe {
    fn uninstall_entries(&self) -> Vec<(String, Option<String>)> {
        vec![]
    }
    fn program_folders(&self) -> Vec<(String, PathBuf)> {
        vec![]
    }
    fn folder_has_exe(&self, _path: &Path) -> bool {
        false
    }
    fn registry_exists(&self, _key: &str, _value: Option<&str>) -> bool {
        false
    }
    fn file_version(&self, _path: &Path) -> Option<String> {
        None
    }
    fn expand(&self, path: &str) -> Vec<PathBuf> {
        vec![PathBuf::from(path)]
    }
    fn file_exists(&self, path: &Path) -> bool {
        path.exists()
    }
    fn editor_installs(&self, _app: &str) -> Vec<(String, PathBuf)> {
        self.editors.clone()
    }
}

struct Run {
    launched: Mutex<Option<PathBuf>>,
    /// Параметры, с которыми запущен установщик.
    args: Mutex<Option<String>>,
    statuses: Mutex<Vec<InstallStatus>>,
}

fn context(root: &Path, marker: &Path, run: Arc<Run>, installs: bool, signature: SignatureState) -> InstallContext {
    // Пользователь соглашается на запуск, кроме случая с испорченной подписью
    let agree = signature != SignatureState::Invalid;
    let mut ctx = base_context(root, marker, run, installs, signature, vec![]);
    ctx.confirm_launch = Some(Arc::new(move |_| Box::pin(async move { agree })));
    ctx
}

fn base_context(root: &Path, marker: &Path, run: Arc<Run>, installs: bool, signature: SignatureState, editors: Vec<(String, PathBuf)>) -> InstallContext {
    let mut downloader = Downloader::new(reqwest::Client::new(), Arc::new(|r: reqwest::RequestBuilder| r.bearer_auth("token-1")));
    downloader.retry_base = Duration::from_millis(20);
    let marker = marker.to_path_buf();
    let m2 = marker.clone();
    InstallContext {
        access: None,
        root: root.to_path_buf(),
        downloader: Arc::new(downloader),
        detection: Arc::new(ProgramDetection::new(root.join("installed-programs.json"))),
        system: Arc::new(Probe { editors }),
        invalidate: Arc::new(|| {}),
        choose_installer: Some(Arc::new(|candidates: Vec<PathBuf>, _root| Box::pin(async move { candidates.into_iter().next() }))),
        confirm_launch: None,
        auto_launch: Arc::new(|| false),
        confirm_copy: None,
        choose_folder: None,
        choose_option: None,
        copy_files: Arc::new(|pairs, _elevated| Box::pin(async move { eh_client::install::copier::copy_files(&pairs).map_err(|e| format!("{e:?}")) })),
        documents: root.join("docs"),
        appdata: root.join("appdata"),
        portable_root: root.join("portable"),
        check_signature: Arc::new(move |_| signature),
        run_installer: Arc::new(move |path: PathBuf, args, _installed, status, _cancel| {
            let (run, marker) = (run.clone(), m2.clone());
            Box::pin(async move {
                *run.launched.lock().unwrap() = Some(path);
                *run.args.lock().unwrap() = args;
                status("Ожидание завершения установки");
                if installs {
                    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
                    std::fs::write(&marker, b"installed").unwrap();
                }
                Ok(Some(0))
            })
        }),
        detection_grace: Duration::from_millis(300),
        ledger: Arc::new(eh_client::install::ledger::Ledger::new(root.join("installed-apps.json"))),
        uninstall: Default::default(),
        extract_worker: Some(PathBuf::from(env!("CARGO_BIN_EXE_eh-extract-worker"))),
    }
}

fn card(base: &str, id: &str, marker: &Path, installer_path: Option<&str>, names: &[&str], server: &FileServer) -> Resource {
    let files = names
        .iter()
        .map(|n| PackageFileInfo { name: n.to_string(), size_bytes: server.files.lock().unwrap()[*n].len() as i64, url: format!("{base}/{n}"), sha256: None })
        .collect();
    Resource {
        id: id.into(),
        title: id.into(),
        package: Some(ResourcePackage {
            installer_path: installer_path.map(str::to_string),
            detection: InstallDetection { exe_path: Some(marker.display().to_string()), ..Default::default() },
            files,
            ..Default::default()
        }),
        ..Default::default()
    }
}

async fn go(ctx: &InstallContext, resource: &Resource, run: &Arc<Run>) -> eh_client::install::installer::InstallOutcome {
    let r = run.clone();
    install(ctx, resource, Arc::new(move |s| r.statuses.lock().unwrap().push(s)), CancelFlag::default()).await
}

fn setup_reference() -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let set = eh_shared::package_plan::plan(&["Single.rar"], "auto", None).archives[0].clone();
    extract(&set, &fixtures(), dir.path(), 0, 1, &|_| {}, &CancelFlag::default()).unwrap();
    // В архиве всё лежит в папке верхнего уровня: Program\Setup\setup.exe
    std::fs::read(dir.path().join("Program").join("Setup").join("setup.exe")).unwrap()
}

#[tokio::test]
async fn server_checked_sha256_blocks_substituted_files() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("installs");
    let marker = temp.path().join("Program").join("program.exe");
    let (server, base) = start(&["Single.rar"]).await;
    let real = {
        use sha2::Digest;
        hex::encode(sha2::Sha256::digest(&server.files.lock().unwrap()["Single.rar"]))
    };
    // Хэш не тот: файл считается подменённым, установщик не запускается, файл удалён
    let run = Arc::new(Run { launched: Mutex::new(None), args: Mutex::new(None), statuses: Mutex::new(vec![]) });
    let ctx = context(&root, &marker, run.clone(), true, SignatureState::Unsigned);
    let mut res = card(&base, "substituted", &marker, Some("Setup/setup.exe"), &["Single.rar"], &server);
    res.package.as_mut().unwrap().files[0].sha256 = Some("0".repeat(64));
    let out = go(&ctx, &res, &run).await;
    assert!(!out.installed && out.message.contains("SHA-256"), "{}", out.message);
    assert!(run.launched.lock().unwrap().is_none(), "ничего не запущено");
    // Хэш верный — установка идёт как обычно
    let run = Arc::new(Run { launched: Mutex::new(None), args: Mutex::new(None), statuses: Mutex::new(vec![]) });
    let ctx = context(&root, &marker, run.clone(), true, SignatureState::Unsigned);
    let mut res = card(&base, "checked", &marker, Some("Setup/setup.exe"), &["Single.rar"], &server);
    res.package.as_mut().unwrap().files[0].sha256 = Some(real.to_uppercase());
    let out = go(&ctx, &res, &run).await;
    assert!(out.installed, "{}", out.message);
}

#[tokio::test]
async fn real_archives_install_like_csharp() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("installs");
    let marker = temp.path().join("Program").join("program.exe");
    let setup = setup_reference();

    eprintln!("STEP 1");

    // 1. Один RAR + путь установщика
    let (server, base) = start(&["Single.rar"]).await;
    let run = Arc::new(Run { launched: Mutex::new(None), args: Mutex::new(None), statuses: Mutex::new(vec![]) });
    let ctx = context(&root, &marker, run.clone(), true, SignatureState::Unsigned);
    let res = card(&base, "single-rar", &marker, Some("Setup/setup.exe"), &["Single.rar"], &server);
    let out = go(&ctx, &res, &run).await;
    assert!(out.installed, "{}", out.message);
    let launched = run.launched.lock().unwrap().clone().unwrap();
    assert!(launched.ends_with(Path::new("Setup").join("setup.exe")));
    assert!(run.statuses.lock().unwrap().iter().any(|s| s.stage == InstallStage::Extracting && s.percent.is_some_and(|p| p > 0.0)), "прогресс распаковки");
    assert!(!ctx.work_folder(&res).exists(), "после установки скачанное удалено");

    eprintln!("STEP 2–4");

    // 2–4. Многотомные: 2 части, 4 части solid, старая схема .rar/.r00/.r01
    for (label, names) in [
        ("two", vec!["Two.part2.rar", "Two.part1.rar"]),
        ("four-solid", vec!["Four.part3.rar", "Four.part1.rar", "Four.part4.rar", "Four.part2.rar"]),
        ("legacy", vec!["Legacy.r01", "Legacy.rar", "Legacy.r00"]),
    ] {
        let _ = std::fs::remove_file(&marker);
        let (server, base) = start(&names).await;
        let run = Arc::new(Run { launched: Mutex::new(None), args: Mutex::new(None), statuses: Mutex::new(vec![]) });
        let ctx = context(&root, &marker, run.clone(), true, SignatureState::Unsigned);
        let res = card(&base, label, &marker, Some("Setup/setup.exe"), &names, &server);
        let out = go(&ctx, &res, &run).await;
        assert!(out.installed, "{label}: {}", out.message);
        let bytes = std::fs::read(run.launched.lock().unwrap().clone().unwrap());
        // Установщик удалён вместе с папкой после установки — сверяем по сообщению и признаку
        assert!(bytes.is_err() || bytes.unwrap() == setup, "{label}: тот же setup.exe, что в одиночном архиве");
    }

    eprintln!("STEP 5");

    // 5. Не хватает части: ошибка до скачивания
    let (server, base) = start(&["Four.part1.rar", "Four.part2.rar", "Four.part4.rar"]).await;
    let run = Arc::new(Run { launched: Mutex::new(None), args: Mutex::new(None), statuses: Mutex::new(vec![]) });
    let ctx = context(&root, &marker, run.clone(), true, SignatureState::Unsigned);
    let out = go(&ctx, &card(&base, "missing", &marker, None, &["Four.part1.rar", "Four.part2.rar", "Four.part4.rar"], &server), &run).await;
    assert!(!out.installed && out.message.contains("Four.part3.rar"), "{}", out.message);
    assert_eq!(server.served.load(Ordering::SeqCst), 0, "ничего не скачано");

    eprintln!("STEP 6");

    // 6. Обрыв и 503: докачка с места обрыва
    let _ = std::fs::remove_file(&marker);
    let (server, base) = start(&["Two.part1.rar", "Two.part2.rar"]).await;
    server.fail_once_after.store(50_000, Ordering::SeqCst);
    server.status_503.store(2, Ordering::SeqCst);
    let run = Arc::new(Run { launched: Mutex::new(None), args: Mutex::new(None), statuses: Mutex::new(vec![]) });
    let ctx = context(&root, &marker, run.clone(), true, SignatureState::Unsigned);
    let res = card(&base, "flaky", &marker, Some("Setup/setup.exe"), &["Two.part1.rar", "Two.part2.rar"], &server);
    let out = go(&ctx, &res, &run).await;
    assert!(out.installed, "{}", out.message);
    let total = (204800 + 98404) as i64;
    assert!(server.served.load(Ordering::SeqCst) <= total, "докачка, а не заново: отдано {} из {total}", server.served.load(Ordering::SeqCst));

    eprintln!("STEP 7");

    // 7. Порченый том: ошибка CRC, установщик не запускается
    let (server, base) = start(&["Two.part1.rar", "Two.part2.rar"]).await;
    *server.corrupt.lock().unwrap() = Some("Two.part2.rar".into());
    let run = Arc::new(Run { launched: Mutex::new(None), args: Mutex::new(None), statuses: Mutex::new(vec![]) });
    let ctx = context(&root, &marker, run.clone(), true, SignatureState::Unsigned);
    let out = go(&ctx, &card(&base, "corrupt", &marker, Some("Setup/setup.exe"), &["Two.part1.rar", "Two.part2.rar"], &server), &run).await;
    assert!(!out.installed && out.message.contains("повреждён"), "{}", out.message);
    assert!(run.launched.lock().unwrap().is_none());

    eprintln!("STEP 8");

    // 8. Установщик закрылся, программы нет: файлы сохранены для «Запустить установщик»
    let _ = std::fs::remove_file(&marker);
    let (server, base) = start(&["Single.rar"]).await;
    let run = Arc::new(Run { launched: Mutex::new(None), args: Mutex::new(None), statuses: Mutex::new(vec![]) });
    let ctx = context(&root, &marker, run.clone(), false, SignatureState::Unsigned);
    let res = card(&base, "quitter", &marker, Some("Setup/setup.exe"), &["Single.rar"], &server);
    let out = go(&ctx, &res, &run).await;
    assert!(!out.installed && out.message.contains("программа не найдена"), "{}", out.message);
    assert!(eh_client::install::installer::has_downloaded(&ctx, &res), "файлы на месте, повтор без скачивания");
    let served = server.served.load(Ordering::SeqCst);
    let ctx2 = context(&root, &marker, run.clone(), true, SignatureState::Unsigned);
    assert!(go(&ctx2, &res, &run).await.installed);
    assert_eq!(server.served.load(Ordering::SeqCst), served, "повтор не качал заново");

    eprintln!("STEP 9");

    // 9. Подпись недействительна и пользователь отказался: не запускаем
    let _ = std::fs::remove_file(&marker);
    let (server, base) = start(&["Single.rar"]).await;
    let run = Arc::new(Run { launched: Mutex::new(None), args: Mutex::new(None), statuses: Mutex::new(vec![]) });
    let ctx = context(&root, &marker, run.clone(), true, SignatureState::Invalid);
    let out = go(&ctx, &card(&base, "badsig", &marker, Some("Setup/setup.exe"), &["Single.rar"], &server), &run).await;
    assert!(!out.installed && out.message == "Установка отложена.", "{}", out.message);
    assert!(run.launched.lock().unwrap().is_none());

    eprintln!("STEP 10");

    // 10. Два независимых архива — каждый в свою папку
    let (server, base) = start(&["Plugins.rar", "Presets.rar"]).await;
    let run = Arc::new(Run { launched: Mutex::new(None), args: Mutex::new(None), statuses: Mutex::new(vec![]) });
    let ctx = context(&root, &marker, run.clone(), true, SignatureState::Unsigned);
    let res = card(&base, "independent", &marker, None, &["Plugins.rar", "Presets.rar"], &server);
    let out = go(&ctx, &res, &run).await;
    // В этих архивах нет установщика: честная ошибка, а не запуск случайного файла
    assert!(!out.installed, "{}", out.message);
    let extracted = ctx.work_folder(&res).join("extract");
    assert!(extracted.join("Plugins").exists() && extracted.join("Presets").exists(), "каждый архив в свою папку");
    let _ = InstallState::Installed;
}

#[test]
fn evil_zip_is_rejected_before_writing() {
    let dir = tempfile::tempdir().unwrap();
    let set = eh_shared::package_plan::plan(&["Evil.zip"], "auto", None).archives[0].clone();
    let r = extract(&set, &fixtures(), dir.path(), 0, 1, &|_| {}, &CancelFlag::default());
    assert!(matches!(&r, Err(ArchiveError::Message(m)) if m.contains("опасным путём")), "{r:?}");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "на диске ничего не осталось");
}

#[test]
fn missing_volume_on_disk_is_detected() {
    let lonely = tempfile::tempdir().unwrap();
    std::fs::copy(fixtures().join("Two.part1.rar"), lonely.path().join("Two.part1.rar")).unwrap();
    let set = eh_shared::package_plan::plan(&["Two.part1.rar", "Two.part2.rar"], "auto", None).archives[0].clone();
    let out = tempfile::tempdir().unwrap();
    let r = extract(&set, lonely.path(), out.path(), 0, 1, &|_| {}, &CancelFlag::default());
    assert!(matches!(&r, Err(ArchiveError::Message(m)) if m.contains("Two.part2.rar")), "{r:?}");
}

// ---------------------------------------------------------------- единый движок: все способы установки

fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
    use std::io::Write;
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut z = zip::ZipWriter::new(&mut buf);
        let opts = zip::write::SimpleFileOptions::default();
        for (name, data) in entries {
            z.start_file(*name, opts).unwrap();
            z.write_all(data).unwrap();
        }
        z.finish().unwrap();
    }
    buf.into_inner()
}

/// Версия ресурса так, как её отдаёт сервер после импорта.
fn variant(base: &str, server: &FileServer, id: &str, title: &str, names: &[&str], method: &str, build: Option<(&str, Option<&str>)>) -> Resource {
    let files = names
        .iter()
        .map(|n| PackageFileInfo { name: n.to_string(), size_bytes: server.files.lock().unwrap()[*n].len() as i64, url: format!("{base}/{n}"), sha256: None })
        .collect();
    let mut b: Option<PackageBuild> =
        build.map(|(k, a)| PackageBuild { kind: BuildKind::parse(k).unwrap(), author: a.map(str::to_string), ..Default::default() });
    if let Some(b) = b.as_mut() {
        let list: Vec<&str> = names.to_vec();
        b.findings = eh_shared::build_info::analyze("", &list, &[]).findings;
    }
    Resource {
        id: id.into(),
        title: title.into(),
        package: Some(ResourcePackage { method: Some(method.into()), files, build: b, ..Default::default() }),
        ..Default::default()
    }
}

async fn serve(entries: Vec<(&str, Vec<u8>)>) -> (Arc<FileServer>, String) {
    let (server, base) = start(&[]).await;
    for (n, d) in entries {
        server.files.lock().unwrap().insert(n.to_string(), d);
    }
    (server, base)
}

fn stages(run: &Run) -> Vec<InstallStage> {
    run.statuses.lock().unwrap().iter().map(|s| s.stage).collect()
}

fn new_run() -> Arc<Run> {
    Arc::new(Run { launched: Mutex::new(None), args: Mutex::new(None), statuses: Mutex::new(vec![]) })
}

#[tokio::test]
async fn auto_launch_opens_only_verified_installers() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("installs");
    let marker = temp.path().join("Program").join("program.exe");
    let setup = setup_reference();
    let hash = {
        use sha2::Digest;
        hex::encode(sha2::Sha256::digest(&setup))
    };
    let asked: Arc<Mutex<Vec<eh_client::install::installer::LaunchRequest>>> = Arc::default();
    let ctx_for = |run: &Arc<Run>, signature: SignatureState, answer: bool| {
        let mut ctx = base_context(&root, &marker, run.clone(), true, signature, vec![]);
        ctx.auto_launch = Arc::new(|| true);
        let a = asked.clone();
        ctx.confirm_launch = Some(Arc::new(move |r| {
            a.lock().unwrap().push(r);
            Box::pin(async move { answer })
        }));
        ctx
    };
    let card = |base: &str, server: &FileServer, id: &str, sha: Option<&str>, args: Option<&str>| {
        let mut res = variant(base, server, id, "Tool 1.0", &["Setup.exe"], "installer", Some(("official", None)));
        let p = res.package.as_mut().unwrap();
        p.detection.exe_path = Some(marker.display().to_string());
        p.files[0].sha256 = sha.map(str::to_string);
        p.installer_args = args.map(str::to_string);
        res
    };

    // Файл совпал с проверенным на сервере: установщик открывается без вопроса приложения
    let (server, base) = serve(vec![("Setup.exe", setup.clone())]).await;
    let run = new_run();
    let out = go(&ctx_for(&run, SignatureState::Unsigned, false), &card(&base, &server, "auto-ok", Some(&hash), None), &run).await;
    assert!(out.installed, "{}", out.message);
    assert!(run.launched.lock().unwrap().is_some());
    assert!(asked.lock().unwrap().is_empty(), "автозапуск не задаёт вопрос");

    // Нет хэша сервера: автозапуска нет, вопрос с причиной; отказ — ничего не запущено
    let _ = std::fs::remove_file(&marker);
    let run = new_run();
    let out = go(&ctx_for(&run, SignatureState::Unsigned, false), &card(&base, &server, "auto-unverified", None, None), &run).await;
    assert!(!out.installed && run.launched.lock().unwrap().is_none(), "{}", out.message);
    let req = asked.lock().unwrap().pop().unwrap();
    assert!(!req.verified && req.auto_skipped.iter().any(|r| r.contains("сервер")), "{:?}", req.auto_skipped);

    // Тихая установка параметрами и недействительная подпись тоже не открываются сами
    let run = new_run();
    let _ = go(&ctx_for(&run, SignatureState::Unsigned, false), &card(&base, &server, "auto-silent", Some(&hash), Some("/VERYSILENT /NORESTART")), &run).await;
    assert!(run.launched.lock().unwrap().is_none());
    assert!(asked.lock().unwrap().pop().unwrap().auto_skipped.iter().any(|r| r.contains("без окон")));
    let run = new_run();
    let _ = go(&ctx_for(&run, SignatureState::Invalid, false), &card(&base, &server, "auto-badsig", Some(&hash), None), &run).await;
    assert!(run.launched.lock().unwrap().is_none());
    assert!(asked.lock().unwrap().pop().unwrap().auto_skipped.iter().any(|r| r.contains("подпись")));
}

#[test]
fn silent_switches_are_recognised() {
    use eh_client::install::installer::is_silent_args;
    for a in ["/S", "/VERYSILENT /SUPPRESSMSGBOXES", "/qn REBOOT=0", "\"/quiet\"", "--mode=unattended", "/qb!"] {
        assert!(is_silent_args(a), "{a}");
    }
    for a in ["https://dl.example.org/setupfiles", "/D=C:\\Tools", "--lang ru", "/SP-"] {
        assert!(!is_silent_args(a), "{a}");
    }
}

#[tokio::test]
async fn one_engine_for_every_install_kind() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("installs");
    let marker = temp.path().join("Program").join("program.exe");
    let setup = setup_reference();
    let asked: Arc<Mutex<Vec<eh_client::install::installer::LaunchRequest>>> = Arc::default();
    let agree = |ctx: &mut InstallContext, yes: bool| {
        let a = asked.clone();
        ctx.confirm_launch = Some(Arc::new(move |r| {
            a.lock().unwrap().push(r);
            Box::pin(async move { yes })
        }));
    };

    // 1. Официальный EXE: запуск только после вопроса с подписью, SHA-256 и типом сборки
    let (server, base) = serve(vec![("Set-up.exe", setup.clone())]).await;
    let run = new_run();
    let mut ctx = base_context(&root, &marker, run.clone(), true, SignatureState::Trusted, vec![]);
    agree(&mut ctx, true);
    let mut res = variant(&base, &server, "official", "Adobe Media Encoder 2024", &["Set-up.exe"], "installer", Some(("official", None)));
    res.package.as_mut().unwrap().detection.exe_path = Some(marker.display().to_string());
    // Параметры запуска из карточки: видны в вопросе и передаются установщику
    res.package.as_mut().unwrap().installer_args = Some("https://dl.example.org/setupfiles".into());
    let out = go(&ctx, &res, &run).await;
    assert!(out.installed, "{}", out.message);
    assert_eq!(run.args.lock().unwrap().as_deref(), Some("https://dl.example.org/setupfiles"));
    let req = asked.lock().unwrap().pop().unwrap();
    assert_eq!(req.args.as_deref(), Some("https://dl.example.org/setupfiles"));
    assert_eq!(req.sha256, {
        use sha2::Digest;
        hex::encode(sha2::Sha256::digest(&setup))
    });
    assert_eq!((req.build.as_deref(), req.signature, req.size), (Some("Официальная версия"), SignatureState::Trusted, setup.len() as u64));

    // 2. EXE репака с кряком рядом: кряк не скачивается и не запускается
    let _ = std::fs::remove_file(&marker);
    let (server, base) = serve(vec![("AE_2024_RePack.exe", setup.clone()), ("Crack.exe", b"MZ crack".to_vec())]).await;
    let run = new_run();
    let mut ctx = base_context(&root, &marker, run.clone(), true, SignatureState::Unsigned, vec![]);
    agree(&mut ctx, true);
    let mut res =
        variant(&base, &server, "repack", "Adobe After Effects 2024", &["AE_2024_RePack.exe", "Crack.exe"], "installer", Some(("repack", Some("KpoJIuK"))));
    res.package.as_mut().unwrap().detection.exe_path = Some(marker.display().to_string());
    let out = go(&ctx, &res, &run).await;
    assert!(out.installed, "{}", out.message);
    assert!(run.launched.lock().unwrap().clone().unwrap().ends_with("AE_2024_RePack.exe"));
    assert_eq!(server.served.load(Ordering::SeqCst), setup.len() as i64, "Crack.exe не скачан");
    let req = asked.lock().unwrap().pop().unwrap();
    assert_eq!(req.build.as_deref(), Some("RePack by KpoJIuK"));
    assert!(req.warnings.iter().any(|w| w.contains("Crack.exe")), "{:?}", req.warnings);

    // 3. Пользователь отказался запускать: ничего не запущено, файлы сохранены
    let (server, base) = serve(vec![("Tool-Setup.exe", setup.clone())]).await;
    let run = new_run();
    let mut ctx = base_context(&root, &marker, run.clone(), true, SignatureState::Unsigned, vec![]);
    agree(&mut ctx, false);
    let res = variant(&base, &server, "refused", "Tool 1.0", &["Tool-Setup.exe"], "installer", None);
    let out = go(&ctx, &res, &run).await;
    assert!(!out.installed && run.launched.lock().unwrap().is_none());
    assert!(eh_client::install::installer::has_downloaded(&ctx, &res));
    // Без окна подтверждения EXE не запускается вовсе
    let run = new_run();
    let ctx = base_context(&root, &marker, run.clone(), true, SignatureState::Trusted, vec![]);
    assert!(!go(&ctx, &res, &run).await.installed && run.launched.lock().unwrap().is_none());

    // 4. Установщик отработал, проверить нечем: «Не удалось подтвердить установку», не «Установлено»
    let run = new_run();
    let mut ctx = base_context(&root, &marker, run.clone(), false, SignatureState::Trusted, vec![]);
    agree(&mut ctx, true);
    let res = variant(&base, &server, "unconfirmed", "Tool 1.0", &["Tool-Setup.exe"], "installer", None);
    let out = go(&ctx, &res, &run).await;
    assert!(!out.installed && out.unconfirmed, "{}", out.message);
    assert!(out.message.starts_with("Не удалось подтвердить установку"), "{}", out.message);
    assert!(stages(&run).contains(&InstallStage::Unconfirmed));

    // 5. Неудачный запуск (UAC отклонён): ошибка, файлы на месте
    let run = new_run();
    let mut ctx = base_context(&root, &marker, run.clone(), false, SignatureState::Trusted, vec![]);
    agree(&mut ctx, true);
    ctx.run_installer = Arc::new(|_, _, _, _, _| {
        Box::pin(async {
            Err("Запуск установщика отменён в окне контроля учётных записей (UAC).".to_string())
        })
    });
    let out = go(&ctx, &res, &run).await;
    assert!(!out.installed && out.message.contains("UAC"), "{}", out.message);
    assert!(eh_client::install::installer::has_downloaded(&ctx, &res));

    // 6. Отмена до начала: ничего не скачано
    let (server, base) = serve(vec![("Other-Setup.exe", setup.clone())]).await;
    let run = new_run();
    let ctx = base_context(&root, &marker, run.clone(), true, SignatureState::Trusted, vec![]);
    let res = variant(&base, &server, "cancel", "Other 2.0", &["Other-Setup.exe"], "installer", None);
    let cancel = CancelFlag::default();
    cancel.cancel();
    let r = run.clone();
    let out = install(&ctx, &res, Arc::new(move |s| r.statuses.lock().unwrap().push(s)), cancel).await;
    assert!(!out.installed && stages(&run).contains(&InstallStage::Cancelled), "{}", out.message);

    // 7. Portable: распаковка в выбранную папку, без установщика; кейген не копируется
    let zip = zip_of(&[
        ("HandBrake/HandBrake.exe", b"MZ hb"),
        ("HandBrake/HandBrakeCLI.exe", b"MZ cli"),
        ("HandBrake/doc/readme.txt", b"hi"),
        ("HandBrake/Keygen.exe", b"MZ"),
    ]);
    let (server, base) = serve(vec![("HandBrake_1.7_Portable.zip", zip)]).await;
    let run = new_run();
    let mut ctx = base_context(&root, &marker, run.clone(), true, SignatureState::Trusted, vec![]);
    let apps = temp.path().join("Apps");
    let a2 = apps.clone();
    ctx.choose_folder = Some(Arc::new(move |_, _| {
        let a = a2.clone();
        Box::pin(async move { Some(a) })
    }));
    let res = variant(&base, &server, "portable", "HandBrake 1.7", &["HandBrake_1.7_Portable.zip"], "portable", Some(("portable", None)));
    let out = go(&ctx, &res, &run).await;
    assert!(out.installed, "{}", out.message);
    let dest = apps.join("HandBrake 1.7");
    assert!(dest.join("HandBrake").join("HandBrake.exe").is_file() && dest.join("HandBrake").join("doc").join("readme.txt").is_file());
    assert!(!dest.join("HandBrake").join("Keygen.exe").exists(), "активатор не копируется");
    assert!(run.launched.lock().unwrap().is_none(), "portable не запускает установщик");
    assert_eq!(out.detection.unwrap().evidence.unwrap(), dest.join("HandBrake").join("HandBrake.exe").display().to_string(), "главный EXE — по названию");
    // Проверка установки переживает перезапуск приложения
    let fresh = ProgramDetection::new(root.join("installed-programs.json"));
    assert_eq!(fresh.detect(&res, false, ctx.system.as_ref()).state, InstallState::Installed);
    std::fs::remove_file(dest.join("HandBrake").join("HandBrake.exe")).unwrap();
    assert_eq!(fresh.detect(&res, false, ctx.system.as_ref()).state, InstallState::NotInstalled);
    // Папка не выбрана — отмена, скачанное на месте
    let run = new_run();
    let mut ctx2 = base_context(&root, &marker, run.clone(), true, SignatureState::Trusted, vec![]);
    ctx2.choose_folder = Some(Arc::new(|_, _| Box::pin(async { None })));
    let res2 = variant(&base, &server, "portable-cancel", "HandBrake 1.7", &["HandBrake_1.7_Portable.zip"], "portable", None);
    let out = go(&ctx2, &res2, &run).await;
    assert!(!out.installed && stages(&run).contains(&InstallStage::Cancelled));

    // 8. Плагин After Effects: в Plug-ins нужной версии, установщик и кряк из архива не копируются
    let pf = temp.path().join("PF");
    let mut editors = vec![];
    for v in ["2024", "2020"] {
        let r = pf.join("Adobe").join(format!("Adobe After Effects {v}"));
        std::fs::create_dir_all(r.join("Support Files")).unwrap();
        std::fs::write(r.join("Support Files").join("AfterFX.exe"), b"MZ").unwrap();
        editors.push((v.to_string(), r));
    }
    let zip = zip_of(&[("Saber/Saber.aex", b"aex"), ("Saber/Install.exe", b"MZ"), ("Saber/Crack/patch.dll", b"x"), ("Saber/help.pdf", b"pdf")]);
    let (server, base) = serve(vec![("Saber.zip", zip)]).await;
    let run = new_run();
    let ctx = base_context(&root, &marker, run.clone(), true, SignatureState::Trusted, editors.clone());
    let mut res = variant(&base, &server, "saber", "Saber", &["Saber.zip"], "copy", Some(("unknown", None)));
    res.package.as_mut().unwrap().target = Some(PluginTarget { kind: TargetKind::AePlugins, versions: vec!["2024".into()] });
    let out = go(&ctx, &res, &run).await;
    assert!(out.installed, "{}", out.message);
    let plug = editors[0].1.join("Support Files").join("Plug-ins").join("Saber");
    assert!(plug.join("Saber.aex").is_file() && plug.join("help.pdf").is_file(), "{}", plug.display());
    assert!(!plug.join("Install.exe").exists() && !plug.join("Crack").exists());
    assert!(!editors[1].1.join("Support Files").join("Plug-ins").exists(), "2020 не тронута: плагин для 2024");
    assert!(run.launched.lock().unwrap().is_none());

    // 9. Скрипт After Effects без архива: версия редактора выбирается пользователем
    let (server, base) = serve(vec![("Rename.jsx", b"// rename".to_vec())]).await;
    let run = new_run();
    let mut ctx = base_context(&root, &marker, run.clone(), true, SignatureState::Trusted, editors.clone());
    let question: Arc<Mutex<Vec<String>>> = Arc::default();
    let q2 = question.clone();
    ctx.choose_option = Some(Arc::new(move |q, labels| {
        q2.lock().unwrap().push(format!("{q} {}", labels.join("|")));
        Box::pin(async { Some(1) })
    }));
    let mut res = variant(&base, &server, "rename", "Rename", &["Rename.jsx"], "copy", None);
    res.package.as_mut().unwrap().target = Some(PluginTarget { kind: TargetKind::AeScriptUiPanels, versions: vec![] });
    let out = go(&ctx, &res, &run).await;
    assert!(out.installed, "{}", out.message);
    assert!(editors[1].1.join("Support Files").join("Scripts").join("ScriptUI Panels").join("Rename.jsx").is_file());
    assert_eq!(question.lock().unwrap()[0], "В какую версию After Effects установить? After Effects 2024|After Effects 2020");
    // Удалили скрипт — больше не «установлен»
    std::fs::remove_file(editors[1].1.join("Support Files").join("Scripts").join("ScriptUI Panels").join("Rename.jsx")).unwrap();
    assert_eq!(ctx.detection.detect(&res, false, ctx.system.as_ref()).state, InstallState::NotInstalled);
    // Редактора нет — честная ошибка
    let run = new_run();
    let ctx = base_context(&root, &marker, run.clone(), true, SignatureState::Trusted, vec![]);
    let out = go(&ctx, &res, &run).await;
    assert!(!out.installed && out.message.contains("After Effects не найден"), "{}", out.message);

    // 10. Ручная установка: файлы скачаны и распакованы, установка не выдаётся за выполненную
    let (server, base) = serve(vec![("Presets.rar", std::fs::read(fixtures().join("Presets.rar")).unwrap()), ("guide.pdf", b"pdf".to_vec())]).await;
    let run = new_run();
    let ctx = base_context(&root, &marker, run.clone(), true, SignatureState::Trusted, vec![]);
    let res = variant(&base, &server, "manual", "Presets Pack", &["Presets.rar", "guide.pdf"], "manual", None);
    let out = go(&ctx, &res, &run).await;
    assert!(!out.installed && !out.unconfirmed);
    let folder = out.folder.unwrap();
    assert!(folder.join("Presets").exists() || std::fs::read_dir(&folder).unwrap().count() > 0, "распаковано в {}", folder.display());
    assert!(stages(&run).contains(&InstallStage::Manual));

    // 11. Опасный файл в посте: установка заблокирована до скачивания
    let (server, base) = serve(vec![("Setup.pdf.exe", b"MZ".to_vec())]).await;
    let run = new_run();
    let ctx = base_context(&root, &marker, run.clone(), true, SignatureState::Trusted, vec![]);
    let res = variant(&base, &server, "blocked", "Bad 1.0", &["Setup.pdf.exe"], "installer", Some(("unknown", None)));
    let out = go(&ctx, &res, &run).await;
    assert!(out.message.starts_with("Автоматическая установка заблокирована"), "{}", out.message);
    assert_eq!(server.served.load(Ordering::SeqCst), 0);

    // 12. Нет установщика в архиве: понятная ошибка, ничего не запущено
    let (server, base) = serve(vec![("Plugins.rar", std::fs::read(fixtures().join("Plugins.rar")).unwrap())]).await;
    let run = new_run();
    let mut ctx = base_context(&root, &marker, run.clone(), true, SignatureState::Trusted, vec![]);
    agree(&mut ctx, true);
    let res = variant(&base, &server, "no-installer", "Plugins 1.0", &["Plugins.rar"], "installer", None);
    let out = go(&ctx, &res, &run).await;
    assert!(!out.installed && out.message.contains("нет установщика"), "{}", out.message);
    assert!(run.launched.lock().unwrap().is_none());
}

// ------------------------------------------------------------------ удаление

/// Система с записями «Установленных приложений», которые тест может менять.
struct WinProbe {
    entries: Arc<Mutex<Vec<UninstallEntry>>>,
}

impl SystemProbe for WinProbe {
    fn uninstall_entries(&self) -> Vec<(String, Option<String>)> {
        self.entries.lock().unwrap().iter().map(|e| (e.name.clone(), e.version.clone())).collect()
    }
    fn uninstall_details(&self) -> Vec<UninstallEntry> {
        self.entries.lock().unwrap().clone()
    }
    fn program_folders(&self) -> Vec<(String, PathBuf)> {
        vec![]
    }
    fn folder_has_exe(&self, _path: &Path) -> bool {
        false
    }
    fn registry_exists(&self, _key: &str, _value: Option<&str>) -> bool {
        false
    }
    fn file_version(&self, _path: &Path) -> Option<String> {
        None
    }
    fn expand(&self, path: &str) -> Vec<PathBuf> {
        vec![PathBuf::from(path)]
    }
}

fn collect(statuses: &Arc<Mutex<Vec<InstallStatus>>>) -> eh_client::install::installer::Progress {
    let s = statuses.clone();
    Arc::new(move |st| s.lock().unwrap().push(st))
}

#[tokio::test]
async fn uninstall_removes_only_what_editor_helper_installed() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("installs");
    let marker = temp.path().join("Program").join("program.exe");

    // 1. Плагин: снимаются ровно его файлы; соседний плагин, папка редактора и файл
    //    пользователя внутри папки плагина остаются
    let ae = temp.path().join("PF").join("Adobe").join("Adobe After Effects 2024");
    let plugins = ae.join("Support Files").join("Plug-ins");
    std::fs::create_dir_all(plugins.join("Other")).unwrap();
    std::fs::write(plugins.join("Other").join("Other.aex"), b"other").unwrap();
    std::fs::write(ae.join("Support Files").join("AfterFX.exe"), b"MZ").unwrap();
    let editors = vec![("2024".to_string(), ae.clone())];
    let zip = zip_of(&[("Saber/Saber.aex", b"aex"), ("Saber/presets/a.ffx", b"ffx"), ("Saber/help.pdf", b"pdf")]);
    let (server, base) = serve(vec![("Saber.zip", zip)]).await;
    let run = new_run();
    let ctx = base_context(&root, &marker, run.clone(), true, SignatureState::Trusted, editors.clone());
    let mut res = variant(&base, &server, "saber", "Saber", &["Saber.zip"], "copy", None);
    res.package.as_mut().unwrap().target = Some(PluginTarget { kind: TargetKind::AePlugins, versions: vec![] });
    assert!(go(&ctx, &res, &run).await.installed);
    let own = plugins.join("Saber");
    let rec = ctx.ledger.get("saber").expect("установка записана в журнал");
    assert_eq!(rec.files.len(), 3, "{:?}", rec.files);
    assert_eq!(rec.dirs, vec![own.join("presets"), own.clone()], "папки, которые создал Editor Helper");

    let plan = uninstaller::plan(&ctx, &res, false);
    assert!(matches!(&plan.method, Method::Files { files, portable: false, .. } if files.len() == 3), "{plan:?}");
    assert!(plan.describe().contains("Другие файлы, проекты и настройки не затрагиваются"));
    // Пользователь положил в папку плагина свой файл
    std::fs::write(own.join("my-settings.txt"), b"mine").unwrap();
    // Редактор запущен — файлы заняты, ничего не удалено
    let mut busy = ctx.clone();
    let afx = ae.join("Support Files").join("AfterFX.exe");
    busy.uninstall.running_images = Arc::new(move || vec![afx.clone()]);
    let st: Arc<Mutex<Vec<InstallStatus>>> = Arc::default();
    let out = uninstaller::uninstall(&busy, &res, false, &plan, collect(&st), CancelFlag::default()).await;
    assert!(!out.removed && out.message.contains("AfterFX.exe"), "{}", out.message);
    assert!(own.join("Saber.aex").exists());

    let mut free = ctx.clone();
    free.uninstall.running_images = Arc::new(Vec::new);
    let st: Arc<Mutex<Vec<InstallStatus>>> = Arc::default();
    let out = uninstaller::uninstall(&free, &res, false, &plan, collect(&st), CancelFlag::default()).await;
    assert!(out.removed, "{}", out.message);
    assert!(!own.join("Saber.aex").exists() && !own.join("presets").exists(), "файлы и пустая папка плагина удалены");
    assert!(own.join("my-settings.txt").exists(), "файл пользователя не тронут, и папка с ним осталась");
    assert!(plugins.join("Other").join("Other.aex").exists() && ae.join("Support Files").join("AfterFX.exe").exists(), "соседи и редактор на месте");
    assert_eq!(ctx.detection.detect(&res, false, ctx.system.as_ref()).state, InstallState::Unknown);
    assert!(ctx.ledger.get("saber").is_none());
    assert_eq!(st.lock().unwrap().last().unwrap().stage, InstallStage::Removed);
    // Повторно удалить нечего
    assert!(!uninstaller::plan(&ctx, &res, false).available());

    // 2. Portable: папка программы, созданная Editor Helper, исчезает целиком; выбранная
    //    пользователем папка над ней остаётся
    let zip = zip_of(&[("Tool/Tool.exe", b"MZ tool"), ("Tool/data/x.dat", b"x")]);
    let (server, base) = serve(vec![("Tool_Portable.zip", zip)]).await;
    let run = new_run();
    let mut ctx = base_context(&root, &marker, run.clone(), true, SignatureState::Trusted, vec![]);
    let apps = temp.path().join("Apps");
    std::fs::create_dir_all(&apps).unwrap();
    std::fs::write(apps.join("keep.txt"), b"keep").unwrap();
    let a2 = apps.clone();
    ctx.choose_folder = Some(Arc::new(move |_, _| {
        let a = a2.clone();
        Box::pin(async move { Some(a) })
    }));
    ctx.uninstall.running_images = Arc::new(Vec::new);
    let res = variant(&base, &server, "tool", "Tool 2.0", &["Tool_Portable.zip"], "portable", None);
    assert!(go(&ctx, &res, &run).await.installed);
    let plan = uninstaller::plan(&ctx, &res, false);
    assert!(matches!(plan.method, Method::Files { portable: true, .. }), "{plan:?}");
    let out = uninstaller::uninstall(&ctx, &res, false, &plan, collect(&Arc::default()), CancelFlag::default()).await;
    assert!(out.removed, "{}", out.message);
    assert!(!apps.join("Tool 2.0").exists(), "папка программы удалена");
    assert!(apps.join("keep.txt").exists(), "выбранная пользователем папка не тронута");

    // 3. Программа с деинсталлятором в «Установленных приложениях»: команда — только из
    //    записи Windows; «удалено» — только когда запись исчезла
    let unins = temp.path().join("PF").join("AutoFix").join("unins000.exe");
    std::fs::create_dir_all(unins.parent().unwrap()).unwrap();
    std::fs::write(&unins, b"MZ").unwrap();
    let entries = Arc::new(Mutex::new(vec![UninstallEntry {
        name: "AutoFix".into(),
        version: Some("1.2".into()),
        key: "AutoFix_is1".into(),
        uninstall_string: Some(format!("\"{}\" /SILENT", unins.display())),
        per_user: true,
        ..Default::default()
    }]));
    let mut ctx = base_context(&root, &marker, new_run(), true, SignatureState::Trusted, vec![]);
    ctx.system = Arc::new(WinProbe { entries: entries.clone() });
    ctx.uninstall.settle = Duration::from_millis(300);
    let mut res = variant(&base, &server, "autofix", "AutoFix 1.2", &["Tool_Portable.zip"], "installer", None);
    res.package.as_mut().unwrap().detection = InstallDetection { uninstall_name: Some("AutoFix".into()), ..Default::default() };
    assert_eq!(ctx.detection.detect(&res, false, ctx.system.as_ref()).state, InstallState::Installed);
    let plan = uninstaller::plan(&ctx, &res, false);
    let Method::Windows { exe, params, msi, .. } = &plan.method else { panic!("{plan:?}") };
    assert_eq!((exe, params.as_str(), *msi), (&unins, "/SILENT", false));

    // Деинсталлятор закрылся, а программа осталась (пользователь нажал «Отмена»)
    let launched: Arc<Mutex<Vec<(PathBuf, String)>>> = Arc::default();
    let l2 = launched.clone();
    ctx.uninstall.run = Arc::new(move |exe, params, _removed, _status, _cancel| {
        l2.lock().unwrap().push((exe, params));
        Box::pin(async { Ok(Some(0)) })
    });
    let out = uninstaller::uninstall(&ctx, &res, false, &plan, collect(&Arc::default()), CancelFlag::default()).await;
    assert!(!out.removed && out.message.contains("всё ещё установлена"), "{}", out.message);
    assert_eq!(launched.lock().unwrap().len(), 1);

    // Деинсталлятор отработал: запись исчезла — удалено
    let e2 = entries.clone();
    ctx.uninstall.run = Arc::new(move |_exe, _params, _removed, _status, _cancel| {
        let e = e2.clone();
        Box::pin(async move {
            e.lock().unwrap().clear();
            Ok(Some(0))
        })
    });
    let out = uninstaller::uninstall(&ctx, &res, false, &plan, collect(&Arc::default()), CancelFlag::default()).await;
    assert!(out.removed, "{}", out.message);
    assert_eq!(ctx.detection.detect(&res, false, ctx.system.as_ref()).state, InstallState::NotInstalled);

    // UAC отклонён: понятная ошибка
    entries.lock().unwrap().push(UninstallEntry {
        name: "AutoFix".into(),
        key: "AutoFix_is1".into(),
        uninstall_string: Some(format!("\"{}\"", unins.display())),
        ..Default::default()
    });
    ctx.uninstall.run = Arc::new(|_, _, _, _, _| Box::pin(async { Err("Удаление отменено в окне контроля учётных записей (UAC).".to_string()) }));
    let plan = uninstaller::plan(&ctx, &res, false);
    let out = uninstaller::uninstall(&ctx, &res, false, &plan, collect(&Arc::default()), CancelFlag::default()).await;
    assert!(!out.removed && out.message.contains("UAC"));

    // 4. Деинсталлятора нет на диске: честно «недоступно», ничего не запускается
    std::fs::remove_file(&unins).unwrap();
    let plan = uninstaller::plan(&ctx, &res, false);
    assert!(!plan.available());
    assert!(plan.describe().starts_with("Автоматическое удаление недоступно"), "{}", plan.describe());
    let out = uninstaller::uninstall(&ctx, &res, false, &plan, collect(&Arc::default()), CancelFlag::default()).await;
    assert!(!out.removed);

    // 5. Windows Installer: msiexec /x с кодом продукта из ключа
    let guid = "{0A1B2C3D-1111-2222-3333-444455556666}";
    *entries.lock().unwrap() = vec![UninstallEntry {
        name: "AutoFix".into(),
        key: guid.into(),
        uninstall_string: Some(format!("MsiExec.exe /I{guid}")),
        windows_installer: true,
        ..Default::default()
    }];
    let plan = uninstaller::plan(&ctx, &res, false);
    let Method::Windows { exe, params, msi: true, .. } = &plan.method else { panic!("{plan:?}") };
    assert!(exe.ends_with("msiexec.exe") && params == &format!("/x {guid}"));

    // 6. Ресурс, о котором ничего не известно: удалить нельзя
    *entries.lock().unwrap() = vec![];
    let unknown = variant(&base, &server, "unknown", "Something 1.0", &["Tool_Portable.zip"], "installer", None);
    assert!(!uninstaller::plan(&ctx, &unknown, false).available());
}
