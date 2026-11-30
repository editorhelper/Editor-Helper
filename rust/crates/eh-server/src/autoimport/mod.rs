//! Автоимпорт: сервер сам находит новые файлы в канале, разбирает их и готовит черновики
//! карточек — без открытой админки и без участия человека, пока что-то не требует проверки.
//!
//! Цикл обхода (раз в `autoimport_interval_minutes`, сразу после старта, по кнопке
//! «Проверить новые файлы» и по новому посту канала, если бот видит канал):
//!   1. сообщения канала читаются вперёд от последнего просмотренного, пачками по 100;
//!      уже известные сообщения время от времени перечитываются — так видны правки и удаления;
//!   2. сообщения собираются в ресурсы (`group.rs`), у каждого — постоянный ключ и отпечаток;
//!   3. новые и изменившиеся ресурсы разбираются (`analyze.rs`) и становятся карточками или
//!      версиями (`cards.rs`); временная ошибка — повтор с растущей паузой.
//!
//! Цикл проверки загрузок отдельно скачивает файлы новых версий целиком (`verify.rs`).
//!
//! Прогресс в `autoimport.json`: после перезапуска обход продолжается с того же места,
//! обработанное не повторяется. Ничего не публикуется: карточки — черновики, версии —
//! «не проверено», пока владелец их не отметит.

pub mod analyze;
pub mod archive;
pub mod cards;
pub mod group;
pub mod model;
pub mod profiles;
pub mod remote;
pub mod verify;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use model::{clip, status, AutoImportState, Item, RunRecord};

use crate::app::Shared;
use crate::storage::store::{JsonFileStore, StoreError};
use crate::telegram::posts::{channel_key, ChannelMessage, SCAN_BATCH};

/// Сколько пустых пачек подряд считаем концом канала (удалённые сообщения дают пропуски).
const END_GAP_BATCHES: u32 = 3;
/// Не больше пачек за один обход: остальное — в следующий раз.
const MAX_BATCHES: u32 = 40;
/// Не больше ресурсов на разбор за один обход.
const MAX_ANALYSES: usize = 25;
/// Сколько ждать недостающие тома, прежде чем разобрать то, что есть.
const WAIT_PARTS_SECONDS: i64 = 30 * 60;
/// Полная сверка известных сообщений (правки, удаления).
const REVALIDATE_SECONDS: i64 = 6 * 3600;
const MAX_ATTEMPTS: u32 = 6;

pub struct AutoImport {
    store: JsonFileStore<AutoImportState>,
    wake: tokio::sync::Notify,
    verify_wake: tokio::sync::Notify,
    running: AtomicBool,
    verifying: AtomicBool,
    trigger: Mutex<Option<String>>,
    current: Mutex<Option<String>>,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

struct Flag<'a>(&'a AtomicBool);
impl Drop for Flag<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl AutoImport {
    pub fn new(data_dir: &std::path::Path) -> Arc<AutoImport> {
        Arc::new(AutoImport {
            store: JsonFileStore::new(data_dir.join("autoimport.json")),
            wake: tokio::sync::Notify::new(),
            verify_wake: tokio::sync::Notify::new(),
            running: AtomicBool::new(false),
            verifying: AtomicBool::new(false),
            trigger: Mutex::new(None),
            current: Mutex::new(None),
        })
    }

    pub async fn load(&self) -> Result<AutoImportState, StoreError> {
        self.store.load().await
    }

    pub async fn update<R>(&self, change: impl FnOnce(&mut AutoImportState) -> R) -> Result<R, StoreError> {
        self.store.update(change).await
    }

    /// Разбудить цикл обхода (кнопка, новый пост канала).
    pub fn wake(&self, trigger: &str) {
        *self.trigger.lock().unwrap_or_else(|e| e.into_inner()) = Some(trigger.to_string());
        self.wake.notify_one();
    }

