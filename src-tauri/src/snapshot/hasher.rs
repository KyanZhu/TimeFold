use crate::AppError;
use sha2::{Digest, Sha256};
use std::io::{self, Read};

pub fn hash_file(path: &std::path::Path) -> io::Result<String> {
    hash_until(path, &|| false)
}

pub(crate) fn checkpoint(cancelled: &impl Fn() -> bool) -> io::Result<()> {
    if cancelled() {
        return Err(io::Error::other("Folder scan stopped"));
    }
    Ok(())
}

pub(crate) fn hash_until(
    path: &std::path::Path,
    cancelled: &impl Fn() -> bool,
) -> io::Result<String> {
    digest_until(std::fs::File::open(path)?, None, cancelled)
}

pub(crate) fn read_until(
    path: &std::path::Path,
    cancelled: &impl Fn() -> bool,
) -> Result<(Vec<u8>, String), AppError> {
    let mut bytes = Vec::new();
    let hash = digest_until(std::fs::File::open(path)?, Some(&mut bytes), cancelled)?;
    Ok((bytes, hash))
}

pub(crate) fn digest_until(
    mut input: impl Read,
    mut copy: Option<&mut Vec<u8>>,
    cancelled: &impl Fn() -> bool,
) -> io::Result<String> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 65536];
    loop {
        checkpoint(cancelled)?;
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        if let Some(ref mut bytes) = copy {
            bytes.extend_from_slice(&buf[..n]);
        }
    }
    Ok(hex::encode(hasher.finalize()))
}
