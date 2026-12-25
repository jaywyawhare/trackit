use crate::model::{FileMetrics, Lang, Snapshot};
use anyhow::{Context, Result};
use dashmap::DashMap;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

const MAGIC: &[u8; 8] = b"TRKITC04";
const FILE_NAME: &str = "cache.bin";
const SNAP_FILE: &str = "snapshots.bin";
const SNAP_MAGIC: &[u8; 8] = b"TRKITS01";
const MEMO_FILE: &str = "memo.bin";
const MEMO_MAGIC: &[u8; 8] = b"TRKITM01";
const MEMO_KEEP: usize = 8;
const STAMP_FILE: &str = "stamps.bin";
const STAMP_MAGIC: &[u8; 8] = b"TRKITF01";
const STAMP_MARGIN_SECS: i64 = 2;
const FLAG_TOKENS: u8 = 1;
const INDEX_ENTRY: usize = 43;
const SENTINEL: (u32, u32) = (u32::MAX, u32::MAX);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key {
    hash: u64,
    lang: u8,
    kind: u8,
}

impl Key {
    /// Key for raw file contents hashed with xxh3.
    pub fn content(hash: u64, lang: Lang) -> Key {
        Key {
            hash,
            lang: lang as u8,
            kind: 0,
        }
    }

    /// Key for a git blob, from its object id bytes.
    pub fn blob(oid: &[u8], lang: Lang) -> Key {
        Key {
            hash: oid_prefix(oid),
            lang: lang as u8,
            kind: 1,
        }
    }
}

fn oid_prefix(oid: &[u8]) -> u64 {
    let mut b = [0u8; 8];
    let n = oid.len().min(8);
    b[..n].copy_from_slice(&oid[..n]);
    u64::from_le_bytes(b)
}

fn snap_key(tree: &[u8], dup_min_tokens: Option<u32>) -> (u64, u32) {
    (
        oid_prefix(tree),
        dup_min_tokens.map_or(0, |m| m.saturating_add(1)),
    )
}

/// xxh3 hash of file contents, the value stored in `FileMetrics::content_hash`.
pub fn content_hash(bytes: &[u8]) -> u64 {
    xxhash_rust::xxh3::xxh3_64(bytes)
}

#[derive(Clone)]
enum Slot {
    Disk {
        head: (usize, usize),
        toks: (usize, usize),
        sums: (u32, u32),
        flags: u8,
        lite: Option<Arc<FileMetrics>>,
    },
    Ready {
        fm: Arc<FileMetrics>,
        tokens: bool,
    },
}

impl Slot {
    fn has_tokens(&self) -> bool {
        match self {
            Slot::Disk { flags, .. } => flags & FLAG_TOKENS != 0,
            Slot::Ready { tokens, .. } => *tokens,
        }
    }
}

enum Backing {
    Empty,
    Mapped(memmap2::Mmap),
}

impl Backing {
    fn bytes(&self) -> &[u8] {
        match self {
            Backing::Empty => &[],
            Backing::Mapped(m) => m,
        }
    }
}

struct State {
    map: DashMap<Key, Slot>,
    disk: Backing,
}

type Memo = (u64, u32, Vec<u8>);

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct FileStamp {
    dev: u64,
    ino: u64,
    size: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
    lang: u8,
    hash: u64,
}

impl FileStamp {
    #[cfg(unix)]
    fn of(meta: &std::fs::Metadata, lang: Lang, hash: u64) -> Option<FileStamp> {
        use std::os::unix::fs::MetadataExt;
        Some(FileStamp {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.size(),
            mtime: (meta.mtime(), meta.mtime_nsec()),
            ctime: (meta.ctime(), meta.ctime_nsec()),
            lang: lang as u8,
            hash,
        })
    }

    #[cfg(not(unix))]
    fn of(_: &std::fs::Metadata, _: Lang, _: u64) -> Option<FileStamp> {
        None
    }

    fn settled(&self) -> bool {
        let ns = |(s, n): (i64, i64)| s as i128 * 1_000_000_000 + n as i128;
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as i128);
        ns(self.mtime).max(ns(self.ctime)) < now - STAMP_MARGIN_SECS as i128 * 1_000_000_000
    }
}

#[derive(Default)]
struct Stamps {
    old: std::collections::HashMap<Vec<u8>, (FileStamp, AtomicBool)>,
    new: Mutex<Vec<(Vec<u8>, FileStamp)>>,
    dirty: AtomicBool,
}

type Stamp = (u64, Option<SystemTime>);

fn stamp(m: &std::fs::Metadata) -> Stamp {
    (m.len(), m.modified().ok())
}

fn checksum(b: &[u8]) -> u32 {
    content_hash(b) as u32
}

pub struct Cache {
    file: Option<PathBuf>,
    state: OnceLock<State>,
    hits: AtomicU64,
    misses: AtomicU64,
    dirty: AtomicBool,
    snaps: OnceLock<DashMap<(u64, u32), Snapshot>>,
    snaps_dirty: AtomicBool,
    loaded: Mutex<Option<Stamp>>,
    failures: AtomicU32,
    skipped: Mutex<Vec<String>>,
    defer_tokens: AtomicBool,
    memos: OnceLock<Mutex<Vec<Memo>>>,
    memos_dirty: AtomicBool,
    stamps: OnceLock<Stamps>,
}

impl Cache {
    /// Cache persisted at `<dir>/cache.bin`, loaded lazily on first use.
    pub fn open(dir: impl AsRef<Path>) -> Cache {
        Cache::with_file(Some(dir.as_ref().join(FILE_NAME)))
    }

