use crate::cache::content_hash;
use gix::hash::ObjectId;
use gix::hashtable::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const FILE: &str = "history.bin";
const MAGIC: &[u8; 8] = b"TRKITH02";
const KEEP: usize = 4;
const KEEP_MIN: usize = 50_000;
pub const NONE: u32 = u32::MAX;
pub const SKIPPED: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Change {
    pub path: u32,
    pub source: u32,
    pub added: u32,
    pub removed: u32,
}

pub struct Commit {
    pub tree: ObjectId,
    pub parents: Vec<ObjectId>,
    pub time: i64,
    pub name: u32,
    pub email: u32,
    pub fix: bool,
    pub ai: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LineChange {
    pub path: u32,
    pub skipped: bool,
    pub old: Option<(ObjectId, u32)>,
    pub new: Option<(ObjectId, u32)>,
    pub hunks: Vec<u32>,
    pub moved: Vec<u32>,
    pub copied: Vec<u32>,
    pub p2: Option<(ObjectId, u32, Vec<u32>)>,
}

#[derive(Default)]
pub struct Strings {
    list: Vec<Box<[u8]>>,
    index: Option<std::collections::HashMap<Box<[u8]>, u32>>,
}

impl Strings {
    pub fn intern(&mut self, s: &[u8]) -> u32 {
        let list = &self.list;
        let index = self.index.get_or_insert_with(|| {
            list.iter()
                .enumerate()
                .map(|(i, s)| (s.clone(), i as u32))
                .collect()
        });
        if let Some(&i) = index.get(s) {
            return i;
        }
        let i = self.list.len() as u32;
        self.list.push(s.into());
        index.insert(s.into(), i);
        i
    }

