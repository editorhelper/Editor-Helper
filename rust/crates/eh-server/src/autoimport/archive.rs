//! Состав архива без распаковки и без скачивания целиком. Заголовки RAR 5 и RAR 4 идут
//! перед данными каждого файла, поэтому обход читает только их и перескакивает данные;
//! у ZIP читается центральный каталог в конце файла, у 7z — заголовок (через sevenz-rust2).
//! Источник — любой `RangeSource`: файл канала Telegram (запросы диапазонов) или память.
//!
//! Попутно проверяется целостность заголовков: контрольные суммы, номера и порядок томов,
//! сквозные файлы на границе томов, обрыв тома (часть ещё грузится или повреждена).
//! Ничего не распаковывается и не запускается, пути и ссылки только записываются —
//! решение о том, что опасно, принимает анализ (`analyze.rs`).
//!
//! Форматы: RAR 5.0 — https://www.rarlab.com/technote.htm, RAR 1.5–4.x — technote из
//! UnRAR 3.x/4.x, ZIP — APPNOTE.TXT (PKWARE).

use std::io;

use serde::{Deserialize, Serialize};

/// Произвольный доступ к байтам файла.
pub trait RangeSource: Send {
    fn size(&self) -> u64;
    /// Байты `[offset, offset + len)`; у конца файла — сколько есть.
    fn read_at(&mut self, offset: u64, len: usize) -> io::Result<Vec<u8>>;
}

/// Файл в памяти (тесты и маленькие файлы).
pub struct MemSource(pub Vec<u8>);

impl RangeSource for MemSource {
    fn size(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&mut self, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        let start = (offset as usize).min(self.0.len());
        let end = start.saturating_add(len).min(self.0.len());
        Ok(self.0[start..end].to_vec())
    }
}

/// Кусок упакованных данных файла в одном томе.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Segment {
    pub volume: usize,
    pub offset: u64,
    pub len: u64,
    /// CRC32 упакованных данных этого куска (у RAR — для всех частей сквозного файла,
    /// кроме последней). Проверяется при полной загрузке без распаковки.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crc32: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Entry {
    /// Путь внутри архива через «/», как записан.
    pub name: String,
    pub size: u64,
    pub packed: u64,
    pub is_dir: bool,
    /// Без сжатия: данные файла лежат в архиве как есть (можно читать заголовок EXE).
    pub stored: bool,
    pub encrypted: bool,
    /// Символическая или жёсткая ссылка, точка соединения.
    pub link: bool,
    /// CRC32 распакованных данных.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crc32: Option<u32>,
    /// У RAR — куски данных по томам; у ZIP — один кусок от локального заголовка записи.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub segments: Vec<Segment>,
    /// Метод сжатия ZIP (0 — без сжатия, 8 — deflate).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<u16>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Listing {
    /// rar5, rar4, zip, 7z.
    pub format: String,
    /// Сколько томов прочитано.
    pub volumes: usize,
    pub solid: bool,
    /// Заголовки зашифрованы паролем: состав не прочитать.
    pub encrypted_headers: bool,
    /// Все заголовки прочитаны до конца архива.
    pub complete: bool,
    /// Последний переданный том говорит, что за ним есть ещё (часть не загружена).
    pub needs_next_volume: bool,
    pub entries: Vec<Entry>,
    /// Найденные нарушения целостности — человеческим языком.
    pub problems: Vec<String>,
}

impl Listing {
    pub fn files(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|e| !e.is_dir)
    }
    pub fn total_size(&self) -> u64 {
        self.files().map(|e| e.size).sum()
    }
}

/// Не больше этого числа записей: дальше обход останавливается.
pub const MAX_ENTRIES: usize = 50_000;
/// Заголовок RAR 5 по формату не больше 2 МБ.
const MAX_RAR5_HEADER: u64 = 2 * 1024 * 1024;
/// Центральный каталог ZIP больше этого не читаем.
const MAX_ZIP_DIRECTORY: u64 = 64 * 1024 * 1024;

const RAR5_SIG: &[u8] = b"Rar!\x1a\x07\x01\x00";
const RAR4_SIG: &[u8] = b"Rar!\x1a\x07\x00";
const SEVENZ_SIG: &[u8] = &[b'7', b'z', 0xBC, 0xAF, 0x27, 0x1C];

pub fn format_of(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(RAR5_SIG) {
        Some("rar5")
    } else if head.starts_with(RAR4_SIG) {
        Some("rar4")
    } else if head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06") {
        Some("zip")
    } else if head.starts_with(SEVENZ_SIG) {
        Some("7z")
    } else {
        None
    }
}

fn crc32(data: &[u8]) -> u32 {
    crc32fast::hash(data)
}

