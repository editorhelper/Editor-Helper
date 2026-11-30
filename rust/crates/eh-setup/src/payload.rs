//! Формат payload (тот же, что у C# `LzmaPayload.cs`, несмотря на имя — Deflate):
//! `"EHP1"` и дальше raw Deflate-поток записей `varint(длина пути) путь(UTF-8)
//! varint(размер) байты…`, конец — путь нулевой длины. C#-дистрибутивы читаются
//! этим кодом, и наоборот.

use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::Path;

use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::Compression;

use crate::path_safe;

const MAGIC: &[u8; 4] = b"EHP1";
const DAMAGED: &str = "Файл payload повреждён или собран другой версией упаковщика.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub path: String,
    pub size: u64,
}

/// Упаковка папки (файлы по алфавиту без учёта регистра, как у C#).
pub fn pack(source: &Path, archive: &Path) -> io::Result<Vec<Entry>> {
    let mut files = vec![];
    collect(source, source, &mut files)?;
    files.sort_by_key(|(rel, _)| rel.to_lowercase());
    let out = BufWriter::new(File::create(archive)?);
    let mut out = out;
    out.write_all(MAGIC)?;
    let mut deflate = DeflateEncoder::new(out, Compression::best());
    let mut entries = vec![];
    for (rel, full) in files {
        let size = std::fs::metadata(&full)?.len();
        write_varint(&mut deflate, rel.len() as u64)?;
        deflate.write_all(rel.as_bytes())?;
        write_varint(&mut deflate, size)?;
        let copied = io::copy(&mut File::open(&full)?, &mut deflate)?;
        if copied != size {
            return Err(io::Error::other(format!("{rel}: файл изменился во время упаковки")));
        }
        entries.push(Entry { path: rel, size });
    }
    write_varint(&mut deflate, 0)?;
    deflate.finish()?.flush()?;
    Ok(entries)
}

fn collect(root: &Path, dir: &Path, out: &mut Vec<(String, std::path::PathBuf)>) -> io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            collect(root, &path, out)?;
        } else {
            let rel = path.strip_prefix(root).map_err(io::Error::other)?.to_string_lossy().replace('\\', "/");
            out.push((rel, path));
        }
    }
    Ok(())
}

/// Распаковка в папку; `on_file` — для прогресса. Пути проверяются на выход за корень.
pub fn extract(archive: impl Read, destination: &Path, mut on_file: impl FnMut(&Entry)) -> io::Result<Vec<Entry>> {
    let mut entries = vec![];
    read(archive, |entry, data| {
        let target = path_safe::combine(destination, &entry.path).map_err(io::Error::other)?;
        if let Some(dir) = target.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut file = BufWriter::new(File::create(&target)?);
        copy_exactly(data, &mut file, entry.size)?;
        file.flush()?;
        on_file(&entry);
        entries.push(entry);
        Ok(())
    })?;
    Ok(entries)
}

/// Чтение архива целиком без записи на диск: заодно проверка, что он цел до конца.
pub fn list(archive: impl Read) -> io::Result<Vec<Entry>> {
    let mut entries = vec![];
    read(archive, |entry, data| {
        copy_exactly(data, &mut io::sink(), entry.size)?;
        entries.push(entry);
        Ok(())
    })?;
    Ok(entries)
}

pub fn extract_file(archive: &Path, destination: &Path) -> io::Result<Vec<Entry>> {
    extract(BufReader::new(File::open(archive)?), destination, |_| {})
}

fn read(mut archive: impl Read, mut on_file: impl FnMut(Entry, &mut dyn Read) -> io::Result<()>) -> io::Result<()> {
    let mut magic = [0u8; 4];
    archive.read_exact(&mut magic).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, DAMAGED))?;
    if &magic != MAGIC {
        return Err(io::Error::new(io::ErrorKind::InvalidData, DAMAGED));
    }
    let mut deflate = DeflateDecoder::new(archive);
    loop {
        let len = read_varint(&mut deflate)?;
        if len == 0 {
            return Ok(());
        }
        if len > 4096 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Повреждён путь в payload."));
        }
        let mut path = vec![0u8; len as usize];
        deflate.read_exact(&mut path).map_err(truncated)?;
        let path = String::from_utf8(path).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Повреждён путь в payload."))?;
        let size = read_varint(&mut deflate)?;
        on_file(Entry { path, size }, &mut deflate)?;
    }
}

fn truncated(_: io::Error) -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "Payload обрезан.")
}

fn copy_exactly(from: &mut dyn Read, to: &mut dyn Write, size: u64) -> io::Result<()> {
    let copied = io::copy(&mut from.take(size), to)?;
    if copied != size {
        return Err(truncated(io::ErrorKind::UnexpectedEof.into()));
    }
    Ok(())
}

fn read_varint(r: &mut impl Read) -> io::Result<u64> {
    let mut value = 0u64;
    let mut shift = 0;
    loop {
        let mut b = [0u8; 1];
        r.read_exact(&mut b).map_err(truncated)?;
        value |= u64::from(b[0] & 0x7F) << shift;
        if b[0] & 0x80 == 0 {
            return Ok(value);
        }
        shift += 7;
        if shift > 63 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Повреждён varint в payload."));
        }
    }
}

fn write_varint(w: &mut impl Write, mut v: u64) -> io::Result<()> {
    while v >= 0x80 {
        w.write_all(&[(v as u8) | 0x80])?;
        v >>= 7;
    }
    w.write_all(&[v as u8])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_damage() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(src.join("lib")).unwrap();
        std::fs::write(src.join("EditorHelper.exe"), vec![7u8; 300_000]).unwrap();
        std::fs::write(src.join("lib").join("Ёж.dll"), b"hedgehog").unwrap();
        std::fs::write(src.join("empty.txt"), b"").unwrap();
        let archive = dir.path().join("p.ehp");
        let packed = pack(&src, &archive).unwrap();
        assert_eq!(packed.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(), ["EditorHelper.exe", "empty.txt", "lib/Ёж.dll"]);

        let out = dir.path().join("out");
        let entries = extract_file(&archive, &out).unwrap();
        assert_eq!(entries, packed);
        assert_eq!(std::fs::read(out.join("lib").join("Ёж.dll")).unwrap(), b"hedgehog");
        assert_eq!(std::fs::read(out.join("EditorHelper.exe")).unwrap().len(), 300_000);

        let bytes = std::fs::read(&archive).unwrap();
        // Обрезанный архив и чужой формат — понятная ошибка, а не паника
        assert!(list(&bytes[..bytes.len() / 2]).is_err());
        assert!(list(&b"PK\x03\x04"[..]).is_err());
        assert!(list(&bytes[..]).is_ok());
    }

    #[test]
    fn path_escape_in_archive_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        // Архив с путём наружу собираем вручную
        let mut raw = vec![];
        {
            let mut d = DeflateEncoder::new(&mut raw, Compression::fast());
            let path = b"../evil.txt";
            write_varint(&mut d, path.len() as u64).unwrap();
            d.write_all(path).unwrap();
            write_varint(&mut d, 1).unwrap();
            d.write_all(b"x").unwrap();
            write_varint(&mut d, 0).unwrap();
            d.finish().unwrap();
        }
        let mut archive = MAGIC.to_vec();
        archive.extend(raw);
        let out = dir.path().join("out");
        assert!(extract(&archive[..], &out, |_| {}).is_err());
        assert!(!dir.path().join("evil.txt").exists());
    }
}
