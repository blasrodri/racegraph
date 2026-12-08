//! Atomic artifact writes, content addressing, run indexing.
use racegraph_core::hash_bytes;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("io: {0}")]
    Io(String),
    #[error("hash mismatch")]
    HashMismatch,
}

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn atomic_write(path: &Path, data: &[u8]) -> Result<(), StoreError> {
    let dir = path.parent().ok_or(StoreError::Io("no parent".into()))?;
    fs::create_dir_all(dir).map_err(|e| StoreError::Io(e.to_string()))?;
    // Unique per (process, call, content): the old pid+len-hash name let two
    // same-length writes in one directory clobber each other's temp file.
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(
        ".tmp-{}-{}-{}",
        std::process::id(),
        n,
        &hash_bytes(data)[..12]
    ));
    {
        let mut f = fs::File::create(&tmp).map_err(|e| StoreError::Io(e.to_string()))?;
        f.write_all(data)
            .map_err(|e| StoreError::Io(e.to_string()))?;
        // Durable before the rename publishes it (spec 7.2: temp-write/fsync/rename).
        f.sync_all().map_err(|e| StoreError::Io(e.to_string()))?;
    }
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        StoreError::Io(e.to_string())
    })?;
    Ok(())
}

pub struct Store {
    pub root: PathBuf,
}
impl Store {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }
    pub fn run_dir(&self, run_id: &str) -> PathBuf {
        let p = self.root.join("runs").join(run_id);
        let _ = fs::create_dir_all(&p);
        p
    }
    pub fn write_json<T: serde::Serialize>(&self, rel: &str, v: &T) -> Result<PathBuf, StoreError> {
        let p = self.root.join(rel);
        atomic_write(&p, serde_json::to_string_pretty(v).unwrap().as_bytes())?;
        Ok(p)
    }
    pub fn blob_hash(&self, data: &[u8]) -> String {
        // Byte-exact: the old lossy-UTF8 round-trip hashed different bytes
        // than were stored whenever data was not valid UTF-8.
        hash_bytes(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn atomic_roundtrip() {
        let d = std::env::temp_dir().join(format!("rg-store-{}", std::process::id()));
        let p = d.join("a.json");
        atomic_write(&p, b"{}").unwrap();
        assert_eq!(fs::read_to_string(&p).unwrap(), "{}");
    }
    #[test]
    fn same_length_writes_do_not_clobber() {
        let d = std::env::temp_dir().join(format!("rg-store2-{}", std::process::id()));
        let a = d.join("a.json");
        let b = d.join("b.json");
        atomic_write(&a, b"AAAA").unwrap();
        atomic_write(&b, b"BBBB").unwrap();
        assert_eq!(fs::read(&a).unwrap(), b"AAAA");
        assert_eq!(fs::read(&b).unwrap(), b"BBBB");
    }
    #[test]
    fn blob_hash_is_byte_exact() {
        let s = Store::new(PathBuf::from("."));
        let invalid = [0xff, 0xfe, 0x00];
        assert_eq!(s.blob_hash(&invalid), hash_bytes(&invalid));
        assert_ne!(s.blob_hash(&invalid), s.blob_hash(&[0xff, 0xfe, 0x01]));
    }
}