    /// Cache persisted under `<repo>/.trackit-cache/`.
    pub fn for_repo(repo: impl AsRef<Path>) -> Cache {
        Cache::open(repo.as_ref().join(".trackit-cache"))
    }

    /// Cache that is never persisted.
    pub fn in_memory() -> Cache {
        Cache::with_file(None)
    }

    fn with_file(file: Option<PathBuf>) -> Cache {
        Cache {
            file,
            state: OnceLock::new(),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            dirty: AtomicBool::new(false),
            snaps: OnceLock::new(),
            snaps_dirty: AtomicBool::new(false),
            loaded: Mutex::new(None),
            failures: AtomicU32::new(0),
            skipped: Mutex::new(Vec::new()),
            defer_tokens: AtomicBool::new(false),
            memos: OnceLock::new(),
            memos_dirty: AtomicBool::new(false),
            stamps: OnceLock::new(),
        }
    }

    /// Records a file that could not be read or analyzed.
    pub fn note_failure(&self) {
        self.failures.fetch_add(1, Ordering::Relaxed);
    }

    /// Records a file skipped for exceeding the size limit.
    pub fn note_skipped(&self, path: &str) {
        self.skipped
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(path.to_string());
    }

    /// Failures recorded since the last call, then resets.
    pub fn take_failures(&self) -> u32 {
        self.failures.swap(0, Ordering::Relaxed)
    }

    /// Skipped paths recorded since the last call, sorted and deduplicated, then resets.
    pub fn take_skipped(&self) -> Vec<String> {
        let mut v = std::mem::take(&mut *self.skipped.lock().unwrap_or_else(|e| e.into_inner()));
        v.sort_unstable();
        v.dedup();
        v
    }

    fn state(&self) -> &State {
        self.state.get_or_init(|| {
            self.file
                .as_deref()
                .and_then(|f| load(f).ok())
                .map(|(st, sp)| {
                    *self.loaded.lock().unwrap() = Some(sp);
                    st
                })
                .unwrap_or_else(|| State {
                    map: DashMap::new(),
                    disk: Backing::Empty,
                })
        })
    }

    /// Directory the cache persists to; `None` for in-memory caches.
    pub fn dir(&self) -> Option<&Path> {
        self.file.as_deref().and_then(Path::parent)
    }

    /// True when results are persisted to disk.
    pub fn is_persistent(&self) -> bool {
        self.file.is_some()
    }

    /// While set, `get` with tokens only checks they are stored and returns metrics without them; use `peek(key, true)`.
    pub fn defer_tokens(&self, on: bool) {
        self.defer_tokens.store(on, Ordering::Relaxed);
    }

    fn fetch(&self, key: Key, want_tokens: bool) -> Option<Arc<FileMetrics>> {
        if want_tokens && self.defer_tokens.load(Ordering::Relaxed) {
            self.state()
                .map
                .get(&key)
                .is_some_and(|s| s.has_tokens())
                .then(|| self.peek(key, false))
                .flatten()
        } else {
            self.peek(key, want_tokens)
        }
    }

    fn stamps(&self) -> &Stamps {
        self.stamps.get_or_init(|| Stamps {
            old: self
                .file
                .as_deref()
                .and_then(|f| load_stamps(&f.with_file_name(STAMP_FILE)).ok())
                .unwrap_or_default()
                .into_iter()
                .map(|(k, v)| (k, (v, AtomicBool::new(false))))
                .collect(),
            ..Default::default()
        })
    }

    /// Cached metrics for `abs` when its metadata matches the recorded stamp, without reading the file; counts a hit.
    pub fn stamped(
        &self,
        abs: &Path,
        lang: Lang,
        meta: &std::fs::Metadata,
        want_tokens: bool,
    ) -> Option<Arc<FileMetrics>> {
        self.file.as_ref()?;
        let (old, seen) = self.stamps().old.get(path_bytes(abs)?)?;
        if FileStamp::of(meta, lang, old.hash)? != *old {
            return None;
        }
        let fm = self.fetch(Key::content(old.hash, lang), want_tokens)?;
        seen.store(true, Ordering::Relaxed);
        self.hits.fetch_add(1, Ordering::Relaxed);
        Some(fm)
    }

    /// Records that the file at `abs` with metadata `meta` has content hash `hash`.
    pub fn stamp(&self, abs: &Path, lang: Lang, meta: &std::fs::Metadata, hash: u64) {
        if self.file.is_none() {
            return;
        }
        let (Some(path), Some(new)) = (path_bytes(abs), FileStamp::of(meta, lang, hash)) else {
            return;
        };
        let st = self.stamps();
        let old = st.old.get(path);
        if !new.settled() {
            if let Some((_, seen)) = old {
                seen.store(false, Ordering::Relaxed);
                st.dirty.store(true, Ordering::Relaxed);
            }
            return;
        }
        if let Some((_, seen)) = old.filter(|(o, _)| *o == new) {
            seen.store(true, Ordering::Relaxed);
            return;
        }
        st.new
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((path.to_vec(), new));
        st.dirty.store(true, Ordering::Relaxed);
    }

    /// Shared metrics for `key` with an empty path; counts a hit or miss.
    pub fn get(&self, key: Key, want_tokens: bool) -> Option<Arc<FileMetrics>> {
        let r = self.fetch(key, want_tokens);
        let c = if r.is_some() {
            &self.hits
        } else {
            &self.misses
        };
        c.fetch_add(1, Ordering::Relaxed);
        r
    }

