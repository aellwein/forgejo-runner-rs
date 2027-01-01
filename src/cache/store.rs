// forgejo-runner-rs, a Forgejo Actions runner written in Rust
// Copyright (c) 2026-2027, Alexander Ellwein
// SPDX-License-Identifier: GPL-3.0-or-later

//! The entries of the cache, each in a directory of its own with its `data` and, once it is
//! complete, its `meta.json`.

use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, DirBuilder, File},
    io,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime},
};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::warn;

use crate::cache::Scope;

const DATA: &str = "data";
const META: &str = "meta.json";
/// An entry that no job took for this long is removed.
const UNUSED: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// An entry is removed at this age, used or not.
const OLDEST: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// An upload that stopped for this long is given up.
const ABANDONED: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    repository: String,
    isolation: Option<String>,
    key: String,
    version: String,
    created: SystemTime,
    used: SystemTime,
    size: u64,
}

impl Entry {
    /// Whether the job of `scope` may have written the entry.
    fn is_of(&self, scope: &Scope) -> bool {
        self.repository == scope.repository && self.isolation == scope.isolation
    }

    /// Whether the job of `scope` may read the entry.
    fn is_visible_to(&self, scope: &Scope) -> bool {
        self.repository == scope.repository
            && (self.isolation.is_none() || self.isolation == scope.isolation)
    }
}

/// An entry that is being uploaded.
struct Upload {
    entry: Entry,
    /// The length of each part by where it starts.
    parts: BTreeMap<u64, u64>,
}

impl Upload {
    fn end(&self) -> u64 {
        let ends = self.parts.iter().map(|(start, length)| start + length);
        ends.max().unwrap_or(0)
    }

    /// Whether the parts cover `size` bytes without a gap.
    fn covers(&self, size: u64) -> bool {
        let mut covered = 0;
        for (&start, &length) in &self.parts {
            if start > covered {
                return false;
            }
            covered = covered.max(start + length);
        }
        covered == size
    }
}

#[derive(Default)]
struct Index {
    last: u64,
    complete: HashMap<u64, Entry>,
    uploads: HashMap<u64, Upload>,
}

