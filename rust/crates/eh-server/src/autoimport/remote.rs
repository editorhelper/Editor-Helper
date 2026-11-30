//! Файл канала как `RangeSource`: байты по запросу кусками по 512 КБ (столько отдаёт
//! upload.getFile за раз), последние куски держатся в памяти. Общий бюджет запросов и
//! байтов на один анализ не даёт обходу огромного архива съесть лимиты бота.
//!
//! Чтение синхронное: разбор архивов и PE идёт в `spawn_blocking`, а запросы к Telegram
//! выполняются через `Handle::block_on` того же рантайма.

use std::io;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

use futures_util::StreamExt;

use super::archive::RangeSource;
use crate::storage::PackageFile;
use crate::telegram::posts::PostStore;

pub const CHUNK: u64 = 512 * 1024;
const CACHE_CHUNKS: usize = 12;

/// Сколько можно прочитать за один анализ.
pub struct Budget {
    pub requests: AtomicU32,
    pub bytes: AtomicU64,
    pub max_requests: u32,
    pub max_bytes: u64,
}

impl Budget {
    pub fn new(max_requests: u32, max_bytes: u64) -> Arc<Budget> {
        Arc::new(Budget { requests: AtomicU32::new(0), bytes: AtomicU64::new(0), max_requests, max_bytes })
    }
    pub fn used(&self) -> (u32, u64) {
        (self.requests.load(Ordering::Relaxed), self.bytes.load(Ordering::Relaxed))
    }
}

pub struct RemoteSource {
    posts: Arc<dyn PostStore>,
    file: PackageFile,
    rt: tokio::runtime::Handle,
    budget: Arc<Budget>,
    cache: Vec<(u64, Arc<Vec<u8>>)>,
}

impl RemoteSource {
    pub fn new(posts: Arc<dyn PostStore>, file: PackageFile, rt: tokio::runtime::Handle, budget: Arc<Budget>) -> RemoteSource {
        RemoteSource { posts, file, rt, budget, cache: vec![] }
    }

    fn chunk(&mut self, index: u64) -> io::Result<Arc<Vec<u8>>> {
        if let Some(pos) = self.cache.iter().position(|(i, _)| *i == index) {
            let hit = self.cache.remove(pos);
            let data = hit.1.clone();
            self.cache.push(hit);
            return Ok(data);
        }
        let (requests, bytes) = self.budget.used();
        if requests >= self.budget.max_requests || bytes >= self.budget.max_bytes {
            return Err(io::Error::other("превышен лимит чтения для анализа"));
        }
        let size = self.file.size_bytes.max(0) as u64;
        let start = index * CHUNK;
        let count = CHUNK.min(size.saturating_sub(start));
        if count == 0 {
            return Ok(Arc::new(vec![]));
        }
        let (posts, file) = (self.posts.clone(), self.file.clone());
        let data = self.rt.block_on(async move {
            let mut stream = posts.open(&file, start as i64, count as i64).await.map_err(|e| io::Error::other(e.0))?;
            let mut out = Vec::with_capacity(count as usize);
            while let Some(part) = stream.next().await {
                out.extend_from_slice(&part.map_err(|e| io::Error::other(e.0))?);
            }
            Ok::<_, io::Error>(out)
        })?;
        self.budget.requests.fetch_add(1, Ordering::Relaxed);
        self.budget.bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
        let data = Arc::new(data);
        self.cache.push((index, data.clone()));
        if self.cache.len() > CACHE_CHUNKS {
            self.cache.remove(0);
        }
        Ok(data)
    }
}

impl RangeSource for RemoteSource {
    fn size(&self) -> u64 {
        self.file.size_bytes.max(0) as u64
    }

    fn read_at(&mut self, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        let size = self.size();
        if offset >= size || len == 0 {
            return Ok(vec![]);
        }
        let end = (offset + len as u64).min(size);
        let mut out = Vec::with_capacity((end - offset) as usize);
        for index in offset / CHUNK..=(end - 1) / CHUNK {
            let data = self.chunk(index)?;
            let base = index * CHUNK;
            let from = offset.max(base) - base;
            let to = (end.min(base + data.len() as u64)).saturating_sub(base);
            if from >= to {
                break;
            }
            out.extend_from_slice(&data[from as usize..to as usize]);
            if (data.len() as u64) < CHUNK && base + (data.len() as u64) < end {
                break; // источник отдал меньше, чем заявлено: файл короче
            }
        }
        Ok(out)
    }
}

/// Сведения об EXE (компания, копирайт, подписант) и самая крупная PNG-иконка — по
/// заголовку, разделу ресурсов и блоку подписи, без чтения файла целиком.
pub fn pe_info(src: &mut dyn RangeSource, name: &str) -> Option<(eh_shared::pe_meta::InstallerMeta, Option<Vec<u8>>)> {
    const MAX_RESOURCES: u64 = 16 * 1024 * 1024;
    const MAX_CERTIFICATE: u64 = 256 * 1024;
    let size = src.size();
    if size < 1024 {
        return None;
    }
    let head = src.read_at(0, size.min(64 * 1024) as usize).ok()?;
    let layout = eh_shared::pe_meta::layout(&head)?;
    let (strings, icon) = match layout.resources {
        Some((off, len)) if len <= MAX_RESOURCES && off + len <= size => match src.read_at(off, len as usize) {
            Ok(r) if r.len() as u64 == len => (eh_shared::pe_meta::version_strings(&r), eh_shared::pe_meta::largest_png(&r)),
            _ => (Default::default(), None),
        },
        _ => (Default::default(), None),
    };
    let names = match layout.certificate {
        Some((off, len)) if len <= MAX_CERTIFICATE && off + len <= size => {
            src.read_at(off, len as usize).ok().filter(|c| c.len() as u64 == len).map(|c| eh_shared::pe_meta::certificate_names(&c)).unwrap_or_default()
        }
        _ => vec![],
    };
    Some((eh_shared::pe_meta::InstallerMeta::new(name, size as i64, &strings, &names), icon))
}