    pub fn get(&self, i: u32) -> &[u8] {
        &self.list[i as usize]
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct WalkKey {
    pub tip: ObjectId,
    pub first_parent: bool,
    pub since: Option<i64>,
}

#[derive(Default)]
struct Variant {
    prefix: String,
    follow: bool,
    diffs: HashMap<ObjectId, Vec<Change>>,
    lines: HashMap<ObjectId, Vec<LineChange>>,
    raw_index: HashMap<ObjectId, (u32, u32, Vec<u32>)>,
    raw: std::sync::Arc<Vec<u8>>,
}

fn decode_lines(b: &[u8], hash: usize, n: u32) -> anyhow::Result<Vec<LineChange>> {
    let mut r = Reader { b, hash };
    let nc = r.len(17)?;
    let mut ch = Vec::with_capacity(nc);
    for _ in 0..nc {
        let path = r.u32()?;
        anyhow::ensure!(path < n, "bad path id");
        let flags = r.u8()?;
        let old = if flags & 2 != 0 {
            Some(r.blob()?)
        } else {
            None
        };
        let new = if flags & 4 != 0 {
            Some(r.blob()?)
        } else {
            None
        };
        let hunks = r.u32s()?;
        let moved = r.u32s()?;
        let copied = r.u32s()?;
        let p2 = if flags & 8 != 0 {
            let (b, l) = r.blob()?;
            Some((b, l, r.u32s()?))
        } else {
            None
        };
        ch.push(LineChange {
            path,
            skipped: flags & 1 != 0,
            old,
            new,
            hunks,
            moved,
            copied,
            p2,
        });
    }
    anyhow::ensure!(r.b.is_empty(), "trailing line record bytes");
    Ok(ch)
}

fn encode_lines(out: &mut Vec<u8>, ch: &[LineChange]) {
    put_u32(out, ch.len() as u32);
    for c in ch {
        put_u32(out, c.path);
        out.push(
            u8::from(c.skipped)
                | u8::from(c.old.is_some()) << 1
                | u8::from(c.new.is_some()) << 2
                | u8::from(c.p2.is_some()) << 3,
        );
        for b in c.old.iter().chain(&c.new) {
            put_blob(out, b);
        }
        put_u32s(out, &c.hunks);
        put_u32s(out, &c.moved);
        put_u32s(out, &c.copied);
        if let Some((b, l, h)) = &c.p2 {
            put_blob(out, &(*b, *l));
            put_u32s(out, h);
        }
    }
}

#[derive(Default)]
pub struct Store {
    pub strings: Strings,
    pub commits: HashMap<ObjectId, Commit>,
    variants: Vec<Variant>,
    walks: Vec<(WalkKey, Vec<ObjectId>)>,
    summaries: Vec<(u64, Vec<u8>)>,
    file: Option<PathBuf>,
    dirty: bool,
}

fn version_tag() -> &'static [u8] {
    static T: OnceLock<Vec<u8>> = OnceLock::new();
    T.get_or_init(|| {
        let mut t = env!("CARGO_PKG_VERSION").as_bytes().to_vec();
        for p in [
            &include_bytes!("../history.rs")[..],
            include_bytes!("numstat.rs"),
            include_bytes!("store.rs"),
            include_bytes!("lines.rs"),
            include_bytes!("attr.rs"),
            include_bytes!("../../Cargo.lock"),
        ] {
            t.extend_from_slice(format!(":{:016x}", content_hash(p)).as_bytes());
        }
        t
    })
}

struct Reader<'a> {
    b: &'a [u8],
    hash: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> anyhow::Result<&'a [u8]> {
        anyhow::ensure!(n <= self.b.len(), "truncated history cache");
        let (head, rest) = self.b.split_at(n);
        self.b = rest;
        Ok(head)
    }
    fn u8(&mut self) -> anyhow::Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> anyhow::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into()?))
    }
    fn i64(&mut self) -> anyhow::Result<i64> {
        Ok(i64::from_le_bytes(self.take(8)?.try_into()?))
    }
    fn oid(&mut self) -> anyhow::Result<ObjectId> {
        Ok(ObjectId::from_bytes_or_panic(self.take(self.hash)?))
    }
    fn u64(&mut self) -> anyhow::Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into()?))
    }
    fn bytes(&mut self) -> anyhow::Result<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }
    fn u32s(&mut self) -> anyhow::Result<Vec<u32>> {
        let n = self.len(4)?;
        (0..n).map(|_| self.u32()).collect()
    }
    fn blob(&mut self) -> anyhow::Result<(ObjectId, u32)> {
        Ok((self.oid()?, self.u32()?))
    }
    /// A count of items each at least `min` bytes long, checked against the bytes left.
    fn len(&mut self, min: usize) -> anyhow::Result<usize> {
        let n = self.u32()? as usize;
        anyhow::ensure!(n.saturating_mul(min) <= self.b.len(), "bad count");
        Ok(n)
    }
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    put_u32(out, b.len() as u32);
    out.extend_from_slice(b);
}

fn put_u32s(out: &mut Vec<u8>, v: &[u32]) {
    put_u32(out, v.len() as u32);
    for &x in v {
        put_u32(out, x);
    }
}

fn put_blob(out: &mut Vec<u8>, b: &(ObjectId, u32)) {
    out.extend_from_slice(b.0.as_bytes());
    put_u32(out, b.1);
}

impl Store {
    /// Store backed by `<dir>/history.bin`; a missing, stale or corrupt file yields an empty store.
    pub fn open(dir: &Path) -> Store {
        let file = dir.join(FILE);
        let mut s = std::fs::read(&file)
            .ok()
            .and_then(|raw| Store::decode(std::sync::Arc::new(raw)).ok())
            .unwrap_or_default();
        s.file = Some(file);
        s
    }

