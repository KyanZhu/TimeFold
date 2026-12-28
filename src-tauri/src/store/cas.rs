use crate::{error::AppError, snapshot::hasher};
use sha2::{Digest, Sha256};
use std::path::PathBuf;

// The temporary file is private to one writer. Publication and the final
// existence check happen under the same DB mutex as GC and deduplication.
pub(crate) struct Staged {
    tmp: Option<PathBuf>,
    path: PathBuf,
    hash: String,
}

impl Drop for Staged {
    fn drop(&mut self) {
        if let Some(tmp) = &self.tmp {
            let _ = std::fs::remove_file(tmp);
        }
    }
}

pub struct CasStore {
    base: PathBuf,
    removals: std::sync::atomic::AtomicU64,
    library: Option<crate::storage::Library>,
}

impl CasStore {
    pub fn new(base: PathBuf) -> Self {
        Self {
            removals: Default::default(),
            base,
            library: None,
        }
    }

    pub(crate) fn managed(library: crate::storage::Library) -> Self {
        Self {
            removals: Default::default(),
            base: library.path.join("cas"),
            library: Some(library),
        }
    }

    pub(crate) fn belongs_to(&self, active: &crate::storage::Library) -> bool {
        self.library.as_ref() == Some(active)
    }

    pub(crate) fn check_library(&self) -> Result<(), AppError> {
        if let Some(library) = &self.library {
            library.check()?;
        }
        Ok(())
    }

