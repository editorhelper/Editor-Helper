//! Полная проверка загрузки: каждый файл ресурса реально скачивается из Telegram целиком
//! потоком (на диск сервера не ложится, в память — кусками), считаются размер и SHA-256.
//! Попутно сверяются контрольные суммы архивов, которые проверяются без распаковки:
//! у RAR — CRC частей сквозных файлов на границах томов и CRC несжатых файлов; ZIP до
//! `zip_test_max` сохраняется во временный файл и проверяется целиком (распаковка deflate
//! в память кусками, с потолком размера), потом файл удаляется.
//! Проверенный SHA-256 записывается в карточку: клиент сверяет с ним скачанное.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use sha2::{Digest, Sha256};

use eh_shared::package_plan::plan;

use super::archive::Entry;
use super::model::{VerifiedFile, VerifyRecord};
use crate::storage::PackageFile;
use crate::telegram::posts::PostStore;

/// Контрольная сумма, которая сойдётся, если байты томов те же, что при упаковке.
struct Check {
    crc: u32,
    hasher: crc32fast::Hasher,
    seen: u64,
    total: u64,
    label: String,
}

/// Кусок проверки в файле: [offset, offset + len) → проверка `check`.
#[derive(Clone, Copy)]
struct Part {
    offset: u64,
    len: u64,
    check: usize,
}

pub struct Options {
    /// ZIP не больше этого проверяется распаковкой (временный файл).
    pub zip_test_max: u64,
    pub tmp_dir: PathBuf,
}

fn plan_checks(files: &[PackageFile], sets: &[(String, usize, Result<super::archive::Listing, String>)]) -> (Vec<Check>, HashMap<usize, Vec<Part>>, u32) {
    let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
    let p = plan(&names, "auto", None);
    let mut checks: Vec<Check> = vec![];
    let mut parts: HashMap<usize, Vec<Part>> = HashMap::new();
    let mut unverifiable = 0u32;
    for (base, _, result) in sets {
        let Ok(listing) = result else { continue };
        if !listing.format.starts_with("rar") {
            continue;
        }
        let Some(set) = p.archives.iter().find(|a| &a.base_name == base) else { continue };
        // Индекс тома в наборе → индекс файла ресурса (тома читались подряд от первого)
        let vol_files: Vec<usize> = set.volumes.iter().filter_map(|v| files.iter().position(|f| f.name.eq_ignore_ascii_case(v))).collect();
        for e in listing.files() {
            if e.encrypted {
                unverifiable += 1;
                continue;
            }
            let mut add = |segs: &[super::archive::Segment], crc: u32, label: String| {
                let idx = checks.len();
                let total: u64 = segs.iter().map(|s| s.len).sum();
                checks.push(Check { crc, hasher: crc32fast::Hasher::new(), seen: 0, total, label });
                for s in segs {
                    if let Some(&fi) = vol_files.get(s.volume) {
                        parts.entry(fi).or_default().push(Part { offset: s.offset, len: s.len, check: idx });
                    }
                }
            };
            for s in e.segments.iter().filter(|s| s.crc32.is_some()) {
                add(std::slice::from_ref(s), s.crc32.unwrap(), format!("«{}», том {}", e.name, s.volume + 1));
            }
            let single_checked = e.segments.len() == 1 && e.segments[0].crc32.is_some();
            match (e.stored, e.crc32) {
                (true, Some(crc)) if !single_checked && !e.segments.is_empty() => add(&e.segments, crc, format!("«{}»", e.name)),
                (false, Some(_)) => unverifiable += 1,
                _ => {}
            }
        }
    }
    for list in parts.values_mut() {
        list.sort_by_key(|p| p.offset);
    }
    (checks, parts, unverifiable)
}

