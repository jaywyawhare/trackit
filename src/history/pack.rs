use gix::hash::{ObjectId, oid};
use gix::objs::Kind;
use gix::odb::pack;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

pub struct Packs {
    bundles: Vec<pack::Bundle>,
    ends: Vec<std::sync::OnceLock<Vec<u64>>>,
    shards: Vec<Mutex<Lru>>,
    held: AtomicUsize,
    cap: usize,
    commits: HashMap<ObjectId, Arc<Vec<u8>>>,
}

const SHARDS: usize = 64;

impl Packs {
    /// Open all readable packs; `cap` bounds cached object bytes and `preload` inflates all commits up front.
    pub fn open(repo: &gix::Repository, cap: usize, preload: bool) -> Arc<Self> {
        let dir = repo.common_dir().join("objects").join("pack");
        let mut paths: Vec<_> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "idx"))
            .collect();
        paths.sort();
        if has_replacements(repo) {
            paths.clear();
        }
        let kind = repo.object_hash();
        let bundles: Vec<pack::Bundle> = paths
            .iter()
            .filter_map(|p| pack::Bundle::at(p, kind).ok())
            .collect();
        let shards = (0..SHARDS).map(|_| Mutex::default()).collect();
        let ends = bundles.iter().map(|_| Default::default()).collect();
        let mut packs = Self {
            bundles,
            ends,
            shards,
            held: AtomicUsize::new(0),
            cap,
            commits: HashMap::new(),
        };
        if preload {
            packs.commits = packs.preload_commits();
        }
        Arc::new(packs)
    }

    /// Inflate the data of `entry` from pack `p` into `out`, which has its decompressed size.
    fn inflate(
        &self,
        p: usize,
        entry: &pack::data::Entry,
        z: &mut Zlib,
        out: &mut [u8],
    ) -> Option<()> {
        let bundle = &self.bundles[p];
        let ends = self.ends[p].get_or_init(|| bundle.index.sorted_offsets());
        let next = ends.partition_point(|&o| o <= entry.pack_offset());
        let end = ends
            .get(next)
            .copied()
            .unwrap_or(bundle.pack.pack_end() as u64);
        if let Some(input) = bundle.pack.entry_slice(entry.data_offset..end)
            && z.fast.zlib_decompress(input, out).ok() == Some(out.len())
        {
            return Some(());
        }
        bundle.pack.decompress_entry(entry, &mut z.slow, out).ok()?;
        Some(())
    }

    fn shard(&self, key: (u32, u64)) -> std::sync::MutexGuard<'_, Lru> {
        let h = (key.1 ^ u64::from(key.0).rotate_left(40)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        self.shards[(h >> 58) as usize]
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn get(&self, key: (u32, u64)) -> Option<Obj> {
        self.shard(key).get(key)
    }

    /// Cache `obj`, evicting LRU entries over the cap; objects above a quarter of the cap are not cached.
    fn put(&self, key: (u32, u64), obj: Obj) {
        let n = obj.1.len();
        if n > self.cap / 4 {
            return;
        }
        let mut evicted = Vec::new();
        let mut shard = self.shard(key);
        while self.held.load(Ordering::Relaxed) + n > self.cap
            && let Some(o) = shard.pop()
        {
            self.held.fetch_sub(o.1.len(), Ordering::Relaxed);
            evicted.push(o);
        }
        self.held.fetch_add(n, Ordering::Relaxed);
        if let Some(old) = shard.insert(key, obj) {
            self.held.fetch_sub(old.1.len(), Ordering::Relaxed);
            evicted.push(old);
        }
        drop(shard);
        drop(evicted);
    }

    /// Inflate every undeltified commit of the packs in parallel, so the sequential history walk only does lookups.
    fn preload_commits(&self) -> HashMap<ObjectId, Arc<Vec<u8>>> {
        use rayon::prelude::*;
        self.bundles
            .iter()
            .enumerate()
            .flat_map(|(p, b)| {
                (0..b.index.num_objects())
                    .into_par_iter()
                    .map_init(Zlib::default, |z, i| {
                        let entry = b.pack.entry(b.index.pack_offset_at_index(i)).ok()?;
                        if !matches!(entry.header, pack::data::entry::Header::Commit) {
                            return None;
                        }
                        let mut out = vec![0u8; usize::try_from(entry.decompressed_size).ok()?];
                        self.inflate(p, &entry, z, &mut out)?;
                        Some((b.index.oid_at_index(i).to_owned(), Arc::new(out)))
                    })
                    .flatten()
                    .collect::<Vec<_>>()
            })
            .collect()
    }
}