    pub fn wake_verify(&self) {
        self.verify_wake.notify_one();
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }
    pub fn is_verifying(&self) -> bool {
        self.verifying.load(Ordering::SeqCst)
    }
    pub fn current(&self) -> Option<String> {
        self.current.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    fn set_current(&self, v: Option<String>) {
        *self.current.lock().unwrap_or_else(|e| e.into_inner()) = v;
    }
}

/// Канал с файлами: из настройки, иначе — тот, откуда заведено больше всего версий.
pub async fn resolve_channel(state: &Shared) -> Option<(String, &'static str)> {
    if let Some(key) = state.config.files_channel.as_deref().and_then(channel_key) {
        return Some((key, "настройка TELEGRAM_FILES_CHANNEL_ID"));
    }
    let catalog = state.catalog.load_catalog().await.ok()?;
    let mut counts: HashMap<String, usize> = HashMap::new();
    for r in &catalog.resources {
        for p in r.all_packages() {
            if let Some(link) = crate::telegram::posts::TelegramPostLink::parse(Some(&p.post_url)) {
                *counts.entry(link.chat_key()).or_default() += 1;
            }
        }
    }
    counts.into_iter().max_by_key(|(_, n)| *n).map(|(k, _)| (k, "канал, из которого заведены карточки"))
}

/// Запуск циклов в фоне (сервер с настроенным чтением постов).
pub fn spawn(state: Shared) {
    if !state.config.autoimport {
        tracing::info!("Автоимпорт выключен (EDITORHELPER_AUTOIMPORT=false).");
        return;
    }
    if !state.posts.is_configured() {
        tracing::info!("Автоимпорт не запущен: чтение постов Telegram не настроено.");
        return;
    }
    let s = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(20)).await;
        let interval = Duration::from_secs(s.config.autoimport_interval_minutes.max(1) * 60);
        let mut trigger = "startup".to_string();
        loop {
            let run = run_once(&s, &trigger).await;
            if run.error.is_some() {
                tracing::warn!("Автоимпорт: {}", run.error.clone().unwrap_or_default());
            }
            // Очередь не разобрана до конца (лимит на обход) — продолжаем почти сразу
            if run.ok && run.analyzed as usize >= MAX_ANALYSES {
                tokio::time::sleep(Duration::from_secs(5)).await;
                trigger = "continue".into();
                continue;
            }
            tokio::select! {
                _ = tokio::time::sleep(interval) => trigger = "timer".into(),
                _ = s.autoimport.wake.notified() => {
                    trigger = s.autoimport.trigger.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_else(|| "manual".into());
                }
            }
        }
    });
    let s = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(60)).await;
        loop {
            verify_cycle(&s).await;
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(s.config.autoimport_interval_minutes.max(1) * 60)) => {}
                _ = s.autoimport.verify_wake.notified() => {}
            }
        }
    });
}

/// Пройти канал вперёд от последнего сообщения.
async fn scan_forward(state: &Shared, chat: &str, from: i32, run: &mut RunRecord) -> Result<Vec<ChannelMessage>, String> {
    let mut out = vec![];
    let (mut at, mut empty, mut batches) = (from.max(1), 0u32, 0u32);
    while empty < END_GAP_BATCHES && batches < MAX_BATCHES {
        let list = state.posts.scan(chat, at, SCAN_BATCH).await.map_err(|e| e.0)?;
        batches += 1;
        run.scanned += SCAN_BATCH as u32;
        if list.is_empty() {
            empty += 1;
        } else {
            empty = 0;
            out.extend(list);
        }
        at += SCAN_BATCH;
    }
    Ok(out)
}

/// Перечитать уже известные сообщения: правки и удаления.
async fn rescan(state: &Shared, chat: &str, ids: &[i32]) -> Result<(Vec<ChannelMessage>, HashSet<i32>), String> {
    let mut out = vec![];
    let mut asked = HashSet::new();
    let mut windows: Vec<i32> = ids.iter().map(|id| ((id - 1) / SCAN_BATCH) * SCAN_BATCH + 1).collect();
    windows.sort();
    windows.dedup();
    for w in windows {
        let list = state.posts.scan(chat, w, SCAN_BATCH).await.map_err(|e| e.0)?;
        for id in w..w + SCAN_BATCH {
            asked.insert(id);
        }
        out.extend(list);
    }
    Ok((out, asked))
}