fn u16le(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}
fn u32le(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}
fn u64le(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// Число переменной длины RAR 5: по 7 бит, старший бит — продолжение.
fn vint(b: &[u8], pos: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    let mut shift = 0;
    loop {
        let byte = *b.get(*pos)?;
        *pos += 1;
        v |= ((byte & 0x7f) as u64) << shift;
        if byte & 0x80 == 0 {
            return Some(v);
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
}

fn read_exact(src: &mut dyn RangeSource, offset: u64, len: usize) -> io::Result<Option<Vec<u8>>> {
    let b = src.read_at(offset, len)?;
    Ok((b.len() == len).then_some(b))
}

/// Состав архива по его томам (по порядку). Ошибка — только когда читать нечего
/// (неизвестный формат, сбой источника); нарушения целостности уходят в `problems`.
pub fn list(volumes: &mut [&mut dyn RangeSource]) -> Result<Listing, String> {
    let first = volumes.first_mut().ok_or("нет томов")?;
    let head = first.read_at(0, 8).map_err(|e| e.to_string())?;
    match format_of(&head) {
        Some("rar5") => rar5(volumes),
        Some("rar4") => rar4(volumes),
        Some("zip") => zip(&mut *volumes[0]),
        Some("7z") => sevenz(&mut *volumes[0]),
        _ => Err("Файл не похож на архив RAR, ZIP или 7z: сигнатура не совпадает.".into()),
    }
}

/// Сквозной файл: продолжение в следующем томе добавляется к той же записи.
fn add_part(entries: &mut Vec<Entry>, mut entry: Entry, continued: bool) {
    if continued {
        if let Some(last) = entries.iter_mut().rev().find(|e| e.name == entry.name) {
            last.packed += entry.packed;
            last.size = last.size.max(entry.size);
            last.segments.append(&mut entry.segments);
            if entry.crc32.is_some() {
                last.crc32 = entry.crc32;
            }
            last.encrypted |= entry.encrypted;
            return;
        }
    }
    entries.push(entry);
}

/// Проверка стыка томов: файл, ушедший за конец тома, должен продолжиться в начале следующего.
struct Stitch {
    pending: Option<String>,
}

impl Stitch {
    fn file(&mut self, l: &mut Listing, volume: usize, name: &str, before: bool, after: bool) {
        match (&self.pending, before) {
            (Some(p), true) if p == name => {}
            (Some(p), _) => {
                l.problems.push(format!("Том {}: файл «{p}» не продолжается в этом томе — тома из разных архивов или пропущен том.", volume + 1));
            }
            (None, true) if volume > 0 => {
                l.problems.push(format!("Том {}: начинается с продолжения «{name}», которого нет в предыдущем томе.", volume + 1));
            }
            _ => {}
        }
        self.pending = after.then(|| name.to_string());
    }
}

// ------------------------------------------------------------------ RAR 5

fn rar5(volumes: &mut [&mut dyn RangeSource]) -> Result<Listing, String> {
    let mut l = Listing { format: "rar5".into(), complete: true, ..Default::default() };
    let mut stitch = Stitch { pending: None };
    let count = volumes.len();
    for (vi, src) in volumes.iter_mut().enumerate() {
        let size = src.size();
        let head = src.read_at(0, 8).map_err(|e| e.to_string())?;
        if !head.starts_with(RAR5_SIG) {
            l.problems.push(format!("Том {}: не RAR 5 (сигнатура не совпадает).", vi + 1));
            l.complete = false;
            break;
        }
        l.volumes = vi + 1;
        let mut off = 8u64;
        let mut ended = false;
        let mut more = false;
        while off < size {
            if l.entries.len() >= MAX_ENTRIES {
                l.problems.push(format!("В архиве больше {MAX_ENTRIES} записей: прочитаны первые."));
                l.complete = false;
                return Ok(l);
            }
            let Some(start) = read_exact(&mut **src, off, 7.min((size - off) as usize)).map_err(|e| e.to_string())? else { break };
            let mut p = 4usize;
            let Some(header_size) = vint(&start, &mut p) else {
                l.problems.push(format!("Том {}: повреждён заголовок по смещению {off}.", vi + 1));
                l.complete = false;
                break;
            };
            if header_size == 0 || header_size > MAX_RAR5_HEADER {
                l.problems.push(format!("Том {}: неверный размер заголовка по смещению {off}.", vi + 1));
                l.complete = false;
                break;
            }
            let total = p as u64 + header_size;
            if off + total > size {
                l.problems.push(format!("Том {}: обрывается посреди заголовка — файл загружен не полностью.", vi + 1));
                l.complete = false;
                break;
            }
            let Some(h) = read_exact(&mut **src, off, total as usize).map_err(|e| e.to_string())? else { break };
            let stored_crc = u32le(&h, 0).unwrap_or(0);
            if crc32(&h[4..]) != stored_crc {
                l.problems.push(format!("Том {}: контрольная сумма заголовка по смещению {off} не совпадает — данные повреждены.", vi + 1));
                l.complete = false;
                break;
            }
            let mut q = p;
            let kind = vint(&h, &mut q).unwrap_or(0);
            let flags = vint(&h, &mut q).unwrap_or(0);
            let extra_size = if flags & 0x0001 != 0 { vint(&h, &mut q).unwrap_or(0) } else { 0 };
            let data_size = if flags & 0x0002 != 0 { vint(&h, &mut q).unwrap_or(0) } else { 0 };
            let data_off = off + total;
            if data_off + data_size > size {
                l.problems.push(format!("Том {}: данные обрываются — файл загружен не полностью или повреждён.", vi + 1));
                l.complete = false;
            }
            let split_before = flags & 0x0008 != 0;
            let split_after = flags & 0x0010 != 0;
            match kind {
                1 => {
                    let arc = vint(&h, &mut q).unwrap_or(0);
                    l.solid |= arc & 0x0004 != 0;
                    let number = if arc & 0x0002 != 0 { vint(&h, &mut q).unwrap_or(0) as usize } else { 0 };
                    if number != vi {
                        l.problems.push(format!("Том {} по содержимому — том №{}: тома перепутаны или пропущены.", vi + 1, number + 1));
                    }
                }
                4 => {
                    l.encrypted_headers = true;
                    l.complete = false;
                    return Ok(l);
                }
                2 => {
                    let file_flags = vint(&h, &mut q).unwrap_or(0);
                    let unpacked = vint(&h, &mut q).unwrap_or(0);
                    let _attrs = vint(&h, &mut q);
                    if file_flags & 0x0002 != 0 {
                        q += 4;
                    }
                    let crc = if file_flags & 0x0004 != 0 {
                        let c = u32le(&h, q);
                        q += 4;
                        c
                    } else {
                        None
                    };
                    let compression = vint(&h, &mut q).unwrap_or(0);
                    let _host = vint(&h, &mut q);
                    let name_len = vint(&h, &mut q).unwrap_or(0) as usize;
                    let name = h.get(q..q + name_len).map(|n| String::from_utf8_lossy(n).replace('\\', "/")).unwrap_or_default();
                    // Дополнительные записи — в конце заголовка
                    let mut encrypted = false;
                    let mut link = false;
                    let extra_start = h.len().saturating_sub(extra_size as usize);
                    let mut e = extra_start;
                    while e < h.len() {
                        let Some(rec_size) = vint(&h, &mut e) else { break };
                        let rec_end = e + rec_size as usize;
                        let mut t = e;
                        match vint(&h, &mut t) {
                            Some(1) => encrypted = true,
                            Some(5) => link = true,
                            _ => {}
                        }
                        e = rec_end;
                    }
                    let stored = (compression >> 7) & 0x7 == 0;
                    let is_dir = file_flags & 0x0001 != 0;
                    // Для всех частей сквозного файла, кроме последней, CRC — упакованных данных части
                    let crc = crc.filter(|_| !encrypted);
                    // У последней части сквозного файла CRC — всего файла, не части
                    let part_crc = if split_after || (stored && !split_before) { crc } else { None };
                    let segment = Segment { volume: vi, offset: data_off, len: data_size, crc32: part_crc };
                    let entry = Entry {
                        name: name.clone(),
                        size: unpacked,
                        packed: data_size,
                        is_dir,
                        stored,
                        encrypted,
                        link,
                        crc32: if split_after { None } else { crc },
                        segments: if data_size > 0 { vec![segment] } else { vec![] },
                        method: None,
                    };
                    if !is_dir {
                        stitch.file(&mut l, vi, &name, split_before, split_after);
                    }
                    add_part(&mut l.entries, entry, split_before);
                }
                5 => {
                    let end_flags = vint(&h, &mut q).unwrap_or(0);
                    more = end_flags & 0x0001 != 0;
                    ended = true;
                    break;
                }
                _ => {}
            }
            off = data_off + data_size;
        }
        if !ended {
            l.complete = false;
            if l.problems.is_empty() {
                l.problems.push(format!("Том {}: нет записи конца архива — файл загружен не полностью.", vi + 1));
            }
        }
        if vi + 1 == count && more {
            l.needs_next_volume = true;
        }
        if !more && vi + 1 < count {
            l.problems.push(format!("Том {} — последний в архиве, но за ним переданы ещё {}.", vi + 1, count - vi - 1));
            break;
        }
    }
    finish(&mut l, &stitch);
    Ok(l)
}

fn finish(l: &mut Listing, stitch: &Stitch) {
    if let Some(p) = &stitch.pending {
        l.needs_next_volume = true;
        if !l.problems.iter().any(|x| x.contains(p.as_str())) {
            l.problems.push(format!("Файл «{p}» продолжается в следующем томе, а его нет."));
        }
    }
    if l.needs_next_volume {
        l.complete = false;
        l.problems.push("Не хватает следующего тома: архив не закончен (часть ещё не загружена или потеряна).".into());
    }
}

// ------------------------------------------------------------------ RAR 1.5–4.x

/// Имя в Unicode из записи RAR 4 (флаг 0x200): ASCII-часть, ноль и сжатая UTF-16.
fn rar4_unicode_name(raw: &[u8]) -> String {
    let Some(zero) = raw.iter().position(|b| *b == 0) else { return String::from_utf8_lossy(raw).into_owned() };
    let name = &raw[..zero];
    let enc = &raw[zero + 1..];
    if enc.is_empty() {
        return String::from_utf8_lossy(name).into_owned();
    }
    let mut out: Vec<u16> = vec![];
    let (mut pos, high) = (1usize, enc[0] as u16);
    let (mut flags, mut bits) = (0u8, 0u32);
    let max = 4096;
    while pos < enc.len() && out.len() < max {
        if bits == 0 {
            flags = enc[pos];
            pos += 1;
            bits = 8;
        }
        match flags >> 6 {
            0 => {
                let Some(b) = enc.get(pos) else { break };
                out.push(*b as u16);
                pos += 1;
            }
            1 => {
                let Some(b) = enc.get(pos) else { break };
                out.push(*b as u16 + (high << 8));
                pos += 1;
            }
            2 => {
                let (Some(lo), Some(hi)) = (enc.get(pos), enc.get(pos + 1)) else { break };
                out.push(*lo as u16 | (*hi as u16) << 8);
                pos += 2;
            }
            _ => {
                let Some(len) = enc.get(pos).copied() else { break };
                pos += 1;
                if len & 0x80 != 0 {
                    let Some(correction) = enc.get(pos).copied() else { break };
                    pos += 1;
                    for _ in 0..(len & 0x7f) as usize + 2 {
                        let d = out.len();
                        let Some(b) = name.get(d) else { break };
                        out.push((b.wrapping_add(correction) as u16) + (high << 8));
                    }
                } else {
                    for _ in 0..len as usize + 2 {
                        let d = out.len();
                        let Some(b) = name.get(d) else { break };
                        out.push(*b as u16);
                    }
                }
            }
        }
        flags <<= 2;
        bits -= 2;
    }
    String::from_utf16_lossy(&out)
}

/// Имя без флага Unicode: UTF-8, если похоже, иначе кодовая страница DOS (866).
fn oem_name(raw: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(raw) {
        return s.to_string();
    }
    raw.iter().map(|b| cp866(*b)).collect()
}

fn cp866(b: u8) -> char {
    match b {
        0x00..=0x7f => b as char,
        0x80..=0xaf => char::from_u32(0x0410 + (b - 0x80) as u32).unwrap_or('?'),
        0xe0..=0xef => char::from_u32(0x0440 + (b - 0xe0) as u32).unwrap_or('?'),
        0xf0 => 'Ё',
        0xf1 => 'ё',
        _ => '_',
    }
}

fn rar4(volumes: &mut [&mut dyn RangeSource]) -> Result<Listing, String> {
    let mut l = Listing { format: "rar4".into(), complete: true, ..Default::default() };
    let mut stitch = Stitch { pending: None };
    let count = volumes.len();
    for (vi, src) in volumes.iter_mut().enumerate() {
        let size = src.size();
        let head = src.read_at(0, 7).map_err(|e| e.to_string())?;
        if !head.starts_with(RAR4_SIG) {
            l.problems.push(format!("Том {}: не RAR 4 (сигнатура не совпадает).", vi + 1));
            l.complete = false;
            break;
        }
        l.volumes = vi + 1;
        let mut off = 7u64;
        let mut ended = false;
        let mut more = false;
        let mut first_volume_flag = None;
        while off + 7 <= size {
            if l.entries.len() >= MAX_ENTRIES {
                l.problems.push(format!("В архиве больше {MAX_ENTRIES} записей: прочитаны первые."));
                l.complete = false;
                return Ok(l);
            }
            let Some(base) = read_exact(&mut **src, off, 7).map_err(|e| e.to_string())? else { break };
            let head_crc = u16le(&base, 0).unwrap_or(0);
            let kind = base[2];
            let flags = u16le(&base, 3).unwrap_or(0);
            let head_size = u16le(&base, 5).unwrap_or(0) as u64;
            if head_size < 7 || off + head_size > size {
                l.problems.push(format!("Том {}: повреждён или оборван заголовок по смещению {off}.", vi + 1));
                l.complete = false;
                break;
            }
            let Some(h) = read_exact(&mut **src, off, head_size as usize).map_err(|e| e.to_string())? else { break };
            if matches!(kind, 0x73 | 0x74 | 0x7a) && (crc32(&h[2..]) & 0xffff) as u16 != head_crc {
                l.problems.push(format!("Том {}: контрольная сумма заголовка по смещению {off} не совпадает — данные повреждены.", vi + 1));
                l.complete = false;
                break;
            }
            let mut add_size = if flags & 0x8000 != 0 { u32le(&h, 7).unwrap_or(0) as u64 } else { 0 };
            match kind {
                0x73 => {
                    l.solid |= flags & 0x0008 != 0;
                    first_volume_flag = Some(flags);
                    if flags & 0x0080 != 0 {
                        l.encrypted_headers = true;
                        l.complete = false;
                        return Ok(l);
                    }
                }
                0x74 => {
                    let pack_low = u32le(&h, 7).unwrap_or(0) as u64;
                    let unp_low = u32le(&h, 11).unwrap_or(0) as u64;
                    let host = h.get(15).copied().unwrap_or(0);
                    let crc = u32le(&h, 16);
                    let unp_ver = h.get(24).copied().unwrap_or(0);
                    let method = h.get(25).copied().unwrap_or(0);
                    let name_size = u16le(&h, 26).unwrap_or(0) as usize;
                    let attr = u32le(&h, 28).unwrap_or(0);
                    let mut p = 32usize;
                    let (mut pack, mut unp) = (pack_low, unp_low);
                    if flags & 0x0100 != 0 {
                        pack |= (u32le(&h, 32).unwrap_or(0) as u64) << 32;
                        unp |= (u32le(&h, 36).unwrap_or(0) as u64) << 32;
                        p = 40;
                    }
                    let raw = h.get(p..p + name_size).unwrap_or(&[]);
                    let name = if flags & 0x0200 != 0 { rar4_unicode_name(raw) } else { oem_name(raw) }.replace('\\', "/");
                    let split_before = flags & 0x0001 != 0;
                    let split_after = flags & 0x0002 != 0;
                    let encrypted = flags & 0x0004 != 0;
                    let is_dir = flags & 0x00e0 == 0x00e0;
                    let stored = method == 0x30;
                    let link = host == 3 && attr & 0xf000 == 0xa000;
                    let data_off = off + head_size;
                    if data_off + pack > size {
                        l.problems.push(format!("Том {}: данные обрываются — файл загружен не полностью или повреждён.", vi + 1));
                        l.complete = false;
                    }
                    // CRC упакованной части есть с версии 2.0, «пустой» — 0xFFFFFFFF
                    let part_crc = crc.filter(|c| split_after && unp_ver >= 20 && *c != 0xffff_ffff && !encrypted);
                    let whole = if stored && !split_before && !encrypted { crc } else { None };
                    let segment = Segment { volume: vi, offset: data_off, len: pack, crc32: if split_after { part_crc } else { whole } };
                    let entry = Entry {
                        name: name.clone(),
                        size: unp,
                        packed: pack,
                        is_dir,
                        stored,
                        encrypted,
                        link,
                        crc32: if split_after || encrypted { None } else { crc },
                        segments: if pack > 0 { vec![segment] } else { vec![] },
                        method: None,
                    };
                    if !is_dir {
                        stitch.file(&mut l, vi, &name, split_before, split_after);
                    }
                    add_part(&mut l.entries, entry, split_before);
                    add_size = pack;
                }
                0x7b => {
                    more = flags & 0x0001 != 0;
                    if flags & 0x0008 != 0 {
                        let at = 7 + if flags & 0x0002 != 0 { 4 } else { 0 };
                        if let Some(n) = u16le(&h, at) {
                            if n as usize != vi {
                                l.problems.push(format!("Том {} по содержимому — том №{}: тома перепутаны или пропущены.", vi + 1, n + 1));
                            }
                        }
                    }
                    ended = true;
                    break;
                }
                _ => {}
            }
            off += head_size + add_size;
        }
        // Флаг «первый том» есть только у томов новой схемы именования (partN): если он снят
        // у первого переданного тома — начало набора потеряно
        if vi == 0 && first_volume_flag.is_some_and(|f| f & 0x0001 != 0 && f & 0x0010 != 0 && f & 0x0100 == 0) {
            l.problems.push("Первый том набора не найден: архив начинается с середины.".into());
        }
        if !ended {
            // Старые архивы (RAR до 3.0) могли не писать конец архива: тогда опираемся на флаги файлов
            if off < size {
                l.complete = false;
            }
            more = stitch.pending.is_some();
        }
        if vi + 1 == count && more {
            l.needs_next_volume = true;
        }
        if !more && vi + 1 < count {
            l.problems.push(format!("Том {} — последний в архиве, но за ним переданы ещё {}.", vi + 1, count - vi - 1));
            break;
        }
    }
    finish(&mut l, &stitch);
    Ok(l)
}

// ------------------------------------------------------------------ ZIP

fn zip(src: &mut dyn RangeSource) -> Result<Listing, String> {
    let mut l = Listing { format: "zip".into(), volumes: 1, ..Default::default() };
    let size = src.size();
    if size < 22 {
        l.problems.push("ZIP обрывается: нет каталога в конце файла.".into());
        return Ok(l);
    }
    let tail_len = size.min(65_557) as usize;
    let tail_start = size - tail_len as u64;
    let tail = src.read_at(tail_start, tail_len).map_err(|e| e.to_string())?;
    let Some(eocd) = (0..tail.len().saturating_sub(21)).rev().find(|&i| tail[i..i + 4] == [0x50, 0x4b, 0x05, 0x06]) else {
        l.problems.push("ZIP обрывается или повреждён: не найден конец каталога (файл загружен не полностью?).".into());
        return Ok(l);
    };
    let disk = u16le(&tail, eocd + 4).unwrap_or(0);
    let mut total = u16le(&tail, eocd + 10).unwrap_or(0) as u64;
    let mut cd_size = u32le(&tail, eocd + 12).unwrap_or(0) as u64;
    let mut cd_off = u32le(&tail, eocd + 16).unwrap_or(0) as u64;
    if disk != 0 {
        l.problems.push("Многотомный ZIP (.z01…): такие архивы не поддерживаются.".into());
        return Ok(l);
    }
    if total == 0xffff || cd_size == 0xffff_ffff || cd_off == 0xffff_ffff {
        // ZIP64: указатель на свою запись конца каталога — за 20 байт до обычной
        let loc = eocd.checked_sub(20).filter(|&i| tail[i..i + 4] == [0x50, 0x4b, 0x06, 0x07]);
        let Some(loc) = loc else {
            l.problems.push("ZIP64 без указателя на каталог — архив повреждён.".into());
            return Ok(l);
        };
        let rec_off = u64le(&tail, loc + 8).unwrap_or(u64::MAX);
        let Some(rec) = read_exact(src, rec_off, 56).map_err(|e| e.to_string())?.filter(|r| r[0..4] == [0x50, 0x4b, 0x06, 0x06]) else {
            l.problems.push("ZIP64: запись конца каталога не найдена — архив повреждён.".into());
            return Ok(l);
        };
        total = u64le(&rec, 32).unwrap_or(0);
        cd_size = u64le(&rec, 40).unwrap_or(0);
        cd_off = u64le(&rec, 48).unwrap_or(0);
    }
    if cd_off + cd_size > size {
        l.problems.push("ZIP: каталог указывает за конец файла — архив оборван или повреждён.".into());
        return Ok(l);
    }
    if cd_size > MAX_ZIP_DIRECTORY {
        l.problems.push("ZIP: каталог слишком большой, состав не читается.".into());
        return Ok(l);
    }
    let cd = read_exact(src, cd_off, cd_size as usize).map_err(|e| e.to_string())?.ok_or("каталог ZIP не прочитан")?;
    let mut p = 0usize;
    while (l.entries.len() as u64) < total && p + 46 <= cd.len() {
        if cd[p..p + 4] != [0x50, 0x4b, 0x01, 0x02] {
            l.problems.push("ZIP: запись каталога повреждена.".into());
            return Ok(l);
        }
        let made = u16le(&cd, p + 4).unwrap_or(0);
        let gp = u16le(&cd, p + 8).unwrap_or(0);
        let method = u16le(&cd, p + 10).unwrap_or(0);
        let crc = u32le(&cd, p + 16);
        let mut csize = u32le(&cd, p + 20).unwrap_or(0) as u64;
        let mut usize_ = u32le(&cd, p + 24).unwrap_or(0) as u64;
        let nlen = u16le(&cd, p + 28).unwrap_or(0) as usize;
        let xlen = u16le(&cd, p + 30).unwrap_or(0) as usize;
        let clen = u16le(&cd, p + 32).unwrap_or(0) as usize;
        let eattr = u32le(&cd, p + 38).unwrap_or(0);
        let mut lho = u32le(&cd, p + 42).unwrap_or(0) as u64;
        let raw = cd.get(p + 46..p + 46 + nlen).unwrap_or(&[]);
        let extra = cd.get(p + 46 + nlen..p + 46 + nlen + xlen).unwrap_or(&[]);
        let mut name = if gp & 0x0800 != 0 { String::from_utf8_lossy(raw).into_owned() } else { oem_name(raw) };
        // Дополнительные поля: размеры ZIP64 и имя в UTF-8 (Info-ZIP)
        let mut x = 0usize;
        while x + 4 <= extra.len() {
            let id = u16le(extra, x).unwrap_or(0);
            let len = u16le(extra, x + 2).unwrap_or(0) as usize;
            let body = extra.get(x + 4..x + 4 + len).unwrap_or(&[]);
            if id == 0x0001 {
                let mut q = 0;
                if usize_ == 0xffff_ffff {
                    usize_ = u64le(body, q).unwrap_or(usize_);
                    q += 8;
                }
                if csize == 0xffff_ffff {
                    csize = u64le(body, q).unwrap_or(csize);
                    q += 8;
                }
                if lho == 0xffff_ffff {
                    lho = u64le(body, q).unwrap_or(lho);
                }
            } else if id == 0x7075 && body.len() > 5 {
                if let Ok(s) = std::str::from_utf8(&body[5..]) {
                    name = s.to_string();
                }
            }
            x += 4 + len;
        }
        let host = made >> 8;
        l.entries.push(Entry {
            name: name.replace('\\', "/"),
            size: usize_,
            packed: csize,
            is_dir: name.ends_with('/') || name.ends_with('\\'),
            stored: method == 0,
            encrypted: gp & 0x0001 != 0,
            link: host == 3 && (eattr >> 16) & 0xf000 == 0xa000,
            crc32: crc,
            segments: vec![Segment { volume: 0, offset: lho, len: csize, crc32: None }],
            method: Some(method),
        });
        p += 46 + nlen + xlen + clen;
        if l.entries.len() >= MAX_ENTRIES {
            l.problems.push(format!("В архиве больше {MAX_ENTRIES} записей: прочитаны первые."));
            return Ok(l);
        }
    }
    l.complete = l.entries.len() as u64 == total;
    if !l.complete {
        l.problems.push("ZIP: в каталоге меньше записей, чем заявлено — архив повреждён.".into());
    }
    Ok(l)
}

// ------------------------------------------------------------------ 7z

/// `Read + Seek` поверх `RangeSource` для библиотек, которым нужен поток.
pub struct SeekReader<'a> {
    src: &'a mut dyn RangeSource,
    pos: u64,
}

impl<'a> SeekReader<'a> {
    pub fn new(src: &'a mut dyn RangeSource) -> SeekReader<'a> {
        SeekReader { src, pos: 0 }
    }
}

impl io::Read for SeekReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let data = self.src.read_at(self.pos, buf.len())?;
        buf[..data.len()].copy_from_slice(&data);
        self.pos += data.len() as u64;
        Ok(data.len())
    }
}

impl io::Seek for SeekReader<'_> {
    fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
        let size = self.src.size() as i128;
        let next = match to {
            io::SeekFrom::Start(n) => n as i128,
            io::SeekFrom::End(n) => size + n as i128,
            io::SeekFrom::Current(n) => self.pos as i128 + n as i128,
        };
        if next < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before start"));
        }
        self.pos = next as u64;
        Ok(self.pos)
    }
}

