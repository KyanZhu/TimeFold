use std::path::PathBuf;
use sha2::{Digest, Sha256};
use crate::error::AppError;

pub struct CasStore {
    base: PathBuf,
    library: Option<crate::storage::Library>,
}

impl CasStore {
    pub fn new(base: PathBuf) -> Self {
        Self { base, library: None }
    }

    pub(crate) fn managed(library: crate::storage::Library) -> Self {
        Self { base: library.path.join("cas"), library: Some(library) }
    }

    pub(crate) fn belongs_to(&self, active: &crate::storage::Library) -> bool {
        self.library.as_ref() == Some(active)
    }

    pub(crate) fn check_library(&self) -> Result<(), AppError> {
        if let Some(library) = &self.library { library.check()?; }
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
        let hash = hex::encode(Sha256::digest(data));

        self.check(&hash)?;
        let (bytes_to_write, path) = if compress {
            let compressed = zstd::encode_all(data, 3).map_err(|e| AppError::Other(e.to_string()))?;
            (compressed, self.blob_path_compressed(&hash))
        } else {
            (data.to_vec(), self.blob_path(&hash))
        };
        if path.exists() {
            return Ok(hash);
        }

        let other_path = if compress { self.blob_path(&hash) } else { self.blob_path_compressed(&hash) };
        if other_path.exists() {
            return Ok(hash);
        }
        let parent = path.parent().expect("has parent");
        if self.library.is_some() {
            for shard in [parent.parent().expect("first shard"), parent] {
                if !shard.try_exists()? { std::fs::create_dir(shard)?; }
            }
        } else {
            std::fs::create_dir_all(parent)?;
        }
        let suffix = if self.library.is_some() { uuid::Uuid::new_v4().to_string() } else { hash[..16].to_string() };
        let tmp = parent.join(format!(".tmp.{suffix}"));
        {
            use std::io::Write;
            let mut file = std::fs::File::create_new(&tmp)?;
            file.write_all(&bytes_to_write)?;
        }
        std::fs::rename(&tmp, &path)?;
        Ok(hash)
    }

    pub fn get(&self, hash: &str) -> Result<Vec<u8>, AppError> {
        self.check(hash)?;
        let compressed_path = self.blob_path_compressed(hash);
        if compressed_path.exists() {
            let data = std::fs::read(&compressed_path)?;
            return zstd::decode_all(data.as_slice())
                .map_err(|e| AppError::Other(e.to_string()));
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

    pub fn remove(&self, hash: &str) -> Result<(), AppError> {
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
            let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
            entries.filter_map(|e| e.ok()).map(|e| {
                if e.file_name() == ".library-id" { return 0; }
                let p = e.path();
                if p.symlink_metadata().map(|m| crate::storage::paths::link(&m)).unwrap_or(true) { return 0; }
                if p.is_dir() { walk_dir(&p) } else { p.metadata().map(|m| m.len()).unwrap_or(0) }
            }).sum()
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
        self.base.join(shard1).join(shard2).join(format!("{hash}.zst"))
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
}