fn item_from(unit: &group::Unit, chat: &str, at: i64) -> Item {
    let mut item = Item {
        key: unit.key.clone(),
        message_ids: unit.message_ids.clone(),
        post_url: unit.post_url(chat),
        grouped_id: unit.grouped_id,
        files: unit.files.clone(),
        excluded: unit.excluded.clone(),
        text: clip(&unit.text),
        variant: unit.variant.clone(),
        product_hint: unit.product_hint.clone(),
        fingerprint: unit.fingerprint(),
        date: unit.date,
        status: status::NEW.into(),
        first_seen_at: at,
        updated_at: at,
        ..Default::default()
    };
    if let Some(reason) = &unit.blocked {
        item.status = status::BLOCKED.into();
        item.reason = Some(reason.clone());
    }
    item
}

/// Один обход канала и разбор очереди.
pub async fn run_once(state: &Shared, trigger: &str) -> RunRecord {
    let ai = &state.autoimport;
    let mut run = RunRecord { started_at: now(), trigger: trigger.into(), ok: true, ..Default::default() };
    if ai.running.swap(true, Ordering::SeqCst) {
        run.ok = false;
        run.error = Some("Проверка уже идёт.".into());
        return run;
    }
    let _flag = Flag(&ai.running);
    let result = run_inner(state, &mut run).await;
    if let Err(e) = result {
        run.ok = false;
        run.errors += 1;
        run.error = Some(e);
    }
    run.finished_at = now();
    let record = run.clone();
    let _ = ai
        .update(move |s| {
            s.last_run_at = Some(record.finished_at);
            if record.ok {
                s.last_success_at = Some(record.finished_at);
                s.last_error = None;
            } else {
                s.last_error = record.error.clone();
            }
            s.push_run(record);
        })
        .await;
    ai.set_current(None);
    if run.analyzed > 0 {
        ai.wake_verify();
    }
    run
}