fn sevenz(src: &mut dyn RangeSource) -> Result<Listing, String> {
    let mut l = Listing { format: "7z".into(), volumes: 1, ..Default::default() };
    let mut reader = SeekReader::new(src);
    match sevenz_rust2::Archive::read(&mut reader, &sevenz_rust2::Password::empty()) {
        Ok(a) => {
            l.solid = a.is_solid;
            for (i, f) in a.files.iter().enumerate().take(MAX_ENTRIES) {
                l.entries.push(Entry {
                    name: f.name.replace('\\', "/"),
                    size: f.size,
                    packed: f.compressed_size,
                    is_dir: f.is_directory,
                    stored: false,
                    encrypted: a.is_file_encrypted(i),
                    // FILE_ATTRIBUTE_REPARSE_POINT
                    link: f.has_windows_attributes && f.windows_attributes & 0x400 != 0,
                    crc32: f.has_crc.then_some(f.crc as u32),
                    segments: vec![],
                    method: None,
                });
            }
            l.complete = a.files.len() <= MAX_ENTRIES;
        }
        Err(e) => {
            let text = e.to_string();
            if text.to_lowercase().contains("password") {
                l.encrypted_headers = true;
            } else {
                l.problems.push(format!("Заголовок 7z не прочитан: {text}"));
            }
        }
    }
    Ok(l)
}

