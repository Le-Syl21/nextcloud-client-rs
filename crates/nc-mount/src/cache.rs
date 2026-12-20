// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The on-disk content cache: complete downloads, keyed by file id and
//! etag, evicted least-recently-used above a size limit.
//!
//! A key names one version of one file, so an entry never goes stale: a
//! new version on the server has a new etag, hence a new key, and the old
//! entry ages out. Downloads in progress are `<key>.part` files that are
//! not part of the index; they are renamed to `<key>` when complete.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The cache key of a version of a file.
pub fn key(file_id: u64, etag: &str) -> String {
    let etag: String = etag
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    format!("{file_id}-{etag}")
}

#[derive(Debug)]
struct Entry {
    size: u64,
    last_used: u64,
}

#[derive(Debug, Default)]
struct Index {
    entries: HashMap<String, Entry>,
    /// Entries in use (open files): never evicted.
    pinned: HashMap<String, usize>,
    total: u64,
    tick: u64,
}

impl Index {
    fn touch(&mut self, key: &str) {
        self.tick += 1;
        let tick = self.tick;
        if let Some(e) = self.entries.get_mut(key) {
            e.last_used = tick;
        }
    }
}

#[derive(Debug)]
pub struct ContentCache {
    dir: PathBuf,
    limit: u64,
    index: Mutex<Index>,
}

impl ContentCache {
    /// Opens (creating it if needed) the cache in `dir`. Complete entries
    /// left by an earlier mount are kept, oldest first in the LRU order;
    /// partial downloads are deleted.
    pub fn open(dir: &Path, limit: u64) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let mut found = Vec::new();
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let meta = entry.metadata()?;
            if !meta.is_file() {
                continue;
            }
            if name.ends_with(".part") {
                let _ = std::fs::remove_file(entry.path());
                continue;
            }
            let used = meta
                .accessed()
                .or_else(|_| meta.modified())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            found.push((used, name, meta.len()));
        }
        found.sort();
        let mut index = Index::default();
        for (_, name, size) in found {
            index.tick += 1;
            index.total += size;
            index.entries.insert(
                name,
                Entry {
                    size,
                    last_used: index.tick,
                },
            );
        }
        let cache = Self {
            dir: dir.to_owned(),
            limit,
            index: Mutex::new(index),
        };
        cache.evict();
        Ok(cache)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn path(&self, key: &str) -> PathBuf {
        self.dir.join(key)
    }

    pub fn part_path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{key}.part"))
    }

    /// The path of a complete entry, marking it used.
    pub fn lookup(&self, key: &str) -> Option<PathBuf> {
        let mut index = self.index.lock().expect("cache index");
        if !index.entries.contains_key(key) {
            return None;
        }
        let path = self.path(key);
        if !path.is_file() {
            let e = index.entries.remove(key).expect("entry");
            index.total -= e.size;
            return None;
        }
        index.touch(key);
        Some(path)
    }

    /// Adds the complete file at [`Self::path`]`(key)` (renamed there by
    /// the caller) and evicts what no longer fits.
    pub fn insert(&self, key: &str, size: u64) {
        {
            let mut index = self.index.lock().expect("cache index");
            if let Some(old) = index.entries.remove(key) {
                index.total -= old.size;
            }
            index.total += size;
            index.tick += 1;
            let tick = index.tick;
            index.entries.insert(
                key.to_owned(),
                Entry {
                    size,
                    last_used: tick,
                },
            );
        }
        self.evict();
    }

    /// Moves `file` into the cache under `key` (a file uploaded from the
    /// mount becomes the cached copy of the version it created).
    pub fn adopt(&self, file: &Path, key: &str) -> std::io::Result<()> {
        let size = std::fs::metadata(file)?.len();
        std::fs::rename(file, self.path(key))?;
        self.insert(key, size);
        Ok(())
    }

    pub fn pin(&self, key: &str) {
        let mut index = self.index.lock().expect("cache index");
        *index.pinned.entry(key.to_owned()).or_default() += 1;
    }

    pub fn unpin(&self, key: &str) {
        {
            let mut index = self.index.lock().expect("cache index");
            if let Some(n) = index.pinned.get_mut(key) {
                *n -= 1;
                if *n == 0 {
                    index.pinned.remove(key);
                }
            }
        }
        self.evict();
    }

    pub fn total(&self) -> u64 {
        self.index.lock().expect("cache index").total
    }

    /// Deletes least-recently-used entries that are not pinned until the
    /// total fits in the limit.
    pub fn evict(&self) {
        let mut index = self.index.lock().expect("cache index");
        while index.total > self.limit {
            let victim = index
                .entries
                .iter()
                .filter(|(k, _)| !index.pinned.contains_key(*k))
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone());
            let Some(victim) = victim else {
                break;
            };
            let e = index.entries.remove(&victim).expect("entry");
            index.total -= e.size;
            if let Err(err) = std::fs::remove_file(self.path(&victim)) {
                log::warn!(target: "nc_mount::cache", "Cannot remove {victim}: {err}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(cache: &ContentCache, key: &str, size: usize) {
        std::fs::write(cache.path(key), vec![0u8; size]).unwrap();
        cache.insert(key, size as u64);
    }

    #[test]
    fn keys_are_file_names() {
        assert_eq!(key(12, "5f3a\"x/y"), "12-5f3a_x_y");
    }

    #[test]
    fn evicts_least_recently_used_first() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ContentCache::open(dir.path(), 25).unwrap();
        put(&cache, "a", 10);
        put(&cache, "b", 10);
        assert!(cache.lookup("a").is_some()); // b is now the oldest
        put(&cache, "c", 10);
        assert!(cache.lookup("b").is_none());
        assert!(!cache.path("b").exists());
        assert!(cache.lookup("a").is_some());
        assert!(cache.lookup("c").is_some());
        assert_eq!(cache.total(), 20);
    }

    #[test]
    fn pinned_entries_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ContentCache::open(dir.path(), 15).unwrap();
        put(&cache, "a", 10);
        cache.pin("a");
        put(&cache, "b", 10);
        assert!(cache.lookup("a").is_some());
        assert!(cache.lookup("b").is_none());
        cache.unpin("a");
        assert_eq!(cache.total(), 10);
    }

    #[test]
    fn reopening_keeps_complete_entries_and_drops_partial_ones() {
        let dir = tempfile::tempdir().unwrap();
        {
            let cache = ContentCache::open(dir.path(), 100).unwrap();
            put(&cache, "a", 10);
            std::fs::write(cache.part_path("b"), b"half").unwrap();
        }
        let cache = ContentCache::open(dir.path(), 100).unwrap();
        assert!(cache.lookup("a").is_some());
        assert!(!cache.part_path("b").exists());
        assert_eq!(cache.total(), 10);
    }

    #[test]
    fn adopt_moves_a_file_in() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ContentCache::open(&dir.path().join("c"), 100).unwrap();
        let f = dir.path().join("work");
        std::fs::write(&f, b"hello").unwrap();
        cache.adopt(&f, "k").unwrap();
        assert!(!f.exists());
        assert_eq!(std::fs::read(cache.lookup("k").unwrap()).unwrap(), b"hello");
    }
}