    /// Lookup without touching hit/miss counters.
    pub fn peek(&self, key: Key, want_tokens: bool) -> Option<Arc<FileMetrics>> {
        let st = self.state();
        let slot = st.map.get(&key)?.clone();
        if want_tokens && !slot.has_tokens() {
            return None;
        }
        let (head, toks, sums, flags) = match slot {
            Slot::Ready { fm, .. } => return Some(fm),
            Slot::Disk { lite: Some(fm), .. } if !want_tokens => return Some(fm),
            Slot::Disk {
                head,
                toks,
                sums,
                flags,
                ..
            } => (head, toks, sums, flags),
        };
        let Some(fm) = decode(st.disk.bytes(), key, head, toks, sums, want_tokens) else {
            st.map
                .remove_if(&key, |_, s| matches!(s, Slot::Disk { .. }));
            return None;
        };
        let fm = Arc::new(fm);
        let slot = if want_tokens {
            Slot::Ready {
                fm: fm.clone(),
                tokens: true,
            }
        } else {
            Slot::Disk {
                head,
                toks,
                sums,
                flags,
                lite: Some(fm.clone()),
            }
        };
        install_decoded(&st.map, key, slot);
        Some(fm)
    }

    /// Store metrics; an entry with tokens is never replaced by one without.
    pub fn insert(&self, key: Key, fm: Arc<FileMetrics>, has_tokens: bool) {
        let st = self.state();
        let fm = if fm.path.is_empty() {
            fm
        } else {
            let mut c = (*fm).clone();
            c.path.clear();
            Arc::new(c)
        };
        let mut replaced = true;
        st.map
            .entry(key)
            .and_modify(|s| {
                if has_tokens || !s.has_tokens() {
                    *s = Slot::Ready {
                        fm: fm.clone(),
                        tokens: has_tokens,
                    };
                } else {
                    replaced = false;
                }
            })
            .or_insert_with(|| Slot::Ready {
                fm: fm.clone(),
                tokens: has_tokens,
            });
        if replaced {
            self.dirty.store(true, Ordering::Relaxed);
        }
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.state().map.len()
    }

    /// True when the cache holds no entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// (hits, misses) since creation.
    pub fn stats(&self) -> (u64, u64) {
        (
            self.hits.load(Ordering::Relaxed),
            self.misses.load(Ordering::Relaxed),
        )
    }

    fn snaps(&self) -> &DashMap<(u64, u32), Snapshot> {
        self.snaps.get_or_init(|| {
            self.file
                .as_deref()
                .and_then(|f| {
                    load_tagged::<Vec<((u64, u32), Snapshot)>>(
                        &f.with_file_name(SNAP_FILE),
                        SNAP_MAGIC,
                        snap_tag(),
                    )
                    .ok()
                })
                .map(|rows| rows.into_iter().collect())
                .unwrap_or_default()
        })
    }

    /// Cached aggregate for a git tree (commit, time and cache fields are not meaningful).
    pub fn get_snapshot(&self, tree: &[u8], dup_min_tokens: Option<u32>) -> Option<Snapshot> {
        self.snaps()
            .get(&snap_key(tree, dup_min_tokens))
            .map(|s| s.clone())
    }

    /// Remember the aggregate for a git tree.
    pub fn put_snapshot(&self, tree: &[u8], dup_min_tokens: Option<u32>, snap: Snapshot) {
        self.snaps().insert(snap_key(tree, dup_min_tokens), snap);
        self.snaps_dirty.store(true, Ordering::Relaxed);
    }

    fn memos(&self) -> &Mutex<Vec<Memo>> {
        self.memos.get_or_init(|| {
            Mutex::new(
                self.file
                    .as_deref()
                    .and_then(|f| {
                        load_tagged(&f.with_file_name(MEMO_FILE), MEMO_MAGIC, memo_tag()).ok()
                    })
                    .unwrap_or_default(),
            )
        })
    }

    /// Memoized value stored under `key` by `put_memo`, if it decodes as `T`.
    pub fn get_memo<T: serde::de::DeserializeOwned>(&self, key: u64) -> Option<T> {
        let m = self.memos().lock().unwrap_or_else(|e| e.into_inner());
        let (_, sum, v) = m.iter().find(|(k, ..)| *k == key)?;
        if checksum(v) != *sum {
            return None;
        }
        postcard::from_bytes(v).ok()
    }

    /// Remember a derived value under `key`, keeping only the most recent few.
    pub fn put_memo<T: serde::Serialize>(&self, key: u64, value: &T) {
        if self.file.is_none() {
            return;
        }
        let Ok(bytes) = postcard::to_stdvec(value) else {
            return;
        };
        let mut m = self.memos().lock().unwrap_or_else(|e| e.into_inner());
        m.retain(|(k, ..)| *k != key);
        m.insert(0, (key, checksum(&bytes), bytes));
        m.truncate(MEMO_KEEP);
        self.memos_dirty.store(true, Ordering::Relaxed);
    }