/// Файл внутри архива как отдельный источник: куски его упакованных данных по томам.
/// Имеет смысл для несжатых записей — тогда это байты самого файла.
pub struct EntrySource<'a, 'b> {
    pub volumes: &'a mut [&'b mut dyn RangeSource],
    pub segments: Vec<Segment>,
}

impl RangeSource for EntrySource<'_, '_> {
    fn size(&self) -> u64 {
        self.segments.iter().map(|s| s.len).sum()
    }
    fn read_at(&mut self, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        let mut out = Vec::with_capacity(len);
        let mut base = 0u64;
        let (mut want_from, want_to) = (offset, offset + len as u64);
        for s in &self.segments {
            let (a, b) = (base, base + s.len);
            base = b;
            if want_from >= b || want_to <= a || want_from >= want_to {
                continue;
            }
            let from = want_from.max(a);
            let to = want_to.min(b);
            let src = self.volumes.get_mut(s.volume).ok_or_else(|| io::Error::other("нет тома"))?;
            let chunk = src.read_at(s.offset + (from - a), (to - from) as usize)?;
            let short = chunk.len() < (to - from) as usize;
            out.extend_from_slice(&chunk);
            want_from = from + chunk.len() as u64;
            if short {
                break;
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Vec<u8> {
        let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let p = base.join("tests/fixtures/archives").join(name);
        std::fs::read(&p).or_else(|_| std::fs::read(base.join("../../vendor/unrar/data").join(name))).unwrap_or_else(|e| panic!("{name}: {e}"))
    }

    fn listing(names: &[&str]) -> Listing {
        let mut srcs: Vec<MemSource> = names.iter().map(|n| MemSource(fixture(n))).collect();
        let mut refs: Vec<&mut dyn RangeSource> = srcs.iter_mut().map(|s| s as &mut dyn RangeSource).collect();
        list(&mut refs).unwrap()
    }

    #[test]
    fn rar5_compressed_plugin() {
        let l = listing(&["plugin5.rar"]);
        assert_eq!((l.format.as_str(), l.complete, l.volumes), ("rar5", true, 1), "{l:?}");
        assert!(l.problems.is_empty(), "{:?}", l.problems);
        let files: Vec<(&str, u64)> = l.files().map(|e| (e.name.as_str(), e.size)).collect();
        assert!(files.contains(&("Plugin/Effect.aex", 30000)), "{files:?}");
        assert!(files.contains(&("Presets/Glow.ffx", 2000)), "{files:?}");
        assert!(files.iter().any(|(n, _)| *n == "Plugin/readme.txt"));
        let aex = l.files().find(|e| e.name.ends_with(".aex")).unwrap();
        assert!(aex.crc32.is_some() && !aex.encrypted && !aex.link);
    }

    #[test]
    fn rar5_multi_volume_stored_and_crc_of_parts() {
        let l = listing(&["multi5.part1.rar", "multi5.part2.rar", "multi5.part3.rar"]);
        assert!(l.complete && l.problems.is_empty() && !l.needs_next_volume, "{l:?}");
        assert_eq!(l.volumes, 3);
        let exe = l.files().find(|e| e.name == "App/setup.exe").expect("setup.exe");
        assert!(exe.stored);
        assert!(exe.segments.len() >= 3, "файл идёт через все тома: {:?}", exe.segments);
        assert_eq!(exe.segments.iter().map(|s| s.len).sum::<u64>(), exe.size);
        // CRC частей (кроме последней) и CRC всего файла сходятся с данными, собранными по кускам
        let mut vols: Vec<MemSource> = ["multi5.part1.rar", "multi5.part2.rar", "multi5.part3.rar"].iter().map(|n| MemSource(fixture(n))).collect();
        let mut whole = vec![];
        for s in &exe.segments {
            let part = vols[s.volume].read_at(s.offset, s.len as usize).unwrap();
            if let Some(c) = s.crc32 {
                assert_eq!(crc32fast::hash(&part), c, "CRC части в томе {}", s.volume + 1);
            }
            whole.extend_from_slice(&part);
        }
        assert_eq!(crc32fast::hash(&whole), exe.crc32.unwrap(), "CRC файла");
        assert_eq!(&whole[..2], b"MZ");
        // Тот же файл через EntrySource
        let mut refs: Vec<&mut dyn RangeSource> = vols.iter_mut().map(|s| s as &mut dyn RangeSource).collect();
        let mut es = EntrySource { volumes: &mut refs, segments: exe.segments.clone() };
        assert_eq!(es.size(), exe.size);
        let mid = es.read_at(102_000, 5000).unwrap();
        assert_eq!(mid, whole[102_000..107_000].to_vec(), "чтение через границу томов");
    }

    #[test]
    fn missing_reordered_and_truncated_volumes() {
        // Нет последнего тома
        let l = listing(&["multi5.part1.rar", "multi5.part2.rar"]);
        assert!(l.needs_next_volume && !l.complete, "{l:?}");
        // Пропущен средний: файл не продолжается, номер тома не тот
        let l = listing(&["multi5.part1.rar", "multi5.part3.rar"]);
        assert!(l.problems.iter().any(|p| p.contains("перепутаны") || p.contains("не продолжается")), "{:?}", l.problems);
        // Обрезанный том (частично загруженный файл)
        let mut cut = fixture("multi5.part3.rar");
        cut.truncate(50_000);
        let mut a = MemSource(fixture("multi5.part1.rar"));
        let mut b = MemSource(fixture("multi5.part2.rar"));
        let mut c = MemSource(cut);
        let mut refs: Vec<&mut dyn RangeSource> = vec![&mut a, &mut b, &mut c];
        let l = list(&mut refs).unwrap();
        assert!(!l.complete && l.problems.iter().any(|p| p.contains("не полностью") || p.contains("обрыва")), "{:?}", l.problems);
        // Испорченный заголовок
        let mut bad = fixture("plugin5.rar");
        bad[20] ^= 0x55;
        let mut s = MemSource(bad);
        let l = list(&mut [&mut s as &mut dyn RangeSource]).unwrap();
        assert!(l.problems.iter().any(|p| p.contains("контрольная сумма")), "{:?}", l.problems);
    }

    #[test]
    fn encrypted_archives() {
        let l = listing(&["locked.rar"]);
        assert!(l.encrypted_headers && l.entries.is_empty(), "{l:?}");
        let l = listing(&["pass.rar"]);
        assert!(!l.encrypted_headers);
        assert!(l.files().all(|e| e.encrypted) && l.files().count() >= 2, "{l:?}");
    }

    #[test]
    fn rar4_real_archives() {
        // Архивы из тестов крейта unrar (созданы WinRAR в формате 2.9)
        let l = listing(&["version.rar"]);
        assert_eq!(l.format, "rar4");
        let v = l.files().next().unwrap();
        assert_eq!((v.name.as_str(), v.size, v.crc32), ("VERSION", 11, Some(0xC67DF345)), "{l:?}");
        assert!(l.complete, "{l:?}");
        // Первый том без второго: файлы на месте, нехватка тома видна
        let l = listing(&["archive.part1.rar"]);
        assert!(l.files().any(|e| e.name == "build.rs" && e.size == 2396 && e.crc32 == Some(0x84458348)), "{l:?}");
        assert!(l.files().any(|e| e.name == "examples/lister.rs"));
        assert!(l.needs_next_volume, "{l:?}");
        let l = listing(&["crypted.rar"]);
        assert!(l.files().any(|e| e.name == ".gitignore" && e.encrypted), "{l:?}");
    }

    #[test]
    fn rar4_unicode_names() {
        // «Тест.txt»: ASCII-часть + сжатая UTF-16 (старший байт 0x04, флаги 01 — байт+старший)
        let mut raw = b"?????.txt".to_vec();
        raw.push(0);
        raw.extend_from_slice(&[0x04, 0b0101_0101, 0x22, 0x35, 0x41, 0x42, 0b0000_0000, b'.', b't', b'x', b't']);
        assert_eq!(rar4_unicode_name(&raw), "Тест.txt");
        assert_eq!(oem_name(&[0x8f, 0xe0, 0xa8, 0xa2, 0xa5, 0xe2]), "Привет");
    }

    #[test]
    fn zip_central_directory() {
        let l = listing(&["plugin.zip"]);
        assert_eq!((l.format.as_str(), l.complete), ("zip", true), "{l:?}");
        assert!(l.files().any(|e| e.name == "Plugin/Effect.aex" && e.size == 30000), "{l:?}");
        assert!(l.files().any(|e| e.name.ends_with("Документация.txt")), "{:?}", l.entries);
        let l = listing(&["stored.zip"]);
        let exe = l.files().next().unwrap();
        assert!(exe.stored && exe.name.ends_with("setup.exe"), "{l:?}");
        // Оборванный ZIP: конца каталога нет
        let mut cut = fixture("plugin.zip");
        cut.truncate(cut.len() - 200);
        let mut s = MemSource(cut);
        let l = list(&mut [&mut s as &mut dyn RangeSource]).unwrap();
        assert!(!l.complete && !l.problems.is_empty());
    }

    #[test]
    fn not_an_archive() {
        let mut s = MemSource(b"MZ\x90\x00 not an archive".to_vec());
        assert!(list(&mut [&mut s as &mut dyn RangeSource]).is_err());
    }
}