struct Zlib {
    fast: libdeflater::Decompressor,
    slow: gix::zlib::Inflate,
}

impl Default for Zlib {
    fn default() -> Self {
        Self {
            fast: libdeflater::Decompressor::new(),
            slow: Default::default(),
        }
    }
}

/// True if `refs/replace` objects apply, which only the regular object store honors.
pub fn has_replacements(repo: &gix::Repository) -> bool {
    !repo.objects.ignore_replacements && repo.objects.store_ref().replacements().next().is_some()
}

type Obj = (Kind, Arc<Vec<u8>>);

#[derive(Default)]
struct Lru {
    map: HashMap<(u32, u64), (Obj, u64)>,
    order: VecDeque<(u64, (u32, u64))>,
    tick: u64,
}

impl Lru {
    fn get(&mut self, key: (u32, u64)) -> Option<Obj> {
        let (obj, t) = self.map.get_mut(&key)?;
        self.tick += 1;
        *t = self.tick;
        self.order.push_back((self.tick, key));
        let obj = obj.clone();
        if self.order.len() > 4 * self.map.len() + 64 {
            let map = &self.map;
            self.order
                .retain(|(t, k)| map.get(k).is_some_and(|e| e.1 == *t));
        }
        Some(obj)
    }

    /// Remove and return the least recently used entry.
    fn pop(&mut self) -> Option<Obj> {
        while let Some((t, k)) = self.order.pop_front() {
            if self.map.get(&k).is_some_and(|e| e.1 == t) {
                return self.map.remove(&k).map(|e| e.0);
            }
        }
        None
    }

    /// Insert `obj` as most recently used, returning the entry it replaced.
    fn insert(&mut self, key: (u32, u64), obj: Obj) -> Option<Obj> {
        self.tick += 1;
        self.order.push_back((self.tick, key));
        self.map.insert(key, (obj, self.tick)).map(|e| e.0)
    }
}

struct State {
    zlib: Zlib,
    scratch: Vec<u8>,
}

pub struct Reader {
    packs: Arc<Packs>,
    fallback: gix::OdbHandle,
    state: RefCell<State>,
}

impl Reader {
    pub fn new(packs: Arc<Packs>, fallback: gix::OdbHandle) -> Self {
        Self {
            packs,
            fallback,
            state: RefCell::new(State {
                zlib: Default::default(),
                scratch: Vec::new(),
            }),
        }
    }

    /// The object `id` as shared bytes, or `None` if it is not in a pack or its entry cannot be decoded.
    pub fn packed(&self, id: &oid) -> Option<Obj> {
        if let Some(c) = self.packs.commits.get(id) {
            return Some((Kind::Commit, c.clone()));
        }
        let (p, b) = self
            .packs
            .bundles
            .iter()
            .enumerate()
            .find_map(|(p, b)| Some((p, b.index.lookup(id)?)))
            .map(|(p, i)| (p, self.packs.bundles[p].index.pack_offset_at_index(i)))?;
        self.resolve(p as u32, b)
    }

    /// True if `id` is in one of the packs.
    pub fn contains(&self, id: &oid) -> bool {
        self.packs
            .bundles
            .iter()
            .any(|b| b.index.lookup(id).is_some())
    }

    /// The object `id`, from the packs or the fallback store.
    pub fn get(&self, id: &ObjectId) -> anyhow::Result<Obj> {
        if let Some(o) = self.packed(id) {
            return Ok(o);
        }
        let mut buf = Vec::new();
        let d = gix::objs::Find::try_find(&self.fallback, id, &mut buf)
            .map_err(super::err)?
            .ok_or_else(|| anyhow::anyhow!("object {id} not found"))?;
        Ok((d.kind, Arc::new(d.data.to_vec())))
    }