    /// Persist to disk atomically if anything changed; no-op for in-memory caches.
    pub fn save(&self) -> Result<()> {
        let Some(file) = self.file.as_deref() else {
            return Ok(());
        };
        if self.dirty.load(Ordering::Relaxed) {
            let st = self.state();
            let now = std::fs::metadata(file).ok().map(|m| stamp(&m));
            if now.is_some() && now != *self.loaded.lock().unwrap() {
                merge_foreign(st, file);
            }
            atomic_write(file, |tmp| write_file(tmp, st))?;
            *self.loaded.lock().unwrap() = std::fs::metadata(file).ok().map(|m| stamp(&m));
            self.dirty.store(false, Ordering::Relaxed);
        }
        if self.snaps_dirty.load(Ordering::Relaxed) {
            let rows: Vec<((u64, u32), Snapshot)> = self
                .snaps()
                .iter()
                .map(|e| (*e.key(), e.value().clone()))
                .collect();
            let snaps = file.with_file_name(SNAP_FILE);
            save_tagged(&snaps, SNAP_MAGIC, snap_tag(), &rows)?;
            self.snaps_dirty.store(false, Ordering::Relaxed);
        }
        if let Some(st) = self
            .stamps
            .get()
            .filter(|s| s.dirty.load(Ordering::Relaxed))
        {
            let new = st.new.lock().unwrap_or_else(|e| e.into_inner());
            let fresh: std::collections::HashSet<&[u8]> =
                new.iter().map(|(k, _)| k.as_slice()).collect();
            let mut rows: Vec<(&[u8], FileStamp)> = st
                .old
                .iter()
                .filter(|(k, (_, seen))| {
                    seen.load(Ordering::Relaxed) && !fresh.contains(k.as_slice())
                })
                .map(|(k, (v, _))| (k.as_slice(), *v))
                .collect();
            rows.extend(new.iter().map(|(k, v)| (k.as_slice(), *v)));
            let body = postcard::to_stdvec(&rows)?;
            atomic_write(&file.with_file_name(STAMP_FILE), |tmp| {
                let mut out = STAMP_MAGIC.to_vec();
                out.extend_from_slice(&checksum(&body).to_le_bytes());
                out.extend_from_slice(&body);
                std::fs::write(tmp, out)?;
                Ok(())
            })?;
            st.dirty.store(false, Ordering::Relaxed);
        }
        if self.memos_dirty.load(Ordering::Relaxed) {
            let m = self.memos().lock().unwrap_or_else(|e| e.into_inner());
            let memos = file.with_file_name(MEMO_FILE);
            save_tagged(&memos, MEMO_MAGIC, memo_tag(), &*m)?;
            self.memos_dirty.store(false, Ordering::Relaxed);
        }
        Ok(())
    }
}

fn install_decoded(map: &DashMap<Key, Slot>, key: Key, slot: Slot) {
    map.entry(key)
        .and_modify(|s| {
            if matches!(s, Slot::Disk { .. }) {
                *s = slot.clone();
            }
        })
        .or_insert(slot);
}

fn merge_foreign(st: &State, file: &Path) {
    let Ok((other, _)) = load(file) else {
        return;
    };
    let disk = other.disk.bytes();
    for e in other.map.iter() {
        let Slot::Disk {
            head,
            toks,
            sums,
            flags,
            ..
        } = *e.value()
        else {
            continue;
        };
        let key = *e.key();
        let tokens = flags & FLAG_TOKENS != 0;
        if st.map.get(&key).is_some_and(|s| s.has_tokens() || !tokens) {
            continue;
        }
        if let Some(fm) = decode(disk, key, head, toks, sums, tokens) {
            let fm = Arc::new(fm);
            st.map
                .entry(key)
                .and_modify(|s| {
                    if !s.has_tokens() {
                        *s = Slot::Ready {
                            fm: fm.clone(),
                            tokens,
                        };
                    }
                })
                .or_insert_with(|| Slot::Ready { fm, tokens });
        }
    }
}