    fn decode(file: std::sync::Arc<Vec<u8>>) -> anyhow::Result<Store> {
        let raw = file.as_slice();
        let tag = version_tag();
        let head = 8 + 4 + tag.len() + 8;
        anyhow::ensure!(raw.len() > head && &raw[..8] == MAGIC, "bad magic");
        anyhow::ensure!(raw[8..12] == (tag.len() as u32).to_le_bytes(), "bad tag");
        anyhow::ensure!(&raw[12..12 + tag.len()] == tag, "version mismatch");
        let sum = u64::from_le_bytes(raw[head - 8..head].try_into()?);
        let body = &raw[head..];
        anyhow::ensure!(content_hash(body) == sum, "bad checksum");
        let mut r = Reader {
            b: &body[1..],
            hash: body[0] as usize,
        };
        anyhow::ensure!(matches!(r.hash, 20 | 32), "bad hash length");
        let mut s = Store::default();
        let n = r.len(4)?;
        s.strings.list.reserve(n);
        for _ in 0..n {
            s.strings.list.push(r.bytes()?.into());
        }
        let n = n as u32;
        let count = r.len(2 * r.hash + 22)?;
        let mut ids = Vec::with_capacity(count);
        s.commits.reserve(count);
        for _ in 0..count {
            let id = r.oid()?;
            let tree = r.oid()?;
            let time = r.i64()?;
            let (name, email) = (r.u32()?, r.u32()?);
            anyhow::ensure!(name < n && email < n, "bad string id");
            let fix = r.u8()? != 0;
            let ai = r.u8()? != 0;
            let np = r.len(r.hash)?;
            let parents = (0..np).map(|_| r.oid()).collect::<anyhow::Result<_>>()?;
            ids.push(id);
            s.commits.insert(
                id,
                Commit {
                    tree,
                    parents,
                    time,
                    name,
                    email,
                    fix,
                    ai,
                },
            );
        }
        let commit = |i: u32| {
            ids.get(i as usize)
                .copied()
                .ok_or_else(|| anyhow::anyhow!("bad commit index"))
        };
        for _ in 0..r.len(r.hash + 14)? {
            let tip = r.oid()?;
            let first_parent = r.u8()? != 0;
            let has_since = r.u8()? != 0;
            let since = r.i64()?;
            let len = r.len(4)?;
            let seq = (0..len)
                .map(|_| commit(r.u32()?))
                .collect::<anyhow::Result<_>>()?;
            let key = WalkKey {
                tip,
                first_parent,
                since: has_since.then_some(since),
            };
            s.walks.push((key, seq));
        }
        for _ in 0..r.len(9)? {
            let prefix = String::from_utf8(r.bytes()?.to_vec())?;
            let follow = r.u8()? != 0;
            let nd = r.len(8)?;
            let mut diffs = HashMap::default();
            diffs.reserve(nd);
            for _ in 0..nd {
                let id = commit(r.u32()?)?;
                let nc = r.len(16)?;
                let mut ch = Vec::with_capacity(nc);
                for _ in 0..nc {
                    let c = Change {
                        path: r.u32()?,
                        source: r.u32()?,
                        added: r.u32()?,
                        removed: r.u32()?,
                    };
                    anyhow::ensure!(
                        c.path < n && (c.source < n || c.source == NONE),
                        "bad path id"
                    );
                    ch.push(c);
                }
                diffs.insert(id, ch);
            }
            let nl = r.len(r.hash + 8)?;
            let mut raw_index = HashMap::default();
            raw_index.reserve(nl);
            for _ in 0..nl {
                let id = r.oid()?;
                let skipped = r.u32s()?;
                anyhow::ensure!(skipped.iter().all(|&p| p < n), "bad path id");
                let rec = r.bytes()?;
                let off = rec.as_ptr() as usize - raw.as_ptr() as usize;
                raw_index.insert(id, (off as u32, rec.len() as u32, skipped));
            }
            s.variants.push(Variant {
                prefix,
                follow,
                diffs,
                lines: HashMap::default(),
                raw_index,
                raw: file.clone(),
            });
        }
        for _ in 0..r.len(12)? {
            let key = r.u64()?;
            s.summaries.push((key, r.bytes()?.to_vec()));
        }
        anyhow::ensure!(r.b.is_empty(), "trailing bytes");
        Ok(s)
    }

    /// Index of the diff variant for these options, created if absent and moved to the front.
    pub fn variant(&mut self, prefix: &str, follow: bool) -> usize {
        let i = match self
            .variants
            .iter()
            .position(|v| v.prefix == prefix && v.follow == follow)
        {
            Some(i) => i,
            None => {
                self.variants.push(Variant {
                    prefix: prefix.into(),
                    follow,
                    ..Default::default()
                });
                self.variants.len() - 1
            }
        };
        self.variants[..=i].rotate_right(1);
        0
    }

