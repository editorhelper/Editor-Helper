//! Payload, вшитый в конец exe установщика (формат как у C# `EmbeddedPayload.cs`):
//! `[установщик][payload][i64 смещение][i64 длина][SHA-256 payload]["EHPAYLD1"]`.
//! Числа — little-endian. Дистрибутив — один файл; деинсталлятор — тот же exe без payload.

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

const MAGIC: &[u8; 8] = b"EHPAYLD1";
pub const TAIL_SIZE: u64 = 8 + 8 + 32 + 8;
pub const DAMAGED: &str = "Файл установщика повреждён или скачан не полностью. Скачайте его заново.";

#[derive(Debug, Clone)]
pub struct Location {
    pub file: PathBuf,
    pub offset: u64,
    pub length: u64,
    pub sha256: [u8; 32],
}

/// None — payload в этот exe не вшит. Хвост есть, но размеры не сходятся — ошибка
/// (файл повреждён или недокачан).
pub fn find(exe: &Path) -> io::Result<Option<Location>> {
    let mut f = match File::open(exe) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let len = f.metadata()?.len();
    if len < TAIL_SIZE {
        return Ok(None);
    }
    f.seek(SeekFrom::End(-(TAIL_SIZE as i64)))?;
    let mut tail = [0u8; TAIL_SIZE as usize];
    f.read_exact(&mut tail)?;
    if &tail[48..56] != MAGIC {
        return Ok(None);
    }
    let offset = i64::from_le_bytes(tail[0..8].try_into().unwrap());
    let length = i64::from_le_bytes(tail[8..16].try_into().unwrap());
    if offset <= 0 || length <= 0 || (offset as u64).checked_add(length as u64) != Some(len - TAIL_SIZE) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, DAMAGED));
    }
    Ok(Some(Location { file: exe.to_path_buf(), offset: offset as u64, length: length as u64, sha256: tail[16..48].try_into().unwrap() }))
}

/// Поток только с байтами payload.
pub fn open(loc: &Location) -> io::Result<impl Read> {
    let mut f = File::open(&loc.file)?;
    f.seek(SeekFrom::Start(loc.offset))?;
    Ok(BufReader::with_capacity(1 << 16, f).take(loc.length))
}

/// Сверка с суммой из хвоста: ловит порчу файла в любом месте.
pub fn verify_hash(loc: &Location) -> io::Result<()> {
    let mut hasher = Sha256::new();
    io::copy(&mut open(loc)?, &mut hasher)?;
    if hasher.finalize()[..] != loc.sha256[..] {
        return Err(io::Error::new(io::ErrorKind::InvalidData, DAMAGED));
    }
    Ok(())
}

/// Копия установщика без payload — это деинсталлятор (данные приложения ему не нужны).
pub fn copy_bare_installer(loc: &Location, destination: &Path) -> io::Result<()> {
    let mut src = File::open(&loc.file)?.take(loc.offset);
    let mut dst = File::create(destination)?;
    let copied = io::copy(&mut src, &mut dst)?;
    if copied != loc.offset {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, DAMAGED));
    }
    dst.flush()
}

/// Сборка дистрибутива: установщик + payload + хвост.
pub fn attach(setup_exe: &Path, payload: &Path, output: &Path) -> io::Result<()> {
    let mut out = File::create(output)?;
    let offset = io::copy(&mut File::open(setup_exe)?, &mut out)?;
    let mut hasher = Sha256::new();
    let mut reader = BufReader::new(File::open(payload)?);
    let mut length = 0u64;
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        out.write_all(&buf[..n])?;
        length += n as u64;
    }
    out.write_all(&(offset as i64).to_le_bytes())?;
    out.write_all(&(length as i64).to_le_bytes())?;
    out.write_all(&hasher.finalize())?;
    out.write_all(MAGIC)?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attach_find_verify_and_bare_copy() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("setup.exe");
        let payload = dir.path().join("payload.ehp");
        std::fs::write(&exe, b"MZ fake installer bytes").unwrap();
        std::fs::write(&payload, vec![42u8; 100_000]).unwrap();
        let out = dir.path().join("dist.exe");
        attach(&exe, &payload, &out).unwrap();

        assert!(find(&exe).unwrap().is_none(), "у голого exe хвоста нет");
        let loc = find(&out).unwrap().expect("хвост найден");
        assert_eq!((loc.offset, loc.length), (23, 100_000));
        verify_hash(&loc).unwrap();
        let mut data = vec![];
        open(&loc).unwrap().read_to_end(&mut data).unwrap();
        assert_eq!(data, vec![42u8; 100_000]);

        let bare = dir.path().join("bare.exe");
        copy_bare_installer(&loc, &bare).unwrap();
        assert_eq!(std::fs::read(&bare).unwrap(), b"MZ fake installer bytes");

        // Порча байта внутри payload — ловится суммой
        let mut bytes = std::fs::read(&out).unwrap();
        bytes[100] ^= 0xFF;
        std::fs::write(&out, &bytes).unwrap();
        assert!(verify_hash(&find(&out).unwrap().unwrap()).is_err());
        // Недокачанный файл: хвост пропал — payload «не вшит»; хвост цел, а середина
        // короче — ошибка размеров
        let cut = dir.path().join("cut.exe");
        std::fs::write(&cut, &bytes[..bytes.len() - 10]).unwrap();
        assert!(find(&cut).unwrap().is_none());
        let mut short = bytes[..1000].to_vec();
        short.extend_from_slice(&bytes[bytes.len() - TAIL_SIZE as usize..]);
        std::fs::write(&cut, &short).unwrap();
        assert!(find(&cut).is_err());
    }
}