pub(crate) fn atomic_write(file: &Path, write: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let dir = file.parent().context("cache path has no parent")?;
    if !dir.exists() {
        std::fs::create_dir_all(dir)?;
        std::fs::write(dir.join(".gitignore"), "*\n")?;
    }
    let name = file.file_name().context("cache path has no name")?;
    let tmp = dir.join(format!(
        "{}.{}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    let res = write(&tmp).and_then(|_| Ok(std::fs::rename(&tmp, file)?));
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

fn save_tagged<T: serde::Serialize>(file: &Path, magic: &[u8], tag: &[u8], v: &T) -> Result<()> {
    atomic_write(file, |tmp| {
        let mut out = magic.to_vec();
        out.extend_from_slice(&(tag.len() as u32).to_le_bytes());
        out.extend_from_slice(tag);
        postcard::to_io(v, &mut out)?;
        std::fs::write(tmp, out)?;
        Ok(())
    })
}

fn load_tagged<T: serde::de::DeserializeOwned>(file: &Path, magic: &[u8], tag: &[u8]) -> Result<T> {
    let raw = std::fs::read(file)?;
    let mut r = Reader { b: &raw, p: 0 };
    anyhow::ensure!(r.take(8)? == magic, "bad magic");
    let vlen = r.u32()? as usize;
    anyhow::ensure!(r.take(vlen)? == tag, "version mismatch");
    Ok(postcard::from_bytes(&raw[r.p..])?)
}

#[cfg(unix)]
fn path_bytes(p: &Path) -> Option<&[u8]> {
    use std::os::unix::ffi::OsStrExt;
    Some(p.as_os_str().as_bytes())
}

#[cfg(not(unix))]
fn path_bytes(p: &Path) -> Option<&[u8]> {
    p.to_str().map(str::as_bytes)
}

fn load_stamps(file: &Path) -> Result<Vec<(Vec<u8>, FileStamp)>> {
    let raw = std::fs::read(file)?;
    let mut r = Reader { b: &raw, p: 0 };
    anyhow::ensure!(r.take(8)? == STAMP_MAGIC, "bad magic");
    let sum = r.u32()?;
    let body = &raw[r.p..];
    anyhow::ensure!(checksum(body) == sum, "bad checksum");
    Ok(postcard::from_bytes(body)?)
}

/// Owned copy of cached metrics with `path` set; tokens kept only when wanted.
pub fn materialize(fm: &FileMetrics, path: &str, want_tokens: bool) -> FileMetrics {
    FileMetrics {
        path: path.to_string(),
        lang: fm.lang,
        content_hash: fm.content_hash,
        lines: fm.lines.clone(),
        functions: fm.functions.clone(),
        imports: fm.imports.clone(),
        tokens: if want_tokens {
            fm.tokens.clone()
        } else {
            Vec::new()
        },
    }
}

fn tag(parts: &[&[u8]]) -> Vec<u8> {
    let mut t = env!("CARGO_PKG_VERSION").as_bytes().to_vec();
    for p in parts {
        t.extend_from_slice(format!(":{:016x}", content_hash(p)).as_bytes());
    }
    t
}

fn version_tag() -> &'static [u8] {
    static T: OnceLock<Vec<u8>> = OnceLock::new();
    T.get_or_init(|| {
        tag(&[
            include_bytes!("lang.rs"),
            include_bytes!("arch/extract.rs"),
            include_bytes!("model.rs"),
            include_bytes!("../Cargo.lock"),
        ])
    })
}

fn snap_tag() -> &'static [u8] {
    static T: OnceLock<Vec<u8>> = OnceLock::new();
    T.get_or_init(|| {
        tag(&[
            version_tag(),
            include_bytes!("dup.rs"),
            include_bytes!("scan.rs"),
            include_bytes!("trend.rs"),
        ])
    })
}

fn memo_tag() -> &'static [u8] {
    static T: OnceLock<Vec<u8>> = OnceLock::new();
    T.get_or_init(|| tag(&[snap_tag(), include_bytes!("rules.rs")]))
}

/// Keeps the skippable `imports` field present in postcard; `decode_head` pops it.
fn import_sentinel() -> crate::model::Import {
    crate::model::Import {
        spec: String::new(),
        names: String::new(),
        line: 0,
        flags: 0,
    }
}

fn encode_head(fm: &FileMetrics, out: &mut Vec<u8>) -> Result<()> {
    let mut head = materialize(fm, "", false);
    head.tokens.push(SENTINEL);
    head.imports.push(import_sentinel());
    postcard::to_io(&head, &mut *out)?;
    Ok(())
}

fn encode_tokens(tokens: &[(u32, u32)], out: &mut Vec<u8>) {
    out.extend_from_slice(&(tokens.len() as u32).to_le_bytes());
    for &(h, _) in tokens {
        out.extend_from_slice(&h.to_le_bytes());
    }
    let mut prev = 0u32;
    for &(_, line) in tokens {
        let mut d = line.wrapping_sub(prev);
        prev = line;
        while d >= 0x80 {
            out.push((d as u8) | 0x80);
            d >>= 7;
        }
        out.push(d as u8);
    }
}

fn decode(
    disk: &[u8],
    key: Key,
    head: (usize, usize),
    toks: (usize, usize),
    sums: (u32, u32),
    want_tokens: bool,
) -> Option<FileMetrics> {
    let hb = disk.get(head.0..head.0 + head.1)?;
    if checksum(hb) != sums.0 {
        return None;
    }
    let mut fm = decode_head(hb).ok()?;
    if key.kind == 0 && fm.content_hash != key.hash {
        return None;
    }
    if want_tokens {
        let tb = disk.get(toks.0..toks.0 + toks.1)?;
        if checksum(tb) != sums.1 {
            return None;
        }
        decode_tokens(tb, &mut fm.tokens).ok()?;
    }
    Some(fm)
}

fn decode_head(bytes: &[u8]) -> Result<FileMetrics> {
    let mut fm: FileMetrics = postcard::from_bytes(bytes)?;
    fm.tokens.clear();
    fm.imports.pop();
    Ok(fm)
}

fn decode_tokens(body: &[u8], out: &mut Vec<(u32, u32)>) -> Result<()> {
    let mut r = Reader { b: body, p: 0 };
    let n = r.u32()? as usize;
    let hashes = r.take(n.checked_mul(4).context("overflow")?)?;
    let mut lines = &body[r.p..];
    out.reserve_exact(n);
    let mut prev = 0u32;
    for c in hashes.chunks_exact(4) {
        let mut d = 0u32;
        let mut shift = 0;
        loop {
            let (&b, rest) = lines.split_first().context("truncated tokens")?;
            lines = rest;
            d |= ((b & 0x7f) as u32) << shift;
            if b < 0x80 {
                break;
            }
            shift += 7;
            anyhow::ensure!(shift < 35, "bad varint");
        }
        prev = prev.wrapping_add(d);
        out.push((u32::from_le_bytes([c[0], c[1], c[2], c[3]]), prev));
    }
    Ok(())
}