    pub fn diff(&self, v: usize, id: &ObjectId) -> Option<&[Change]> {
        self.variants[v].diffs.get(id).map(Vec::as_slice)
    }

    pub fn put_diff(&mut self, v: usize, id: ObjectId, changes: Vec<Change>) {
        self.variants[v].diffs.insert(id, changes);
        self.dirty = true;
    }

    /// Line records of `id`, after `decode_lines`.
    pub fn lines(&self, v: usize, id: &ObjectId) -> Option<&[LineChange]> {
        self.variants[v].lines.get(id).map(Vec::as_slice)
    }

    /// Paths a stored line record of `id` skipped, if there is a record (decoded or not).
    pub fn lines_skipped(&self, v: usize, id: &ObjectId) -> Option<Vec<u32>> {
        let var = &self.variants[v];
        if let Some(l) = var.lines.get(id) {
            return Some(l.iter().filter(|c| c.skipped).map(|c| c.path).collect());
        }
        var.raw_index.get(id).map(|r| r.2.clone())
    }

    /// Decode every stored line record of variant `v`; an undecodable one is dropped (and recomputed next time).
    pub fn decode_lines(&mut self, v: usize, hash: usize) {
        let n = self.strings.len() as u32;
        let var = &mut self.variants[v];
        let raw = std::mem::take(&mut var.raw);
        for (id, (off, len, _)) in std::mem::take(&mut var.raw_index) {
            if var.lines.contains_key(&id) {
                continue;
            }
            if let Ok(ch) = decode_lines(&raw[off as usize..(off + len) as usize], hash, n) {
                var.lines.insert(id, ch);
            } else {
                self.dirty = true;
            }
        }
    }

    pub fn put_lines(&mut self, v: usize, id: ObjectId, changes: Vec<LineChange>) {
        self.variants[v].raw_index.remove(&id);
        self.variants[v].lines.insert(id, changes);
        self.dirty = true;
    }

    pub fn summary(&self, key: u64) -> Option<&[u8]> {
        self.summaries
            .iter()
            .find(|s| s.0 == key)
            .map(|s| s.1.as_slice())
    }

    pub fn put_summary(&mut self, key: u64, data: Vec<u8>) {
        self.summaries.retain(|s| s.0 != key);
        self.summaries.insert(0, (key, data));
        self.summaries.truncate(KEEP);
        self.dirty = true;
    }

    pub fn put_commit(&mut self, id: ObjectId, c: Commit) {
        self.commits.insert(id, c);
        self.dirty = true;
    }

    #[cfg(test)]
    pub fn walks_is_empty(&self) -> bool {
        self.walks.is_empty()
    }

    /// Commit sequence of a completed earlier walk with these options.
    pub fn walk(&self, key: &WalkKey) -> Option<&[ObjectId]> {
        self.walks
            .iter()
            .find(|w| w.0 == *key)
            .map(|w| w.1.as_slice())
    }

    /// Remember a completed walk; every id in `seq` must have a commit record.
    pub fn put_walk(&mut self, key: WalkKey, seq: Vec<ObjectId>) {
        self.walks.retain(|w| w.0 != key);
        self.walks.insert(0, (key, seq));
        self.walks.truncate(KEEP);
        self.dirty = true;
    }