/// Распаковка ZIP из временного файла с проверкой CRC каждой записи.
fn zip_test(path: &Path, entries: &[Entry]) -> (u32, u32, u32, Vec<String>) {
    let (mut ok, mut failed, mut skipped, mut notes) = (0u32, 0u32, 0u32, vec![]);
    let Ok(mut f) = std::fs::File::open(path) else { return (0, 0, entries.len() as u32, vec!["временный файл не открылся".into()]) };
    for e in entries.iter().filter(|e| !e.is_dir) {
        let (Some(seg), Some(crc)) = (e.segments.first(), e.crc32) else {
            skipped += 1;
            continue;
        };
        if e.encrypted || !matches!(e.method, Some(0) | Some(8)) {
            skipped += 1;
            continue;
        }
        let mut head = [0u8; 30];
        if f.seek(SeekFrom::Start(seg.offset)).is_err() || f.read_exact(&mut head).is_err() || head[..4] != [0x50, 0x4b, 0x03, 0x04] {
            failed += 1;
            notes.push(format!("«{}»: локальный заголовок повреждён", e.name));
            continue;
        }
        let nlen = u16::from_le_bytes([head[26], head[27]]) as u64;
        let xlen = u16::from_le_bytes([head[28], head[29]]) as u64;
        if f.seek(SeekFrom::Start(seg.offset + 30 + nlen + xlen)).is_err() {
            failed += 1;
            continue;
        }
        let data = (&mut f).take(seg.len);
        let mut hasher = crc32fast::Hasher::new();
        let mut buf = vec![0u8; 256 * 1024];
        let mut total = 0u64;
        // Потолок распаковки — заявленный размер: «бомба» дальше не раскрывается
        let limit = e.size + 1;
        let result: std::io::Result<()> = (|| {
            let mut reader: Box<dyn Read> = if e.method == Some(8) { Box::new(flate2::read::DeflateDecoder::new(data)) } else { Box::new(data) };
            loop {
                let n = reader.read(&mut buf)?;
                if n == 0 {
                    return Ok(());
                }
                total += n as u64;
                if total > limit {
                    return Err(std::io::Error::other("распаковывается больше заявленного"));
                }
                hasher.update(&buf[..n]);
            }
        })();
        match result {
            Ok(()) if hasher.finalize() == crc && total == e.size => ok += 1,
            Ok(()) => {
                failed += 1;
                notes.push(format!("«{}»: контрольная сумма не совпала", e.name));
            }
            Err(err) => {
                failed += 1;
                notes.push(format!("«{}»: {err}", e.name));
            }
        }
    }
    (ok, failed, skipped, notes)
}