fn write_file(tmp: &Path, st: &State) -> Result<()> {
    let disk = st.disk.bytes();
    let (mut eh, mut et) = (Vec::new(), Vec::new());
    let mut rows = Vec::with_capacity(st.map.len());
    for e in st.map.iter() {
        let row = match e.value() {
            Slot::Disk {
                head,
                toks,
                sums,
                flags,
                ..
            } => (*flags, (true, *head), (true, *toks), *sums),
            Slot::Ready { fm, tokens } => {
                let (h0, t0) = (eh.len(), et.len());
                encode_head(fm, &mut eh)?;
                if *tokens {
                    encode_tokens(&fm.tokens, &mut et);
                }
                (
                    if *tokens { FLAG_TOKENS } else { 0 },
                    (false, (h0, eh.len() - h0)),
                    (false, (t0, et.len() - t0)),
                    (checksum(&eh[h0..]), checksum(&et[t0..])),
                )
            }
        };
        rows.push((*e.key(), row));
    }
    let ver = version_tag();
    let mut w = BufWriter::with_capacity(1 << 20, std::fs::File::create(tmp)?);
    w.write_all(MAGIC)?;
    w.write_all(&(ver.len() as u32).to_le_bytes())?;
    w.write_all(ver)?;
    w.write_all(&(rows.len() as u64).to_le_bytes())?;
    let (mut ho, mut to) = (0u64, 0u64);
    for (k, (flags, (_, h), (_, t), sums)) in &rows {
        w.write_all(&k.hash.to_le_bytes())?;
        w.write_all(&[k.lang, k.kind, *flags])?;
        w.write_all(&ho.to_le_bytes())?;
        w.write_all(&(h.1 as u32).to_le_bytes())?;
        w.write_all(&to.to_le_bytes())?;
        w.write_all(&(t.1 as u32).to_le_bytes())?;
        w.write_all(&sums.0.to_le_bytes())?;
        w.write_all(&sums.1.to_le_bytes())?;
        ho += h.1 as u64;
        to += t.1 as u64;
    }
    w.write_all(&ho.to_le_bytes())?;
    for part in [0, 1] {
        for (_, (_, h, t, _)) in &rows {
            let (on_disk, (at, len)) = if part == 0 { *h } else { *t };
            let src = match (on_disk, part) {
                (true, _) => disk,
                (false, 0) => &eh[..],
                _ => &et[..],
            };
            w.write_all(src.get(at..at + len).context("cache slot out of range")?)?;
        }
    }
    let f = w.into_inner().map_err(|e| e.into_error())?;
    f.sync_all()?;
    Ok(())
}

fn load(file: &Path) -> Result<(State, Stamp)> {
    let f = std::fs::File::open(file)?;
    let sp = stamp(&f.metadata()?);
    let mmap = unsafe { memmap2::Mmap::map(&f)? };
    let map;
    {
        let mut r = Reader { b: &mmap, p: 0 };
        anyhow::ensure!(r.take(8)? == MAGIC, "bad magic");
        let vlen = r.u32()? as usize;
        anyhow::ensure!(r.take(vlen)? == version_tag(), "version mismatch");
        let n = r.u64()? as usize;
        let index = r.take(n.checked_mul(INDEX_ENTRY).context("overflow")?)?;
        let head_total = r.u64()? as usize;
        let hbase = r.p;
        let tbase = hbase.checked_add(head_total).context("overflow")?;
        let total = mmap.len();
        #[cfg(target_os = "linux")]
        if tbase <= total && head_total <= 4 << 20 {
            let _ = mmap.advise_range(memmap2::Advice::PopulateRead, hbase, head_total);
        }
        let span = |base: usize, e: &[u8]| -> Result<(usize, usize)> {
            let off = u64::from_le_bytes(e[0..8].try_into()?) as usize;
            let len = u32::from_le_bytes(e[8..12].try_into()?) as usize;
            let start = base.checked_add(off).context("overflow")?;
            anyhow::ensure!(
                start.checked_add(len).is_some_and(|x| x <= total),
                "bad index"
            );
            Ok((start, len))
        };
        map = DashMap::with_capacity(n);
        for e in index.chunks_exact(INDEX_ENTRY) {
            let key = Key {
                hash: u64::from_le_bytes(e[0..8].try_into()?),
                lang: e[8],
                kind: e[9],
            };
            let slot = Slot::Disk {
                head: span(hbase, &e[11..23])?,
                toks: span(tbase, &e[23..35])?,
                sums: (
                    u32::from_le_bytes(e[35..39].try_into()?),
                    u32::from_le_bytes(e[39..43].try_into()?),
                ),
                flags: e[10],
                lite: None,
            };
            map.insert(key, slot);
        }
    }
    Ok((
        State {
            map,
            disk: Backing::Mapped(mmap),
        },
        sp,
    ))
}