async fn run_inner(state: &Shared, run: &mut RunRecord) -> Result<(), String> {
    let ai = &state.autoimport;
    let snapshot = ai.load().await.map_err(|e| e.to_string())?;
    if snapshot.pause_until.is_some_and(|t| t > now()) {
        return Err("Telegram попросил подождать: обход отложен.".into());
    }
    let (chat, _) = resolve_channel(state).await.ok_or("Канал с файлами не задан (TELEGRAM_FILES_CHANNEL_ID) и не найден по карточкам.")?;

    // ---------- 1. новые сообщения
    let restart = snapshot.channel.as_deref() != Some(chat.as_str());
    let from = if restart { 1 } else { snapshot.scanned_to + 1 };
    let fresh = scan_forward(state, &chat, from, run).await?;
    // ---------- 2. сверка известных: последние 100 всегда, все — раз в 6 часов и по кнопке
    let known: Vec<i32> = if restart { vec![] } else { snapshot.messages.iter().map(|m| m.id).collect() };
    let full = run.trigger == "manual" || snapshot.last_revalidate_at.is_none_or(|t| now() - t >= REVALIDATE_SECONDS);
    let recheck: Vec<i32> = if full { known.clone() } else { known.iter().copied().filter(|id| *id > snapshot.scanned_to - SCAN_BATCH).collect() };
    let rescanned = if recheck.is_empty() { None } else { Some(rescan(state, &chat, &recheck).await?) };

    let chat2 = chat.clone();
    let at = now();
    let (new_messages, new_items) = ai
        .update(move |s| {
            if restart {
                s.channel = Some(chat2.clone());
                s.messages.clear();
                s.scanned_to = 0;
            }
            let mut by_id: HashMap<i32, ChannelMessage> = s.messages.drain(..).map(|m| (m.id, m)).collect();
            let mut added = 0u32;
            if let Some((list, asked)) = &rescanned {
                let seen: HashSet<i32> = list.iter().map(|m| m.id).collect();
                // Удалённые из канала сообщения (пачка прочиталась, а сообщения в ней нет)
                by_id.retain(|id, _| !asked.contains(id) || seen.contains(id));
                for m in list {
                    by_id.insert(m.id, ChannelMessage { text: clip(&m.text), ..m.clone() });
                }
            }
            for m in &fresh {
                if !by_id.contains_key(&m.id) {
                    added += 1;
                }
                s.scanned_to = s.scanned_to.max(m.id);
                by_id.insert(m.id, ChannelMessage { text: clip(&m.text), ..m.clone() });
            }
            let mut messages: Vec<ChannelMessage> = by_id.into_values().collect();
            messages.sort_by_key(|m| m.id);
            s.messages = messages;
            if full {
                s.last_revalidate_at = Some(at);
            }
            // ---------- 3. ресурсы
            let units = group::units(&s.messages, &chat2);
            let keys: HashSet<String> = units.iter().map(|u| u.key.clone()).collect();
            let mut created = 0u32;
            for u in &units {
                match s.item_mut(&u.key) {
                    None => {
                        let mut item = item_from(u, &chat2, at);
                        item.log(at, if item.status == status::BLOCKED { "Найден, не импортируется" } else { "Найден в канале" });
                        s.items.push(item);
                        created += 1;
                    }
                    Some(item) if item.fingerprint != u.fingerprint() => {
                        let mut fresh_item = item_from(u, &chat2, at);
                        fresh_item.first_seen_at = item.first_seen_at;
                        fresh_item.card_id = item.card_id.clone();
                        fresh_item.card_title = item.card_title.clone();
                        fresh_item.package_id = item.package_id.clone();
                        fresh_item.card_created = item.card_created;
                        fresh_item.history = item.history.clone();
                        // Файлы те же — прежняя проверка загрузки остаётся в силе
                        if item.files.iter().map(|f| (f.document_id, f.size_bytes)).eq(u.files.iter().map(|f| (f.document_id, f.size_bytes))) {
                            fresh_item.verify = item.verify.clone();
                        }
                        fresh_item.log(at, "Пост изменился — разбор заново");
                        *item = fresh_item;
                    }
                    Some(item) => {
                        item.message_ids = u.message_ids.clone();
                    }
                }
            }
            for item in s.items.iter_mut() {
                let ours = item.key.starts_with(&format!("{chat2}/"));
                if ours && !keys.contains(&item.key) && item.status != status::REMOVED {
                    item.status = status::REMOVED.into();
                    item.reason = Some("Сообщения удалены из канала; карточка и версия не тронуты.".into());
                    item.updated_at = at;
                    item.log(at, "Удалён из канала");
                }
            }
            s.items.sort_by_key(|i| i.key.rsplit('/').next().and_then(|n| n.parse::<i64>().ok()).unwrap_or(0));
            (added, created)
        })
        .await
        .map_err(|e| e.to_string())?;
    run.new_messages = new_messages;
    run.new_items = new_items;

    // ---------- 4. разбор очереди
    let state_now = ai.load().await.map_err(|e| e.to_string())?;
    let units: HashMap<String, group::Unit> = group::units(&state_now.messages, &chat).into_iter().map(|u| (u.key.clone(), u)).collect();
    let due: Vec<String> = state_now
        .items
        .iter()
        .filter(|i| {
            i.reanalyze
                || i.status == status::NEW
                || (i.status == status::RETRY && i.next_retry_at.is_none_or(|t| t <= now()))
                || i.status == status::WAITING
        })
        .map(|i| i.key.clone())
        .take(MAX_ANALYSES)
        .collect();
    for key in due {
        let Some(unit) = units.get(&key) else { continue };
        let Some(item) = state_now.item(&key).cloned() else { continue };
        ai.set_current(Some(key.clone()));
        // Забираем просьбу о повторном разборе: новая, пришедшая во время разбора, сохранится
        let reanalyze = item.reanalyze;
        let k = key.clone();
        let _ = ai.update(move |s| if let Some(i) = s.item_mut(&k) { i.reanalyze = false }).await;
        let outcome = process(state, &chat, unit, item, reanalyze).await;
        run.analyzed += 1;
        match outcome.status.as_str() {
            status::RETRY | status::FAILED => run.errors += 1,
            _ => {}
        }
        if outcome.card_created && outcome.history.last().is_some_and(|h| h.event.starts_with("Создана карточка")) {
            run.cards_created += 1;
        } else if outcome.status == status::IMPORTED && outcome.history.last().is_some_and(|h| h.event.starts_with("Добавлена версия")) {
            run.versions_added += 1;
        }
        let k = key.clone();
        let started = run.started_at;
        let _ = ai
            .update(move |s| {
                if let Some(i) = s.item_mut(&k) {
                    // Проверку загрузки ведёт свой цикл: её результат и журнал берём с диска
                    let (reanalyze, verify, verify_requested, history) = (i.reanalyze, i.verify.clone(), i.verify_requested, i.history.clone());
                    *i = outcome;
                    i.reanalyze = reanalyze;
                    i.verify = verify;
                    i.verify_requested = verify_requested;
                    for e in history.into_iter().filter(|e| e.at >= started) {
                        if !i.history.contains(&e) {
                            i.history.push(e);
                        }
                    }
                    i.history.sort_by_key(|e| e.at);
                }
            })
            .await;
    }
    Ok(())
}