    fn check(&self, hash: &str) -> Result<(), AppError> {
        self.check_library()?;
        if self.library.is_some() {
            if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(AppError::Other("invalid snapshot hash".into()));
            }
            crate::storage::paths::check_components(&self.blob_path(hash))?;
            crate::storage::paths::check_components(&self.blob_path_compressed(hash))?;
        }
        Ok(())
    }

    pub fn put(&self, data: &[u8]) -> Result<String, AppError> {
        self.put_with_compression(data, false)
    }

    pub fn put_with_compression(&self, data: &[u8], compress: bool) -> Result<String, AppError> {
        self.put_until(data, compress, &|| false)
    }

    pub(crate) fn put_until(
        &self,
        data: &[u8],
        compress: bool,
        cancelled: &impl Fn() -> bool,
    ) -> Result<String, AppError> {
        let hash = hasher::digest_until(data, None, cancelled)?;
        if let Some(staged) = self.stage(&hash, data, compress, cancelled)? {
            self.publish(staged)?;
        }
        Ok(hash)
    }

    pub(crate) fn publish(&self, mut staged: Staged) -> Result<(), AppError> {
        self.check(&staged.hash)?;
        if !self.exists(&staged.hash) {
            let tmp = staged.tmp.as_ref().expect("unpublished object");
            if self.library.is_some() {
                crate::storage::paths::check_components(tmp)?;
            }
            std::fs::rename(tmp, &staged.path)?;
            staged.tmp = None;
        }
        Ok(())
    }

    // Only pass the digest computed while reading these exact bytes.
    pub(crate) fn stage(
        &self,
        hash: &str,
        data: &[u8],
        compress: bool,
        cancelled: &impl Fn() -> bool,
    ) -> Result<Option<Staged>, AppError> {
        self.check(hash)?;
        if self.exists(hash) {
            return Ok(None);
        }
        let path = if compress {
            self.blob_path_compressed(hash)
        } else {
            self.blob_path(hash)
        };
        let parent = path.parent().expect("has parent");
        if self.library.is_some() {
            for shard in [parent.parent().expect("first shard"), parent] {
                if !shard.try_exists()? {
                    if let Err(e) = std::fs::create_dir(shard) {
                        if e.kind() != std::io::ErrorKind::AlreadyExists {
                            return Err(e.into());
                        }
                    }
                }
                crate::storage::paths::check_components(shard)?;
            }
        } else {
            std::fs::create_dir_all(parent)?;
        }
        let suffix = if self.library.is_some() {
            uuid::Uuid::new_v4().to_string()
        } else {
            hash[..16].to_owned()
        };
        let tmp = parent.join(format!(".tmp.{suffix}"));
        use std::io::Write;
        let mut file = std::fs::File::create_new(&tmp)?;
        let write = |writer: &mut dyn Write| -> std::io::Result<()> {
            for chunk in data.chunks(65536) {
                hasher::checkpoint(cancelled)?;
                writer.write_all(chunk)?;
            }
            Ok(())
        };
        let result = (|| -> std::io::Result<()> {
            if compress {
                let mut encoder = zstd::Encoder::new(&mut file, 3)?;
                write(&mut encoder)?;
                encoder.finish()?;
            } else {
                write(&mut file)?;
            }
            hasher::checkpoint(cancelled)
        })();
        drop(file);
        let staged = Staged {
            tmp: Some(tmp),
            path,
            hash: hash.to_owned(),
        };
        result?;
        Ok(Some(staged))
    }

    pub(crate) fn verify_until(
        &self,
        hash: &str,
        size: u64,
        cancelled: &impl Fn() -> bool,
    ) -> Result<(), AppError> {
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(AppError::Other("invalid snapshot hash".into()));
        }
        self.check(hash)?;
        let compressed = self.blob_path_compressed(hash);
        let mut reader: Box<dyn std::io::Read> = if compressed.exists() {
            Box::new(zstd::Decoder::new(std::fs::File::open(compressed)?)?)
        } else {
            Box::new(std::fs::File::open(self.blob_path(hash))?)
        };
        use std::io::Read;
        let mut limited = reader.by_ref().take(size.saturating_add(1));
        if hasher::digest_until(&mut limited, None, cancelled)? != hash || limited.limit() != 1 {
            return Err(AppError::Other("snapshot hash mismatch".into()));
        }
        Ok(())
    }

    pub fn get(&self, hash: &str) -> Result<Vec<u8>, AppError> {
        self.check(hash)?;
        let compressed_path = self.blob_path_compressed(hash);
        if compressed_path.exists() {
            let data = std::fs::read(&compressed_path)?;
            return zstd::decode_all(data.as_slice()).map_err(|e| AppError::Other(e.to_string()));
        }
        std::fs::read(self.blob_path(hash)).map_err(AppError::Io)
    }

    pub fn get_verified(&self, hash: &str) -> Result<Vec<u8>, AppError> {
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(AppError::Other("invalid snapshot hash".into()));
        }
        let content = self.get(hash)?;
        let actual = hex::encode(Sha256::digest(&content));
        if actual != hash {
            return Err(AppError::Other(format!(
                "snapshot hash mismatch: expected {hash}, got {actual}"
            )));
        }
        Ok(content)
    }

    pub(crate) fn removals(&self) -> u64 {
        self.removals.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn remove(&self, hash: &str) -> Result<(), AppError> {
        self.removals
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        self.check(hash)?;
        let path = self.blob_path(hash);
        if path.try_exists()? {
            std::fs::remove_file(&path)?;
        }
        let compressed_path = self.blob_path_compressed(hash);
        if compressed_path.try_exists()? {
            std::fs::remove_file(&compressed_path)?;
        }
        Ok(())
    }

    pub fn exists(&self, hash: &str) -> bool {
        self.blob_path(hash).exists() || self.blob_path_compressed(hash).exists()
    }

    pub fn is_compressed_blob(&self, hash: &str) -> bool {
        self.blob_path_compressed(hash).exists()
    }

    pub fn estimate_size_bytes(&self) -> u64 {
        fn walk_dir(dir: &std::path::Path) -> u64 {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return 0;
            };
            entries
                .filter_map(|e| e.ok())
                .map(|e| {
                    if e.file_name() == ".library-id" {
                        return 0;
                    }
                    let p = e.path();
                    if p.symlink_metadata()
                        .map(|m| crate::storage::paths::link(&m))
                        .unwrap_or(true)
                    {
                        return 0;
                    }
                    if p.is_dir() {
                        walk_dir(&p)
                    } else {
                        p.metadata().map(|m| m.len()).unwrap_or(0)
                    }
                })
                .sum()
        }
        walk_dir(&self.base)
    }

    fn blob_path(&self, hash: &str) -> PathBuf {
        let (shard1, rest) = hash.split_at(2);
        let (shard2, _) = rest.split_at(2);
        self.base.join(shard1).join(shard2).join(hash)
    }

    fn blob_path_compressed(&self, hash: &str) -> PathBuf {
        let (shard1, rest) = hash.split_at(2);
        let (shard2, _) = rest.split_at(2);
        self.base
            .join(shard1)
            .join(shard2)
            .join(format!("{hash}.zst"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn round_trip() {
        let dir = tempdir().unwrap();
        let cas = CasStore::new(dir.path().to_path_buf());
        let data = b"hello world";
        let hash = cas.put(data).unwrap();
        assert_eq!(cas.get(&hash).unwrap(), data);
    }

    #[test]
    fn idempotent_put() {
        let dir = tempdir().unwrap();
        let cas = CasStore::new(dir.path().to_path_buf());
        let data = b"same content";
        let h1 = cas.put(data).unwrap();
        let h2 = cas.put(data).unwrap();
        assert_eq!(h1, h2);
    }

    #[test]
    fn compressed_round_trip() {
        let dir = tempdir().unwrap();
        let cas = CasStore::new(dir.path().to_path_buf());
        let data = b"hello compressed world";
        let hash = cas.put_with_compression(data, true).unwrap();
        assert_eq!(cas.get(&hash).unwrap(), data);
    }

    #[test]
    fn cancelled_write_never_publishes_or_leaves_partial_files() {
        let dir = tempdir().unwrap();
        let cas = CasStore::new(dir.path().to_path_buf());
        let data = vec![65; 1024 * 1024];
        let hash = hex::encode(Sha256::digest(&data));
        for compress in [true, false] {
            let count = std::cell::Cell::new(0);
            let stop = || {
                count.set(count.get() + 1);
                count.get() > 3
            };
            assert!(cas.stage(&hash, &data, compress, &stop).is_err());
            assert!(!cas.exists(&hash));
            assert_eq!(
                cas.blob_path(&hash)
                    .parent()
                    .unwrap()
                    .read_dir()
                    .unwrap()
                    .count(),
                0
            );
        }
    }
}