    /// Write the store if it changed, keeping only `seen` records when stale ones far outnumber them.
    pub fn save(&mut self, seen: &[ObjectId]) -> anyhow::Result<()> {
        let Some(file) = self.file.clone() else {
            return Ok(());
        };
        if !self.dirty {
            return Ok(());
        }
        self.variants.truncate(KEEP);
        if self.commits.len() > KEEP_MIN.max(4 * seen.len()) {
            let keep: HashSet<ObjectId> = seen.iter().copied().collect();
            self.commits.retain(|id, _| keep.contains(id));
        }
        let commits = &self.commits;
        self.walks
            .retain(|w| w.1.iter().all(|id| commits.contains_key(id)));
        let mut order: Vec<&ObjectId> = self.commits.keys().collect();
        order.sort_unstable();
        let index: HashMap<ObjectId, u32> = order
            .iter()
            .enumerate()
            .map(|(i, id)| (**id, i as u32))
            .collect();
        let mut out = Vec::new();
        out.push(order.first().map_or(20, |id| id.as_bytes().len()) as u8);
        put_u32(&mut out, self.strings.list.len() as u32);
        for s in &self.strings.list {
            put_bytes(&mut out, s);
        }
        put_u32(&mut out, order.len() as u32);
        for id in &order {
            let c = &self.commits[*id];
            out.extend_from_slice(id.as_bytes());
            out.extend_from_slice(c.tree.as_bytes());
            out.extend_from_slice(&c.time.to_le_bytes());
            put_u32(&mut out, c.name);
            put_u32(&mut out, c.email);
            out.push(u8::from(c.fix));
            out.push(u8::from(c.ai));
            put_u32(&mut out, c.parents.len() as u32);
            for p in &c.parents {
                out.extend_from_slice(p.as_bytes());
            }
        }
        put_u32(&mut out, self.walks.len() as u32);
        for (k, seq) in &self.walks {
            out.extend_from_slice(k.tip.as_bytes());
            out.push(u8::from(k.first_parent));
            out.push(u8::from(k.since.is_some()));
            out.extend_from_slice(&k.since.unwrap_or_default().to_le_bytes());
            put_u32(&mut out, seq.len() as u32);
            for id in seq {
                put_u32(&mut out, index[id]);
            }
        }
        put_u32(&mut out, self.variants.len() as u32);
        for v in &self.variants {
            put_bytes(&mut out, v.prefix.as_bytes());
            out.push(u8::from(v.follow));
            let mut diffs: Vec<(u32, &Vec<Change>)> = v
                .diffs
                .iter()
                .filter_map(|(id, ch)| Some((*index.get(id)?, ch)))
                .collect();
            diffs.sort_unstable_by_key(|d| d.0);
            put_u32(&mut out, diffs.len() as u32);
            for (i, ch) in diffs {
                put_u32(&mut out, i);
                put_u32(&mut out, ch.len() as u32);
                for c in ch {
                    for x in [c.path, c.source, c.added, c.removed] {
                        put_u32(&mut out, x);
                    }
                }
            }
            let mut ids: Vec<&ObjectId> = v
                .lines
                .keys()
                .chain(v.raw_index.keys())
                .filter(|id| self.commits.contains_key(*id))
                .collect();
            ids.sort_unstable();
            ids.dedup();
            put_u32(&mut out, ids.len() as u32);
            let mut rec = Vec::new();
            for id in ids {
                out.extend_from_slice(id.as_bytes());
                rec.clear();
                match v.lines.get(id) {
                    Some(ch) => {
                        let skipped: Vec<u32> =
                            ch.iter().filter(|c| c.skipped).map(|c| c.path).collect();
                        put_u32s(&mut out, &skipped);
                        encode_lines(&mut rec, ch);
                    }
                    None => {
                        let (off, len, skipped) = &v.raw_index[id];
                        put_u32s(&mut out, skipped);
                        rec.extend_from_slice(&v.raw[*off as usize..(*off + *len) as usize]);
                    }
                }
                put_bytes(&mut out, &rec);
            }
        }
        put_u32(&mut out, self.summaries.len() as u32);
        for (k, d) in &self.summaries {
            out.extend_from_slice(&k.to_le_bytes());
            put_bytes(&mut out, d);
        }
        let tag = version_tag();
        crate::cache::atomic_write(&file, |tmp| {
            let mut head = Vec::with_capacity(tag.len() + 20);
            head.extend_from_slice(MAGIC);
            head.extend_from_slice(&(tag.len() as u32).to_le_bytes());
            head.extend_from_slice(tag);
            head.extend_from_slice(&content_hash(&out).to_le_bytes());
            let mut f = std::fs::File::create(tmp)?;
            std::io::Write::write_all(&mut f, &head)?;
            std::io::Write::write_all(&mut f, &out)?;
            Ok(())
        })?;
        self.dirty = false;
        Ok(())
    }
}