/// Why the store does not do what a job asks for.
#[derive(Debug, Error)]
pub(super) enum Refusal {
    #[error("there is no such entry")]
    Unknown,
    #[error("the upload is incomplete")]
    Incomplete,
    #[error("the cache is not that large")]
    TooLarge,
    #[error("cannot use the cache directory: {0}")]
    Io(#[from] io::Error),
}

pub(super) struct Store {
    directory: PathBuf,
    size: u64,
    index: Mutex<Index>,
}

impl Store {
    /// Reads the entries in `directory`, which together take at most `size` bytes.
    pub(super) fn open(directory: &Path, size: u64) -> io::Result<Self> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory)?;
        let mut index = Index::default();
        for found in fs::read_dir(directory)? {
            let path = found?.path();
            // Only what the cache itself made is touched.
            let Some(id) = path
                .file_name()
                .and_then(|name| name.to_str()?.parse::<u64>().ok())
            else {
                continue;
            };
            index.last = index.last.max(id);
            let entry = fs::read(path.join(META))
                .ok()
                .and_then(|text| serde_json::from_slice::<Entry>(&text).ok());
            match entry {
                Some(entry) => {
                    index.complete.insert(id, entry);
                }
                None => fs::remove_dir_all(&path)?,
            }
        }
        let store = Self {
            directory: directory.to_owned(),
            size,
            index: Mutex::new(index),
        };
        store.prune(SystemTime::now());
        Ok(store)
    }

    fn index(&self) -> MutexGuard<'_, Index> {
        // Every change of the index is a single step, so it stays whole.
        self.index.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn path(&self, id: u64) -> PathBuf {
        self.directory.join(id.to_string())
    }

    /// The entry for the first of `keys` that one is found for: the newest with that key, or
    /// else the newest whose key starts with it. A pull request looks at its own entries first.
    pub(super) fn find(
        &self,
        scope: &Scope,
        keys: &[String],
        version: &str,
    ) -> Option<(u64, String)> {
        let index = self.index();
        let newest = |isolation: &Option<String>, wanted: &dyn Fn(&str) -> bool| {
            index
                .complete
                .iter()
                .filter(|(_, entry)| {
                    entry.repository == scope.repository
                        && entry.isolation == *isolation
                        && entry.version == version
                        && wanted(&entry.key)
                })
                .max_by_key(|(id, entry)| (entry.created, **id))
                .map(|(&id, entry)| (id, entry.key.clone()))
        };
        let search = |isolation| {
            keys.iter().find_map(|key| {
                newest(isolation, &|found| found == key)
                    .or_else(|| newest(isolation, &|found| found.starts_with(key.as_str())))
            })
        };
        search(&scope.isolation).or_else(|| scope.isolation.as_ref().and(search(&None)))
    }

    /// Starts an entry, and returns its number.
    pub(super) fn reserve(&self, scope: &Scope, key: String, version: String) -> io::Result<u64> {
        let now = SystemTime::now();
        let id = {
            let mut index = self.index();
            index.last += 1;
            index.last
        };
        fs::create_dir(self.path(id))?;
        File::create(self.path(id).join(DATA))?;
        let entry = Entry {
            repository: scope.repository.clone(),
            isolation: scope.isolation.clone(),
            key,
            version,
            created: now,
            used: now,
            size: 0,
        };
        let parts = BTreeMap::new();
        self.index().uploads.insert(id, Upload { entry, parts });
        Ok(id)
    }

    /// The file of the upload `id`, and the end that a part of it may reach at most.
    pub(super) fn upload(&self, scope: &Scope, id: u64) -> Result<(PathBuf, u64), Refusal> {
        let index = self.index();
        let upload = index.uploads.get(&id).filter(|u| u.entry.is_of(scope));
        upload.ok_or(Refusal::Unknown)?;
        // What other uploads hold already counts too.
        let others: u64 = index
            .uploads
            .iter()
            .filter(|(other, _)| **other != id)
            .map(|(_, upload)| upload.end())
            .sum();
        Ok((self.path(id).join(DATA), self.size.saturating_sub(others)))
    }

    /// Notes that `length` bytes of the upload `id` were written from `start` on.
    pub(super) fn wrote(&self, id: u64, start: u64, length: u64) -> Result<(), Refusal> {
        let mut index = self.index();
        let upload = index.uploads.get_mut(&id).ok_or(Refusal::Unknown)?;
        upload.parts.insert(start, length);
        upload.entry.used = SystemTime::now();
        Ok(())
    }

    /// Completes the upload `id`, which then takes the place of older entries of its key.
    pub(super) fn commit(&self, scope: &Scope, id: u64, size: u64) -> Result<(), Refusal> {
        let mut entry = {
            let index = self.index();
            let upload = index.uploads.get(&id).filter(|u| u.entry.is_of(scope));
            let upload = upload.ok_or(Refusal::Unknown)?;
            if !upload.covers(size) {
                return Err(Refusal::Incomplete);
            }
            upload.entry.clone()
        };
        entry.size = size;
        self.describe(id, &entry)?;
        let replaced: Vec<u64> = {
            let mut index = self.index();
            index.uploads.remove(&id);
            let replaced = index
                .complete
                .iter()
                .filter(|(_, other)| {
                    other.is_of(scope) && other.key == entry.key && other.version == entry.version
                })
                .map(|(&id, _)| id)
                .collect();
            index.complete.insert(id, entry);
            replaced
        };
        self.remove(&replaced);
        self.prune(SystemTime::now());
        Ok(())
    }

    /// The file of the complete entry `id`, which counts as used from now on.
    pub(super) fn read(&self, scope: &Scope, id: u64) -> Result<PathBuf, Refusal> {
        let entry = {
            let mut index = self.index();
            let entry = index.complete.get_mut(&id);
            let entry = entry.filter(|entry| entry.is_visible_to(scope));
            let entry = entry.ok_or(Refusal::Unknown)?;
            entry.used = SystemTime::now();
            entry.clone()
        };
        self.describe(id, &entry)?;
        Ok(self.path(id).join(DATA))
    }

    fn describe(&self, id: u64, entry: &Entry) -> io::Result<()> {
        let text = serde_json::to_vec(entry)?;
        fs::write(self.path(id).join(META), text)
    }

    /// Removes what is too old at `now`, and then what was used longest ago while the entries
    /// take more than their size.
    fn prune(&self, now: SystemTime) {
        let older = |time: SystemTime, age: Duration| {
            now.duration_since(time).is_ok_and(|passed| passed > age)
        };
        let gone = {
            let mut index = self.index();
            let mut gone: Vec<u64> = index
                .complete
                .iter()
                .filter(|(_, e)| older(e.used, UNUSED) || older(e.created, OLDEST))
                .map(|(&id, _)| id)
                .chain(
                    index
                        .uploads
                        .iter()
                        .filter(|(_, upload)| older(upload.entry.used, ABANDONED))
                        .map(|(&id, _)| id),
                )
                .collect();
            for id in &gone {
                index.complete.remove(id);
                index.uploads.remove(id);
            }
            let mut by_use: Vec<(SystemTime, u64, u64)> = index
                .complete
                .iter()
                .map(|(&id, entry)| (entry.used, id, entry.size))
                .collect();
            by_use.sort_unstable();
            let mut total: u64 = by_use.iter().map(|&(_, _, size)| size).sum();
            for (_, id, size) in by_use {
                if total <= self.size {
                    break;
                }
                total -= size;
                index.complete.remove(&id);
                gone.push(id);
            }
            gone
        };
        self.remove(&gone);
    }

    /// Removes the files of entries that are no longer in the index. A download that is under
    /// way goes on.
    fn remove(&self, ids: &[u64]) {
        for &id in ids {
            if let Err(error) = fs::remove_dir_all(self.path(id)) {
                warn!(id, %error, "cannot remove a cache entry");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{env, process};

    use super::*;

    const DAY: Duration = Duration::from_secs(24 * 60 * 60);

    fn directory(name: &str) -> PathBuf {
        let directory = env::temp_dir().join(format!("runner-cache-{name}-{}", process::id()));
        let _ = fs::remove_dir_all(&directory);
        directory
    }

    fn scope(repository: &str, isolation: Option<&str>) -> Scope {
        Scope {
            repository: repository.to_owned(),
            isolation: isolation.map(str::to_owned),
        }
    }

    fn add(store: &Store, scope: &Scope, key: &str, content: &[u8]) -> u64 {
        let id = store
            .reserve(scope, key.to_owned(), "v".to_owned())
            .unwrap();
        let (path, _) = store.upload(scope, id).unwrap();
        fs::write(path, content).unwrap();
        store.wrote(id, 0, content.len() as u64).unwrap();
        store.commit(scope, id, content.len() as u64).unwrap();
        id
    }

    fn found(store: &Store, scope: &Scope, keys: &[&str]) -> Option<String> {
        let keys: Vec<String> = keys.iter().map(|&key| key.to_owned()).collect();
        store.find(scope, &keys, "v").map(|(_, key)| key)
    }

    #[test]
    fn finds_a_key_exactly_before_by_its_start() {
        let store = Store::open(&directory("find"), 1000).unwrap();
        let main = scope("o/r", None);
        add(&store, &main, "deps-abc", b"1");
        add(&store, &main, "deps-abd", b"2");

        assert_eq!(found(&store, &main, &["deps-abc"]).unwrap(), "deps-abc");
        // The newest of those that start so.
        assert_eq!(found(&store, &main, &["deps-"]).unwrap(), "deps-abd");
        assert_eq!(
            found(&store, &main, &["none", "deps-abc"]).unwrap(),
            "deps-abc"
        );
        assert_eq!(found(&store, &main, &["none"]), None);
        assert_eq!(found(&store, &scope("o/other", None), &["deps-"]), None);
        assert_eq!(store.find(&main, &["deps-".to_owned()], "w"), None);
    }

    #[test]
    fn lets_a_pull_request_read_but_not_change_what_others_take() {
        let store = Store::open(&directory("isolation"), 1000).unwrap();
        let main = scope("o/r", None);
        let pull = scope("o/r", Some("refs/pull/1/head"));
        let shared = add(&store, &main, "a", b"main");

        assert_eq!(found(&store, &pull, &["a"]).unwrap(), "a");
        assert!(store.read(&pull, shared).is_ok());

        let own = add(&store, &pull, "b", b"pull");
        assert_eq!(found(&store, &main, &["b"]), None);
        assert!(matches!(store.read(&main, own), Err(Refusal::Unknown)));
        // Its own entries come first, even by the start of a key.
        add(&store, &main, "c-1", b"main");
        add(&store, &pull, "c-2", b"pull");
        assert_eq!(found(&store, &pull, &["c-"]).unwrap(), "c-2");
        assert_eq!(found(&store, &main, &["c-"]).unwrap(), "c-1");
    }

    #[test]
    fn completes_only_whole_uploads_of_the_job() {
        let store = Store::open(&directory("whole"), 1000).unwrap();
        let main = scope("o/r", None);
        let id = store
            .reserve(&main, "a".to_owned(), "v".to_owned())
            .unwrap();
        let other = scope("o/other", None);
        assert!(matches!(store.upload(&other, id), Err(Refusal::Unknown)));
        assert!(matches!(store.commit(&other, id, 0), Err(Refusal::Unknown)));
        assert!(matches!(store.wrote(99, 0, 1), Err(Refusal::Unknown)));

        store.wrote(id, 4, 4).unwrap();
        assert!(matches!(
            store.commit(&main, id, 8),
            Err(Refusal::Incomplete)
        ));
        store.wrote(id, 0, 4).unwrap();
        assert!(matches!(
            store.commit(&main, id, 9),
            Err(Refusal::Incomplete)
        ));
        assert_eq!(found(&store, &main, &["a"]), None);
        store.commit(&main, id, 8).unwrap();
        assert_eq!(found(&store, &main, &["a"]).unwrap(), "a");
    }

    #[test]
    fn keeps_to_its_size_and_counts_what_is_under_way() {
        let directory = directory("size");
        let store = Store::open(&directory, 10).unwrap();
        let main = scope("o/r", None);
        let first = add(&store, &main, "a", b"1234");
        let second = add(&store, &main, "b", b"1234");
        store.read(&main, first).unwrap();

        add(&store, &main, "c", b"1234");

        // The one that was used longest ago had to go.
        assert!(matches!(store.read(&main, second), Err(Refusal::Unknown)));
        assert!(!directory.join(second.to_string()).exists());
        assert!(store.read(&main, first).is_ok());

        let pending = store
            .reserve(&main, "d".to_owned(), "v".to_owned())
            .unwrap();
        store.wrote(pending, 0, 7).unwrap();
        let next = store
            .reserve(&main, "e".to_owned(), "v".to_owned())
            .unwrap();
        assert_eq!(store.upload(&main, next).unwrap().1, 3);
    }

    #[test]
    fn replaces_an_older_entry_of_the_same_key() {
        let directory = directory("replace");
        let store = Store::open(&directory, 1000).unwrap();
        let main = scope("o/r", None);
        let old = add(&store, &main, "a", b"old");

        let new = add(&store, &main, "a", b"new");

        assert!(!directory.join(old.to_string()).exists());
        assert_eq!(fs::read(store.read(&main, new).unwrap()).unwrap(), b"new");
    }

    #[test]
    fn keeps_complete_entries_across_starts_and_only_those() {
        let directory = directory("restart");
        let main = scope("o/r", None);
        let store = Store::open(&directory, 1000).unwrap();
        let kept = add(&store, &main, "a", b"kept");
        let broken = store
            .reserve(&main, "b".to_owned(), "v".to_owned())
            .unwrap();
        fs::write(directory.join("not-ours"), "x").unwrap();
        drop(store);

        let store = Store::open(&directory, 1000).unwrap();

        assert_eq!(found(&store, &main, &["a"]).unwrap(), "a");
        assert!(!directory.join(broken.to_string()).exists());
        assert!(directory.join("not-ours").exists());
        // Numbers go on, so that no job meets the entry of another.
        let next = store
            .reserve(&main, "c".to_owned(), "v".to_owned())
            .unwrap();
        assert!(next > kept);
    }

    #[test]
    fn removes_what_is_unused_old_or_abandoned() {
        let store = Store::open(&directory("age"), 1000).unwrap();
        let main = scope("o/r", None);
        let id = add(&store, &main, "a", b"1");
        let upload = store
            .reserve(&main, "b".to_owned(), "v".to_owned())
            .unwrap();
        let now = SystemTime::now();

        store.prune(now + DAY);
        assert_eq!(found(&store, &main, &["a"]).unwrap(), "a");
        assert!(matches!(store.upload(&main, upload), Err(Refusal::Unknown)));
        store.prune(now + 8 * DAY);
        assert!(matches!(store.read(&main, id), Err(Refusal::Unknown)));

        // Used lately, but too old.
        let id = add(&store, &main, "c", b"1");
        store.index().complete.get_mut(&id).unwrap().created = now - 31 * DAY;
        store.prune(now);
        assert_eq!(found(&store, &main, &["c"]), None);
    }
}
