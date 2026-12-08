//! Where one user's memories are kept: a flat set of keys (`car.md`,
//! `_index.json`, `archive/car-20261208T100000Z.md`) under that user's own
//! root. The hosted server keeps them in Azure Blob Storage, the CLI in a
//! folder ([`DirStore`]). A store is always one user's: it is built for the
//! signed-in user and cannot name another's keys.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use async_trait::async_trait;
use sha2::{Digest, Sha256};

/// A stored value and the version tag that writes are conditioned on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    pub bytes: Vec<u8>,
    pub etag: String,
}

/// When a write may happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cond {
    /// Always.
    Any,
    /// Only if the key is still at this version.
    IfMatch(String),
    /// Only if the key does not exist.
    IfNoneMatch,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The condition failed: someone else wrote first.
    #[error("the memory changed while it was being written")]
    Conflict,
    #[error("invalid key: {0}")]
    BadKey(String),
    #[error("memory store: {0}")]
    Other(String),
}

/// One user's memory storage.
#[async_trait]
pub trait MemoryStore: Send + Sync {
    /// Keys starting with `prefix` (`""` for all), sorted.
    async fn list(&self, prefix: &str) -> Result<Vec<String>, StoreError>;
    async fn get(&self, key: &str) -> Result<Option<Stored>, StoreError>;
    /// Write, returning the new version tag.
    async fn put(&self, key: &str, bytes: &[u8], cond: Cond) -> Result<String, StoreError>;
    /// Remove; a missing key is fine.
    async fn delete(&self, key: &str) -> Result<(), StoreError>;
}

/// A key is a relative path of `a-z 0-9 - _ .` segments separated by `/`:
/// no empty, `.` or `..` segment, no leading `/`, at most 200 bytes.
pub fn check_key(key: &str) -> Result<(), StoreError> {
    let ok = !key.is_empty()
        && key.len() <= 200
        && key.split('/').all(|seg| {
            !seg.is_empty()
                && seg != "."
                && seg != ".."
                && seg.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')
                })
        });
    if ok {
        Ok(())
    } else {
        Err(StoreError::BadKey(key.chars().take(80).collect()))
    }
}

/// The version tag of some bytes.
pub fn etag_of(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest[..12].iter().map(|b| format!("{b:02x}")).collect()
}

/// Memories in a folder, one file per key. Version tags are content hashes;
/// writes within one process are serialized.
pub struct DirStore {
    root: PathBuf,
    lock: Mutex<()>,
}

impl DirStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            lock: Mutex::new(()),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn path(&self, key: &str) -> Result<PathBuf, StoreError> {
        check_key(key)?;
        Ok(self.root.join(key))
    }
}

fn io(e: std::io::Error) -> StoreError {
    StoreError::Other(e.to_string())
}

fn walk(dir: &Path, base: &Path, out: &mut Vec<String>) -> std::io::Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            walk(&path, base, out)?;
        } else if let Ok(rel) = path.strip_prefix(base) {
            let key = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            if check_key(&key).is_ok() {
                out.push(key);
            }
        }
    }
    Ok(())
}

#[async_trait]
impl MemoryStore for DirStore {
    async fn list(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        let mut keys = Vec::new();
        walk(&self.root, &self.root, &mut keys).map_err(io)?;
        keys.retain(|k| k.starts_with(prefix));
        keys.sort();
        Ok(keys)
    }

    async fn get(&self, key: &str) -> Result<Option<Stored>, StoreError> {
        let path = self.path(key)?;
        match std::fs::read(&path) {
            Ok(bytes) => Ok(Some(Stored {
                etag: etag_of(&bytes),
                bytes,
            })),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(io(e)),
        }
    }

    async fn put(&self, key: &str, bytes: &[u8], cond: Cond) -> Result<String, StoreError> {
        let path = self.path(key)?;
        let _guard = self
            .lock
            .lock()
            .map_err(|_| StoreError::Other("lock".into()))?;
        let current = match std::fs::read(&path) {
            Ok(b) => Some(etag_of(&b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(io(e)),
        };
        match (&cond, &current) {
            (Cond::IfMatch(want), Some(have)) if want != have => return Err(StoreError::Conflict),
            (Cond::IfMatch(_), None) => return Err(StoreError::Conflict),
            (Cond::IfNoneMatch, Some(_)) => return Err(StoreError::Conflict),
            _ => {}
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(io)?;
        }
        let tmp = path.with_extension("tmp-write");
        std::fs::write(&tmp, bytes).map_err(io)?;
        std::fs::rename(&tmp, &path).map_err(io)?;
        Ok(etag_of(bytes))
    }

    async fn delete(&self, key: &str) -> Result<(), StoreError> {
        let path = self.path(key)?;
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(io(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        for good in ["car.md", "_index.json", "archive/car-20261208t100000z.md"] {
            assert!(check_key(good).is_ok(), "{good}");
        }
        for bad in [
            "", "/car.md", "../x", "a//b", "a/./b", "Car.md", "a b", "a\\b",
        ] {
            assert!(check_key(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn dir_store_round_trip_and_conditions() {
        let dir = tempfile::tempdir().unwrap();
        let s = DirStore::new(dir.path());
        assert!(s.get("a.md").await.unwrap().is_none());
        let e1 = s.put("a.md", b"one", Cond::IfNoneMatch).await.unwrap();
        assert!(matches!(
            s.put("a.md", b"x", Cond::IfNoneMatch).await,
            Err(StoreError::Conflict)
        ));
        let e2 = s
            .put("a.md", b"two", Cond::IfMatch(e1.clone()))
            .await
            .unwrap();
        assert!(matches!(
            s.put("a.md", b"three", Cond::IfMatch(e1)).await,
            Err(StoreError::Conflict)
        ));
        assert_eq!(s.get("a.md").await.unwrap().unwrap().etag, e2);
        s.put("archive/b.md", b"b", Cond::Any).await.unwrap();
        assert_eq!(s.list("").await.unwrap(), vec!["a.md", "archive/b.md"]);
        assert_eq!(s.list("archive/").await.unwrap(), vec!["archive/b.md"]);
        s.delete("a.md").await.unwrap();
        s.delete("a.md").await.unwrap();
        assert_eq!(s.list("").await.unwrap(), vec!["archive/b.md"]);
        assert!(s.get("../etc").await.is_err());
    }
}