/// Разбор одного ресурса и перенос в каталог.
async fn process(state: &Shared, chat: &str, unit: &group::Unit, mut item: Item, reanalyze: bool) -> Item {
    let at = now();
    item.updated_at = at;
    if let Some(reason) = &unit.blocked {
        item.status = status::BLOCKED.into();
        item.reason = Some(reason.clone());
        return item;
    }
    let a = analyze::analyze(state.posts.clone(), unit).await;
    item.product = a.product.clone();
    item.version = a.version.clone();
    item.kind = Some(a.kind.clone());
    item.archive = a.archive.clone();
    item.problems = a.problems.clone();
    item.build = Some(a.recipe.build.label());
    item.method = Some(a.recipe.recipe.method.as_str().to_string());
    item.installer = a.recipe.recipe.installer.clone().or_else(|| a.recipe.recipe.portable_exe.clone()).or_else(|| a.recipe.recipe.target.as_ref().map(|t| t.kind.title().to_string()));
    if let Some(block) = a.recipe.build.blocked() {
        item.status = status::BLOCKED.into();
        item.reason = Some(format!("Опасный файл «{}»: {}", block.file, block.reason));
        item.log(at, "Не импортируется: опасный файл");
        return item;
    }
    if a.unsafe_paths {
        item.status = status::BLOCKED.into();
        item.reason = Some("В архиве опасные пути — автоматическая установка невозможна.".into());
        item.log(at, "Не импортируется: опасные пути в архиве");
        return item;
    }
    if a.missing_parts && at - unit.date < WAIT_PARTS_SECONDS {
        item.status = status::WAITING.into();
        item.reason = Some("Многотомный архив загружен не полностью: жду остальные тома.".into());
        if item.history.last().is_none_or(|h| !h.event.starts_with("Ждёт")) {
            item.log(at, "Ждёт остальные тома");
        }
        return item;
    }
    match cards::apply(state, unit, &a, chat, reanalyze).await {
        Ok(applied) => {
            item.attempts = 0;
            item.error = None;
            item.next_retry_at = None;
            item.card_id = applied.card_id.clone();
            item.card_title = applied.card_title.clone();
            item.package_id = applied.package_id.clone();
            item.card_created |= applied.card_created;
            item.duplicate_of = applied.duplicate_of.clone();
            item.version = applied.version.clone().or(item.version.take());
            item.build = applied.build.clone().or(item.build.take());
            item.method = applied.method.clone().or(item.method.take());
            item.installer = applied.installer.clone().or(item.installer.take());
            item.detection = applied.detection.clone();
            let mut review = applied.review.clone();
            for r in &a.review {
                if !review.contains(r) {
                    review.push(r.clone());
                }
            }
            item.review = review;
            let title = applied.card_title.clone().unwrap_or_default();
            item.reason = None;
            match applied.action.as_str() {
                "linked" => {
                    item.status = status::LINKED.into();
                    item.reason = Some(format!("Эти файлы уже есть в карточке «{title}»; она не изменена."));
                    item.log(at, format!("Уже в каталоге: «{title}»"));
                }
                "duplicate" => {
                    item.status = status::DUPLICATE.into();
                    item.reason = Some(format!("Повтор: {}", applied.duplicate_of.clone().unwrap_or(title.clone())));
                    item.log(at, "Повтор уже обработанного");
                }
                "created" if applied.card_created => {
                    item.status = status::IMPORTED.into();
                    item.log(at, format!("Создана карточка «{title}» (черновик), версия {}", applied.version.clone().unwrap_or_default()));
                }
                "created" => {
                    item.status = status::IMPORTED.into();
                    item.log(at, format!("Добавлена версия {} в «{title}» (не проверено)", applied.version.clone().unwrap_or_default()));
                }
                "updated" => {
                    item.status = if item.status == status::LINKED && !reanalyze { status::LINKED.into() } else { status::IMPORTED.into() };
                    item.log(at, format!("Версия в «{title}» обновлена (поля, исправленные вручную, не тронуты)"));
                }
                _ => {
                    if item.status != status::LINKED {
                        item.status = status::IMPORTED.into();
                    }
                    item.log(at, "Без изменений");
                }
            }
        }
        Err(e) => {
            item.attempts += 1;
            item.error = Some(e.clone());
            if item.attempts >= MAX_ATTEMPTS {
                item.status = status::FAILED.into();
                item.next_retry_at = None;
                item.log(at, format!("Ошибка, повторы исчерпаны: {e}"));
            } else {
                item.status = status::RETRY.into();
                let pause = (300i64 << item.attempts.min(6)).min(6 * 3600);
                item.next_retry_at = Some(at + pause);
                item.log(at, format!("Ошибка, повтор через {} мин: {e}", pause / 60));
            }
        }
    }
    item
}

