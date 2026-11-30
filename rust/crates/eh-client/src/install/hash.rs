//! SHA-256 файла потоком: показывается пользователю перед запуском установщика.

use std::io::Read;
use std::path::Path;

use sha2::{Digest, Sha256};

/// (размер, sha256 строчными hex) или None, если файл не читается.
pub fn sha256_file(path: &Path) -> Option<(u64, String)> {
    let mut f = std::io::BufReader::new(std::fs::File::open(path).ok()?);
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut size = 0u64;
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        size += n as u64;
    }
    Some((size, hex::encode(hasher.finalize())))
}

#[cfg(test)]
mod tests {
    #[test]
    fn known_digest() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a");
        std::fs::write(&p, b"abc").unwrap();
        assert_eq!(super::sha256_file(&p).unwrap(), (3, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into()));
        assert!(super::sha256_file(&d.path().join("none")).is_none());
    }
}