/// Скачать все файлы ресурса и проверить их.
pub async fn verify(posts: Arc<dyn PostStore>, files: &[PackageFile], options: &Options) -> VerifyRecord {
    let started = Instant::now();
    let mut record = VerifyRecord { at: chrono::Utc::now().timestamp(), ok: true, ..Default::default() };
    // Схема контрольных сумм — по заголовкам (это недорого)
    let rt = tokio::runtime::Handle::current();
    let (p2, f2) = (posts.clone(), files.to_vec());
    let sets = tokio::task::spawn_blocking(move || super::analyze::list_sets(p2, f2, rt).0).await.unwrap_or_default();
    let (mut checks, parts, unverifiable) = plan_checks(files, &sets);
    record.crc_unverifiable = unverifiable;
    let zip_entries: HashMap<String, Vec<Entry>> = sets
        .iter()
        .filter_map(|(base, _, r)| r.as_ref().ok().filter(|l| l.format == "zip").map(|l| (base.to_lowercase(), l.entries.clone())))
        .collect();
    let names: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
    let p = plan(&names, "auto", None);
    let mut order: Vec<usize> = vec![];
    for set in &p.archives {
        for v in &set.volumes {
            if let Some(i) = files.iter().position(|f| f.name.eq_ignore_ascii_case(v)) {
                order.push(i);
            }
        }
    }
    for i in 0..files.len() {
        if !order.contains(&i) {
            order.push(i);
        }
    }
    let _ = std::fs::create_dir_all(&options.tmp_dir);
    for fi in order {
        let file = &files[fi];
        let size = file.size_bytes.max(0) as u64;
        let zip_base = p.archives.iter().find(|a| a.volumes.len() == 1 && a.first_volume.eq_ignore_ascii_case(&file.name)).map(|a| a.base_name.to_lowercase());
        let zip = zip_base.as_ref().and_then(|b| zip_entries.get(b)).filter(|_| size <= options.zip_test_max);
        let tmp_path = options.tmp_dir.join(format!("verify-{}-{}.part", file.document_id, std::process::id()));
        let mut tmp = match zip {
            Some(_) => std::fs::File::create(&tmp_path).ok(),
            None => None,
        };
        let mut sha = Sha256::new();
        let mut pos = 0u64;
        let my_parts = parts.get(&fi).cloned().unwrap_or_default();
        let mut cursor = 0usize;
        // Потолок времени: даже на медленном канале 256 КБ/с плюс запас
        let deadline = Duration::from_secs(600 + size / (256 * 1024));
        let outcome = tokio::time::timeout(deadline, async {
            let mut stream = posts.open(file, 0, size as i64).await.map_err(|e| e.0)?;
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|e| e.0)?;
                let (start, end) = (pos, pos + chunk.len() as u64);
                sha.update(&chunk);
                if let Some(t) = tmp.as_mut() {
                    if t.write_all(&chunk).is_err() {
                        tmp = None;
                    }
                }
                while cursor < my_parts.len() && my_parts[cursor].offset + my_parts[cursor].len <= start {
                    cursor += 1;
                }
                let mut k = cursor;
                while k < my_parts.len() && my_parts[k].offset < end {
                    let part = my_parts[k];
                    let from = part.offset.max(start);
                    let to = (part.offset + part.len).min(end);
                    if from < to {
                        let c = &mut checks[part.check];
                        c.hasher.update(&chunk[(from - start) as usize..(to - start) as usize]);
                        c.seen += to - from;
                    }
                    k += 1;
                }
                pos = end;
            }
            Ok::<(), String>(())
        })
        .await;
        record.bytes += pos;
        match outcome {
            Err(_) => {
                record.ok = false;
                record.error = Some(format!("«{}»: загрузка не уложилась во время ({} из {} байт).", file.name, pos, size));
                record.transient = true;
            }
            Ok(Err(e)) => {
                record.ok = false;
                record.error = Some(format!("«{}»: загрузка прервана после {pos} из {size} байт: {e}", file.name));
                record.transient = true;
            }
            Ok(Ok(())) if pos != size => {
                record.ok = false;
                record.error = Some(format!("«{}»: получено {pos} байт вместо {size}.", file.name));
            }
            Ok(Ok(())) => record.files.push(VerifiedFile { name: file.name.clone(), size, sha256: hex::encode(sha.finalize()) }),
        }
        if let (Some(entries), Some(t)) = (zip, tmp.take()) {
            drop(t);
            if record.error.is_none() {
                let (path, list) = (tmp_path.clone(), entries.clone());
                let (ok, failed, skipped, notes) = tokio::task::spawn_blocking(move || zip_test(&path, &list)).await.unwrap_or((0, 0, 0, vec![]));
                record.crc_checked += ok;
                record.crc_failed += failed;
                record.crc_unverifiable += skipped;
                record.notes.extend(notes.into_iter().take(10));
                record.notes.push(format!("«{}»: распаковано и проверено записей — {ok}.", file.name));
            }
        }
        let _ = std::fs::remove_file(&tmp_path);
        if record.error.is_some() {
            break;
        }
    }
    for c in checks {
        if c.seen != c.total {
            if record.error.is_none() {
                record.crc_unverifiable += 1;
            }
            continue;
        }
        if c.hasher.finalize() == c.crc {
            record.crc_checked += 1;
        } else {
            record.crc_failed += 1;
            if record.notes.len() < 20 {
                record.notes.push(format!("Контрольная сумма не совпала: {}", c.label));
            }
        }
    }
    if record.crc_failed > 0 {
        record.ok = false;
        record.error.get_or_insert_with(|| format!("Повреждены данные архива: не сошлось контрольных сумм — {}.", record.crc_failed));
    }
    record.seconds = started.elapsed().as_secs();
    record
}