    fn resolve(&self, p: u32, ofs: u64) -> Option<Obj> {
        let st = &mut *self.state.borrow_mut();
        let bundle = &self.packs.bundles[p as usize];
        let mut chain: Vec<pack::data::Entry> = Vec::new();
        let mut cur = ofs;
        let mut base = loop {
            if let Some(o) = self.packs.get((p, cur)) {
                break o;
            }
            if chain.len() > 10_000 {
                return None;
            }
            let entry = bundle.pack.entry(cur).ok()?;
            use pack::data::entry::Header;
            let next = match entry.header {
                Header::OfsDelta { base_distance } => {
                    entry.checked_base_pack_offset(base_distance)?
                }
                Header::RefDelta { base_id } => {
                    let i = bundle.index.lookup(base_id)?;
                    bundle.index.pack_offset_at_index(i)
                }
                h => {
                    let kind = h.as_kind()?;
                    let size = usize::try_from(entry.decompressed_size).ok()?;
                    let mut out = vec![0u8; size];
                    self.packs
                        .inflate(p as usize, &entry, &mut st.zlib, &mut out)?;
                    let o: Obj = (kind, Arc::new(out));
                    self.packs.put((p, cur), o.clone());
                    break o;
                }
            };
            chain.push(entry);
            cur = next;
        };
        for entry in chain.iter().rev() {
            let size = usize::try_from(entry.decompressed_size).ok()?;
            st.scratch.clear();
            st.scratch.resize(size, 0);
            self.packs
                .inflate(p as usize, entry, &mut st.zlib, &mut st.scratch)?;
            let mut out = Vec::with_capacity(delta_size(&st.scratch)?);
            apply_delta(&base.1, &st.scratch, &mut out)?;
            base = (base.0, Arc::new(out));
            self.packs.put((p, entry.pack_offset()), base.clone());
        }
        Some(base)
    }
}

fn varint(d: &[u8], i: &mut usize) -> Option<usize> {
    let mut v = 0usize;
    let mut shift = 0;
    loop {
        let b = *d.get(*i)?;
        *i += 1;
        v |= usize::from(b & 0x7f).checked_shl(shift)?;
        shift += 7;
        if b & 0x80 == 0 {
            return Some(v);
        }
    }
}

/// Result size recorded in a git delta header.
fn delta_size(d: &[u8]) -> Option<usize> {
    let mut i = 0;
    varint(d, &mut i)?;
    varint(d, &mut i)
}

/// Apply a git delta to `base`; `None` if the delta is malformed.
fn apply_delta(base: &[u8], d: &[u8], out: &mut Vec<u8>) -> Option<()> {
    let mut i = 0;
    if varint(d, &mut i)? != base.len() {
        return None;
    }
    let size = varint(d, &mut i)?;
    out.reserve(size);
    while i < d.len() {
        let op = d[i];
        i += 1;
        if op & 0x80 != 0 {
            let mut off = 0usize;
            let mut len = 0usize;
            for b in 0..4 {
                if op & (1 << b) != 0 {
                    off |= usize::from(*d.get(i)?) << (8 * b);
                    i += 1;
                }
            }
            for b in 0..3 {
                if op & (0x10 << b) != 0 {
                    len |= usize::from(*d.get(i)?) << (8 * b);
                    i += 1;
                }
            }
            if len == 0 {
                len = 0x10000;
            }
            out.extend_from_slice(base.get(off..off.checked_add(len)?)?);
        } else if op != 0 {
            let n = usize::from(op);
            out.extend_from_slice(d.get(i..i + n)?);
            i += n;
        } else {
            return None;
        }
    }
    (out.len() == size).then_some(())
}

impl gix::objs::Find for Reader {
    fn try_find<'a>(
        &self,
        id: &oid,
        buffer: &'a mut Vec<u8>,
    ) -> gix::error::Result<Option<gix::objs::Data<'a>>> {
        match self.packed(id) {
            Some((kind, data)) => {
                buffer.clear();
                buffer.extend_from_slice(&data);
                Ok(Some(gix::objs::Data {
                    kind,
                    object_hash: id.kind(),
                    data: buffer,
                }))
            }
            None => self.fallback.try_find(id, buffer),
        }
    }
}

impl gix::objs::FindHeader for Reader {
    fn try_header(&self, id: &oid) -> gix::error::Result<Option<gix::objs::Header>> {
        self.fallback.try_header(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delta_copy_and_insert() {
        let base = b"hello world";
        let d = [11u8, 10, 0x90, 6, 4, b'r', b'u', b's', b't'];
        let mut out = Vec::new();
        assert!(apply_delta(base, &d, &mut out).is_some());
        assert_eq!(out, b"hello rust");
        assert!(apply_delta(b"short", &d, &mut Vec::new()).is_none());
    }
}