struct Reader<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.p.checked_add(n).context("overflow")?;
        let s = self.b.get(self.p..end).context("truncated cache")?;
        self.p = end;
        Ok(s)
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into()?))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::FunctionMetrics;
    use crate::rules::tests::{file, func};

    fn fm(tokens: Vec<(u32, u32)>) -> FileMetrics {
        let f = FunctionMetrics {
            ccn: 3,
            ..func("f", 1, 3)
        };
        FileMetrics {
            content_hash: 7,
            tokens,
            ..file("a/b.py", vec![f])
        }
    }

    fn keyed(i: u64, tokens: Vec<(u32, u32)>) -> (Key, Arc<FileMetrics>) {
        let mut m = fm(tokens);
        m.content_hash = i;
        (Key::content(i, Lang::Python), Arc::new(m))
    }

    fn scratch(name: &str) -> PathBuf {
        let d = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("bench/out/trend/cache-test-{name}"));
        let _ = std::fs::remove_file(d.join(FILE_NAME));
        d
    }

    #[test]
    fn hit_miss_and_tokens() {
        let c = Cache::in_memory();
        let k = Key::content(1, Lang::Python);
        assert!(c.get(k, false).is_none());
        c.insert(k, Arc::new(fm(vec![])), false);
        let m = materialize(&c.get(k, false).unwrap(), "x.py", false);
        assert_eq!(m.path, "x.py");
        assert!(c.get(k, true).is_none());
        c.insert(k, Arc::new(fm(vec![(1, 1), (2, 3)])), true);
        c.insert(k, Arc::new(fm(vec![])), false);
        assert_eq!(c.get(k, true).unwrap().tokens.len(), 2);
        assert!(
            materialize(&c.get(k, false).unwrap(), "y", false)
                .tokens
                .is_empty()
        );
        assert_eq!(c.stats(), (3, 2));
        assert!(c.get(Key::content(1, Lang::Rust), false).is_none());
        assert!(
            c.get(Key::blob(&1u64.to_le_bytes(), Lang::Python), false)
                .is_none()
        );
    }

    #[test]
    fn persist_roundtrip() {
        let dir = scratch("rt");
        let c = Cache::open(&dir);
        for i in 0..1000u64 {
            let t = if i % 2 == 0 {
                vec![]
            } else {
                vec![(i as u32, 1)]
            };
            let (k, m) = keyed(i, t);
            c.insert(k, m, i % 2 == 1);
        }
        c.save().unwrap();
        let c2 = Cache::open(&dir);
        assert_eq!(c2.len(), 1000);
        let a = c2.get(Key::content(4, Lang::Python), false).unwrap();
        assert!(a.tokens.is_empty() && a.path.is_empty());
        assert_eq!(a.functions[0].ccn, 3);
        assert!(c2.get(Key::content(4, Lang::Python), true).is_none());
        assert_eq!(
            c2.get(Key::content(5, Lang::Python), true).unwrap().tokens,
            vec![(5, 1)]
        );
        let mut r = fm(vec![]);
        r.content_hash = 5000;
        c2.insert(Key::content(5000, Lang::Rust), Arc::new(r), false);
        c2.save().unwrap();
        let c3 = Cache::open(&dir);
        assert_eq!(c3.len(), 1001);
        assert_eq!(
            c3.get(Key::content(7, Lang::Python), true).unwrap().tokens,
            vec![(7, 1)]
        );
        std::fs::remove_file(dir.join(FILE_NAME)).unwrap();
    }

    #[test]
    fn corrupt_file_is_ignored() {
        let dir = scratch("bad");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(FILE_NAME), b"TRKITC01garbage").unwrap();
        let c = Cache::open(&dir);
        assert!(c.is_empty());
        std::fs::remove_file(dir.join(FILE_NAME)).unwrap();
    }

    #[test]
    fn flipped_bytes_are_a_miss() {
        let dir = scratch("flip");
        let c = Cache::open(&dir);
        for i in 0..4u64 {
            let (k, m) = keyed(i, vec![(i as u32, 1), (9, 2)]);
            c.insert(k, m, true);
        }
        let mut bad = fm(vec![]);
        bad.content_hash = 99;
        c.insert(Key::content(4, Lang::Python), Arc::new(bad), false);
        c.save().unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join(".gitignore")).unwrap(),
            "*\n"
        );
        let mut raw = std::fs::read(dir.join(FILE_NAME)).unwrap();
        let n = raw.len();
        for b in &mut raw[n - 40..] {
            *b ^= 0x01;
        }
        std::fs::write(dir.join(FILE_NAME), &raw).unwrap();
        let c2 = Cache::open(&dir);
        let ok = (0..4u64)
            .filter(|&i| c2.get(Key::content(i, Lang::Python), true).is_some())
            .count();
        assert!(ok < 4);
        assert!(c2.get(Key::content(4, Lang::Python), false).is_none());
        let (k, m) = keyed(0, vec![]);
        c2.insert(k, m, false);
        assert!(c2.get(k, false).is_some());
        std::fs::remove_file(dir.join(FILE_NAME)).unwrap();
    }

    #[test]
    fn decoded_slot_never_downgrades_ready() {
        let c = Cache::in_memory();
        let (k, m) = keyed(1, vec![(5, 5)]);
        c.insert(k, m.clone(), true);
        let disk = Slot::Disk {
            head: (0, 0),
            toks: (0, 0),
            sums: (0, 0),
            flags: 0,
            lite: Some(m),
        };
        install_decoded(&c.state().map, k, disk.clone());
        assert_eq!(c.get(k, true).unwrap().tokens, vec![(5, 5)]);
        let k2 = Key::content(2, Lang::Python);
        install_decoded(&c.state().map, k2, disk);
        assert!(c.get(k2, false).is_some());
    }

    #[test]
    fn concurrent_saves_merge() {
        let dir = scratch("merge");
        let a = Cache::open(&dir);
        let b = Cache::open(&dir);
        assert!(a.is_empty() && b.is_empty());
        let (k1, m1) = keyed(1, vec![(1, 1)]);
        let (k2, m2) = keyed(2, vec![]);
        a.insert(k1, m1, true);
        b.insert(k2, m2, false);
        a.save().unwrap();
        b.save().unwrap();
        let c = Cache::open(&dir);
        assert_eq!(c.len(), 2);
        assert_eq!(c.get(k1, true).unwrap().tokens, vec![(1, 1)]);
        assert!(c.get(k2, false).is_some());
        std::fs::remove_file(dir.join(FILE_NAME)).unwrap();
    }

    #[test]
    fn memo_roundtrip_and_integrity() {
        let dir = scratch("memo");
        let _ = std::fs::remove_file(dir.join(MEMO_FILE));
        let c = Cache::open(&dir);
        c.put_memo(1, &(7u32, vec!["a".to_string()]));
        c.put_memo(2, &5u64);
        c.save().unwrap();
        let c2 = Cache::open(&dir);
        assert_eq!(
            c2.get_memo::<(u32, Vec<String>)>(1),
            Some((7, vec!["a".into()]))
        );
        assert_eq!(c2.get_memo::<u64>(2), Some(5));
        assert_eq!(c2.get_memo::<u64>(3), None);
        for i in 0..MEMO_KEEP as u64 {
            c2.put_memo(10 + i, &i);
        }
        assert_eq!(c2.get_memo::<u64>(2), None);
        c2.save().unwrap();
        let mut raw = std::fs::read(dir.join(MEMO_FILE)).unwrap();
        let n = raw.len();
        raw[n - 1] ^= 0xff;
        std::fs::write(dir.join(MEMO_FILE), &raw).unwrap();
        let c3 = Cache::open(&dir);
        assert_eq!(c3.get_memo::<u64>(10), None);
        assert!(Cache::in_memory().get_memo::<u64>(1).is_none());
        std::fs::remove_file(dir.join(MEMO_FILE)).unwrap();
    }

    #[test]
    fn deferred_tokens_need_stored_tokens() {
        let c = Cache::in_memory();
        let (k, m) = keyed(1, vec![(5, 5)]);
        c.insert(k, m, true);
        let (k2, m2) = keyed(2, vec![]);
        c.insert(k2, m2, false);
        c.defer_tokens(true);
        assert!(c.get(k, true).is_some());
        assert!(c.get(k2, true).is_none());
        c.defer_tokens(false);
        assert_eq!(c.peek(k, true).unwrap().tokens, vec![(5, 5)]);
    }

    #[test]
    fn stamps_skip_reads_until_the_file_changes() {
        let dir = scratch("stamps");
        let _ = std::fs::remove_file(dir.join(STAMP_FILE));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("a.py");
        std::fs::write(&src, b"x = 1\n").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(
            1100 * STAMP_MARGIN_SECS as u64 + 100,
        ));
        let (k, m) = keyed(42, vec![]);
        let c = Cache::open(&dir);
        c.insert(k, m, false);
        let meta = std::fs::metadata(&src).unwrap();
        assert!(c.stamped(&src, Lang::Python, &meta, false).is_none());
        c.stamp(&src, Lang::Python, &meta, 42);
        c.save().unwrap();
        let c2 = Cache::open(&dir);
        let hit = c2.stamped(&src, Lang::Python, &meta, false).unwrap();
        assert_eq!(hit.content_hash, 42);
        assert!(c2.stamped(&src, Lang::Rust, &meta, false).is_none());
        std::fs::write(&src, b"x = 2\n").unwrap();
        let meta2 = std::fs::metadata(&src).unwrap();
        assert!(c2.stamped(&src, Lang::Python, &meta2, false).is_none());
        c2.stamp(&src, Lang::Python, &meta2, 43);
        c2.save().unwrap();
        let c3 = Cache::open(&dir);
        assert!(c3.stamped(&src, Lang::Python, &meta, false).is_none());
        assert!(c3.stamped(&src, Lang::Python, &meta2, false).is_none());
        assert!(
            Cache::in_memory()
                .stamped(&src, Lang::Python, &meta, false)
                .is_none()
        );
        for name in [STAMP_FILE, FILE_NAME, "a.py"] {
            let _ = std::fs::remove_file(dir.join(name));
        }
    }

    #[test]
    #[ignore]
    fn bench_100k_load() {
        let dir = scratch("100k");
        let c = Cache::open(&dir);
        let toks: Vec<(u32, u32)> = (0..1500).map(|i| (i * 2654435761, i / 8)).collect();
        for i in 0..100_000u64 {
            let mut m = fm(toks.clone());
            m.content_hash = i;
            m.functions = (0..8).map(|_| m.functions[0].clone()).collect();
            c.insert(Key::content(i, Lang::Python), Arc::new(m), true);
        }
        let t = std::time::Instant::now();
        c.save().unwrap();
        let size = std::fs::metadata(dir.join(FILE_NAME)).unwrap().len();
        eprintln!("save 100k: {:?} ({} MB)", t.elapsed(), size >> 20);
        drop(c);
        let t = std::time::Instant::now();
        let c2 = Cache::open(&dir);
        assert_eq!(c2.len(), 100_000);
        eprintln!("load 100k: {:?}", t.elapsed());
        let t = std::time::Instant::now();
        for i in 0..100_000u64 {
            c2.get(Key::content(i, Lang::Python), false).unwrap();
        }
        eprintln!("decode 100k without tokens: {:?}", t.elapsed());
        let t = std::time::Instant::now();
        let n: usize = (0..10_000u64)
            .map(|i| {
                c2.get(Key::content(i, Lang::Python), true)
                    .unwrap()
                    .tokens
                    .len()
            })
            .sum();
        eprintln!("decode 10k with tokens ({n} tokens): {:?}", t.elapsed());
        std::fs::remove_file(dir.join(FILE_NAME)).unwrap();
    }
}