/// Сколько раз повторять проверку, оборванную сетью, и через сколько.
const VERIFY_RETRIES: u32 = 3;
const VERIFY_RETRY_AFTER: i64 = 3600;

/// Проверку оборвала сеть или Telegram: повторяем через час, но не бесконечно.
pub(crate) fn retry_due(i: &Item, now: i64) -> bool {
    will_retry(i) && i.verify.as_ref().is_some_and(|v| now - v.at >= VERIFY_RETRY_AFTER)
}

/// Будет ли проверка повторена сама. Записи до появления признака `transient`
/// узнаём по тексту ошибки обрыва.
pub(crate) fn will_retry(i: &Item) -> bool {
    i.verify.as_ref().is_some_and(|v| {
        let cut = v.error.as_deref().is_some_and(|e| e.contains("загрузка прервана после") || e.contains("загрузка не уложилась во время"));
        !v.ok && (v.transient || cut)
    }) && i.verify_attempts < VERIFY_RETRIES
}

/// Цикл проверки загрузок: новые версии — автоматически в пределах лимитов, остальное — по кнопке.
pub async fn verify_cycle(state: &Shared) {
    let ai = &state.autoimport;
    if ai.verifying.swap(true, Ordering::SeqCst) {
        return;
    }
    let _flag = Flag(&ai.verifying);
    let max_auto = state.config.autoimport_verify_max_mb * 1024 * 1024;
    let mut budget = state.config.autoimport_verify_budget_mb * 1024 * 1024;
    let tmp_dir = state.config.data_dir.join("autoimport-tmp");
    // Остатки прерванной проверки
    if let Ok(rd) = std::fs::read_dir(&tmp_dir) {
        for e in rd.flatten() {
            let _ = std::fs::remove_file(e.path());
        }
    }
    loop {
        let Ok(s) = ai.load().await else { return };
        let at = now();
        let next = s
            .items
            .iter()
            .filter(|i| !i.files.is_empty())
            .filter(|i| {
                (i.verify_requested && i.size() <= budget.max(16 * 1024 * 1024 * 1024))
                    || (i.status == status::IMPORTED && i.verify.is_none() && i.size() <= max_auto && i.size() <= budget)
                    || (retry_due(i, at) && i.size() <= budget)
            })
            .min_by_key(|i| (!i.verify_requested, i.size()))
            .cloned();
        let Some(item) = next else { return };
        let options = verify::Options { zip_test_max: 1024 * 1024 * 1024, tmp_dir: tmp_dir.clone() };
        tracing::info!("Автоимпорт: проверка загрузки «{}» ({} МБ)", item.key, item.size() / 1024 / 1024);
        let record = verify::verify(state.posts.clone(), &item.files, &options).await;
        budget = budget.saturating_sub(record.bytes.max(item.size()));
        // Проверенный SHA-256 — в файлы версии каталога (тот же документ и размер)
        if record.ok {
            if let (Some(card), Some(pkg)) = (item.card_id.clone(), item.package_id.clone()) {
                let hashes: Vec<(i64, i64, String)> =
                    record.files.iter().filter_map(|v| item.files.iter().find(|f| f.name == v.name).map(|f| (f.document_id, f.size_bytes, v.sha256.clone()))).collect();
                let _ = state
                    .catalog
                    .update_catalog(move |c| {
                        if let Some(r) = c.resources.iter_mut().find(|r| r.id == card) {
                            for p in r.all_packages_mut() {
                                if p.id == pkg {
                                    for f in p.files.iter_mut() {
                                        if let Some((_, _, h)) = hashes.iter().find(|(d, s, _)| *d == f.document_id && *s == f.size_bytes) {
                                            f.sha256 = Some(h.clone());
                                        }
                                    }
                                }
                            }
                        }
                    })
                    .await;
            }
        }
        let key = item.key.clone();
        let at = now();
        let _ = ai
            .update(move |s| {
                if let Some(i) = s.item_mut(&key) {
                    let text = if record.ok {
                        format!("Загрузка проверена: {} МБ за {} с, CRC сошлось — {}", record.bytes / 1024 / 1024, record.seconds, record.crc_checked)
                    } else {
                        format!("Проверка загрузки не прошла: {}", record.error.clone().unwrap_or_default())
                    };
                    i.verify_attempts = if record.transient { i.verify_attempts + 1 } else { 0 };
                    i.verify = Some(record);
                    i.verify_requested = false;
                    i.log(at, text);
                }
            })
            .await;
        if budget == 0 {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use model::VerifyRecord;

    fn failed(error: &str, transient: bool, at: i64) -> Item {
        Item { verify: Some(VerifyRecord { at, ok: false, error: Some(error.into()), transient, ..Default::default() }), ..Default::default() }
    }

    #[test]
    fn network_cut_is_retried_later_and_not_forever() {
        let mut i = failed("«a.exe»: загрузка прервана после 1 из 2 байт: Ошибка Telegram: Timeout", true, 1000);
        assert!(will_retry(&i));
        assert!(!retry_due(&i, 1000 + 60), "не сразу же");
        assert!(retry_due(&i, 1000 + VERIFY_RETRY_AFTER));
        i.verify_attempts = VERIFY_RETRIES;
        assert!(!retry_due(&i, 1000 + VERIFY_RETRY_AFTER * 10));
    }

    #[test]
    fn old_records_without_flag_are_recognized_by_text() {
        let i = failed("«Topaz.exe»: загрузка прервана после 369098752 из 524864309 байт: Ошибка Telegram: Timeout", false, 0);
        assert!(retry_due(&i, VERIFY_RETRY_AFTER));
    }

    #[test]
    fn content_failures_are_not_retried() {
        let i = failed("«a.rar»: контрольная сумма части не сошлась", false, 0);
        assert!(!will_retry(&i));
        let ok = Item { verify: Some(VerifyRecord { ok: true, transient: true, ..Default::default() }), ..Default::default() };
        assert!(!will_retry(&ok));
    }
}
