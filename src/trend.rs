use crate::cache::{Cache, Key, content_hash};
use crate::model::{FileMetrics, Lang, Snapshot};
use crate::scan::{MAX_FILE_BYTES, is_skipped_dir, local_repo, resolve, wanted};
use anyhow::Result;
use gix::ObjectId;
use gix::objs::tree::EntryKind;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

const DUP_PARALLELISM: usize = 4;

type Chain = Vec<(ObjectId, Lang)>;
const INCREMENTAL_DUP_MIN: usize = 16;
/// Relative analysis cost per byte of a version (incremental, from scratch): Python reuses few subtrees.
fn unit_cost(lang: Lang) -> (u64, u64) {
    match lang {
        Lang::Python => (3, 4),
        _ => (1, 6),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    EveryCommit,
    Daily,
    EveryN(usize),
    Commits(Vec<String>),
}

#[derive(Debug, Clone)]
pub struct TrendOptions {
    pub selection: Selection,
    pub max: Option<usize>,
    pub dup_min_tokens: Option<u32>,
    pub prefix: String,
}

impl Default for TrendOptions {
    fn default() -> Self {
        TrendOptions {
            selection: Selection::Daily,
            max: None,
            dup_min_tokens: None,
            prefix: String::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Point {
    pub commit: ObjectId,
    pub tree: ObjectId,
    pub time: i64,
    pub day: i64,
}

fn point(repo: &gix::Repository, id: ObjectId) -> Result<Point> {
    let c = repo.find_commit(id)?;
    let t = c.time()?;
    Ok(Point {
        commit: id,
        tree: c.tree_id()?.detach(),
        time: t.seconds,
        day: (t.seconds + t.offset as i64).div_euclid(86_400),
    })
}

/// Snapshot commits oldest-first according to `opts`.
pub fn select(repo: &gix::Repository, rev: &str, opts: &TrendOptions) -> Result<Vec<Point>> {
    let mut pts = if let Selection::Commits(revs) = &opts.selection {
        let mut v = Vec::with_capacity(revs.len());
        for r in revs {
            v.push(point(repo, resolve(repo, r)?.0)?);
        }
        v.sort_by_key(|p| p.time);
        v
    } else {
        let (tip, _) = resolve(repo, rev)?;
        let mut chain = Vec::new();
        for info in repo.rev_walk([tip]).first_parent_only().all()? {
            chain.push(point(repo, info?.id)?);
        }
        let newest_first = match opts.selection {
            Selection::EveryCommit => chain,
            Selection::EveryN(n) => chain.into_iter().step_by(n.max(1)).collect(),
            Selection::Daily => {
                let mut v: Vec<Point> = Vec::new();
                for p in chain {
                    if v.last().is_none_or(|l| l.day != p.day) {
                        v.push(p);
                    }
                }
                v
            }
            Selection::Commits(_) => unreachable!(),
        };
        newest_first.into_iter().rev().collect()
    };
    if let Some(m) = opts.max {
        let skip = pts.len().saturating_sub(m);
        pts.drain(..skip);
    }
    Ok(pts)
}

#[derive(Debug, Clone, Copy, Default)]
struct Agg {
    files: u32,
    nloc: u64,
    nfn: u32,
    sum_ccn: u64,
    sum_cog: u64,
    max_ccn: u32,
    over: u32,
    failed: bool,
}

impl Agg {
    fn add_file(&mut self, f: &FileMetrics) {
        self.files += 1;
        self.nloc += f.lines.code as u64;
        for g in &f.functions {
            self.nfn += 1;
            self.sum_ccn += g.ccn as u64;
            self.sum_cog += g.cognitive as u64;
            self.max_ccn = self.max_ccn.max(g.ccn);
            self.over += (g.ccn > 20) as u32;
        }
    }

    fn merge(&mut self, o: &Agg) {
        self.files += o.files;
        self.nloc += o.nloc;
        self.nfn += o.nfn;
        self.sum_ccn += o.sum_ccn;
        self.sum_cog += o.sum_cog;
        self.max_ccn = self.max_ccn.max(o.max_ccn);
        self.over += o.over;
        self.failed |= o.failed;
    }

    fn snapshot(&self) -> Snapshot {
        let avg = |s: u64| {
            if self.nfn == 0 {
                0.0
            } else {
                s as f64 / self.nfn as f64
            }
        };
        Snapshot {
            commit: String::new(),
            time: 0,
            files: self.files,
            nloc: self.nloc,
            functions: self.nfn,
            avg_ccn: avg(self.sum_ccn),
            max_ccn: self.max_ccn,
            ccn_over_20: self.over,
            avg_cognitive: avg(self.sum_cog),
            dup_percent: 0.0,
            cache_hits: 0,
            cache_misses: 0,
        }
    }
}

struct Dir {
    files: Vec<(String, ObjectId, Lang)>,
    subs: Vec<(String, u32)>,
    count: u32,
}

#[derive(Default)]
struct Dirs {
    ix: HashMap<ObjectId, u32>,
    v: Vec<Dir>,
}

impl Dirs {
    fn load(&mut self, repo: &gix::Repository, id: ObjectId) -> Result<u32> {
        if let Some(&i) = self.ix.get(&id) {
            return Ok(i);
        }
        let t = repo.find_tree(id)?;
        let mut files = Vec::new();
        let mut subs = Vec::new();
        for e in t.iter() {
            let e = e?;
            let Ok(name) = std::str::from_utf8(e.filename()) else {
                continue;
            };
            match e.kind() {
                EntryKind::Tree if !is_skipped_dir(name) => {
                    subs.push((name.to_string(), e.object_id()))
                }
                EntryKind::Blob | EntryKind::BlobExecutable => {
                    if let Some(lang) = wanted(name) {
                        files.push((name.to_string(), e.object_id(), lang));
                    }
                }
                _ => {}
            }
        }
        drop(t);
        let mut count = files.len() as u32;
        let mut kids = Vec::with_capacity(subs.len());
        for (name, oid) in subs.into_iter().rev() {
            let k = self.load(repo, oid)?;
            count += self.v[k as usize].count;
            kids.push((name, k));
        }
        self.v.push(Dir {
            files,
            subs: kids,
            count,
        });
        let i = self.v.len() as u32 - 1;
        self.ix.insert(id, i);
        Ok(i)
    }

    /// Visit the dirs under `d` that `enter` accepts, depth-first in `list_tree` order, with their path prefix.
    fn walk(
        &self,
        d: u32,
        prefix: &mut String,
        enter: &mut impl FnMut(u32) -> bool,
        f: &mut impl FnMut(&Dir, &str),
    ) {
        if !enter(d) {
            return;
        }
        let dir = &self.v[d as usize];
        f(dir, prefix);
        for (name, k) in &dir.subs {
            let len = prefix.len();
            prefix.push_str(name);
            prefix.push('/');
            self.walk(*k, prefix, enter, f);
            prefix.truncate(len);
        }
    }

    /// Metric sums per dir, computed bottom-up (children always precede parents in `v`).
    fn aggs(&self, cache: &Cache, want_tokens: bool, failed: &HashSet<ObjectId>) -> Vec<Agg> {
        let own: Vec<Agg> = self
            .v
            .par_iter()
            .map(|d| {
                let mut a = Agg::default();
                for (_, oid, lang) in &d.files {
                    a.failed |= failed.contains(oid);
                    if let Some(fm) = cache.peek(Key::blob(oid.as_bytes(), *lang), want_tokens) {
                        a.add_file(&fm);
                    }
                }
                a
            })
            .collect();
        let mut out: Vec<Agg> = Vec::with_capacity(own.len());
        for (d, mut a) in self.v.iter().zip(own) {
            for (_, k) in &d.subs {
                a.merge(&out[*k as usize]);
            }
            out.push(a);
        }
        out
    }
}

fn advance(mut p: tree_sitter::Point, text: &[u8]) -> tree_sitter::Point {
    match text.iter().rposition(|&b| b == b'\n') {
        Some(i) => {
            p.row += text.iter().filter(|&&b| b == b'\n').count();
            p.column = text.len() - i - 1;
        }
        None => p.column += text.len(),
    }
    p
}

fn line_starts(src: &[u8]) -> Vec<usize> {
    let mut v = vec![0];
    v.extend(
        src.iter()
            .enumerate()
            .filter(|(_, b)| **b == b'\n')
            .map(|(i, _)| i + 1),
    );
    if *v.last().unwrap() != src.len() {
        v.push(src.len());
    }
    v
}

/// Line-diff edits turning `old` into `new`, in the order `Tree::edit` must apply them.
fn edits_between(old: &[u8], new: &[u8]) -> Vec<tree_sitter::InputEdit> {
    use gix_imara_diff::{Algorithm, Diff, InternedInput, sources::byte_lines};
    let input = InternedInput::new(byte_lines(old), byte_lines(new));
    let diff = Diff::compute(Algorithm::Histogram, &input);
    let (lo, ln) = (line_starts(old), line_starts(new));
    let mut out = Vec::new();
    let cont = |b: u8| b & 0xC0 == 0x80;
    for h in diff.hunks() {
        let (o0, o1) = (lo[h.before.start as usize], lo[h.before.end as usize]);
        let (n0, n1) = (ln[h.after.start as usize], ln[h.after.end as usize]);
        let (a, b) = (&old[o0..o1], &new[n0..n1]);
        let mut p = a.iter().zip(b).take_while(|(x, y)| x == y).count();
        while p > 0 && (p < a.len() && cont(a[p]) || p < b.len() && cont(b[p])) {
            p -= 1;
        }
        let mut q = a[p..]
            .iter()
            .rev()
            .zip(b[p..].iter().rev())
            .take_while(|(x, y)| x == y)
            .count();
        while q > 0 && (cont(a[a.len() - q]) || cont(b[b.len() - q])) {
            q -= 1;
        }
        let start = advance(tree_sitter::Point::new(h.after.start as usize, 0), &b[..p]);
        out.push(tree_sitter::InputEdit {
            start_byte: n0 + p,
            old_end_byte: n0 + a.len() - q,
            new_end_byte: n1 - q,
            start_position: start,
            old_end_position: advance(start, &a[p..a.len() - q]),
            new_end_position: advance(start, &b[p..b.len() - q]),
        });
    }
    out
}

/// Analyze successive versions of one path, reparsing and re-walking each from the previous version.
fn analyze_chain(
    repo: &gix::Repository,
    path: &str,
    chain: &[(ObjectId, Lang)],
    cache: &Cache,
    want_tokens: bool,
) {
    type Last = (
        Vec<u8>,
        tree_sitter::Tree,
        Lang,
        crate::lang::Memo,
        Arc<FileMetrics>,
    );
    let mut prev: Option<Last> = None;
    for &(oid, lang) in chain {
        let Ok(mut blob) = repo.find_blob(oid) else {
            cache.note_failure();
            continue;
        };
        if blob.data.len() > MAX_FILE_BYTES {
            cache.note_skipped(path);
            continue;
        }
        let src = std::mem::take(&mut blob.data);
        drop(blob);
        let bk = Key::blob(oid.as_bytes(), lang);
        let h = content_hash(&src);
        let ck = Key::content(h, lang);
        if let Some(fm) = cache.peek(ck, want_tokens) {
            cache.insert(bk, fm, want_tokens);
            continue;
        }
        let last = prev.take().filter(|p| p.2 == lang);
        let edited = last.as_ref().map(|(osrc, tree, ..)| {
            let mut t = tree.clone();
            for e in &edits_between(osrc, &src) {
                t.edit(e);
            }
            t
        });
        let p = last
            .as_ref()
            .zip(edited.as_ref())
            .map(|((osrc, _, _, memo, fm), tree)| crate::lang::Prev {
                tree,
                src: osrc,
                tokens: &fm.tokens,
                memo,
            });
        match crate::lang::analyze_incremental(path, lang, &src, want_tokens, h, p) {
            Ok((mut fm, tree, memo)) => {
                fm.content_hash = h;
                fm.path.clear();
                let fm = Arc::new(fm);
                cache.insert(ck, fm.clone(), want_tokens);
                cache.insert(bk, fm.clone(), want_tokens);
                prev = Some((src, tree, lang, memo, fm));
            }
            Err(_) => cache.note_failure(),
        }
    }
}

/// Analyze `todo` blobs once each; versions of the same path are parsed incrementally in order.
pub(crate) fn analyze_todo(
    tsr: &gix::ThreadSafeRepository,
    todo: &[(String, ObjectId, Lang)],
    cache: &Cache,
    want_tokens: bool,
) {
    let sizes: Vec<u64> = todo
        .par_iter()
        .map_init(
            || tsr.to_thread_local(),
            |r, (_, oid, _)| r.find_header(*oid).map_or(0, |h| h.size()),
        )
        .collect();
    let mut ix: HashMap<&str, usize> = HashMap::new();
    let mut chains: Vec<(&str, Vec<usize>)> = Vec::new();
    for (i, (path, _, _)) in todo.iter().enumerate() {
        let c = *ix.entry(path).or_insert_with(|| {
            chains.push((path, Vec::new()));
            chains.len() - 1
        });
        chains[c].1.push(i);
    }
    let work: u64 = todo
        .iter()
        .zip(&sizes)
        .map(|((_, _, l), n)| n * unit_cost(*l).0)
        .sum();
    let cap = (work / (rayon::current_num_threads() as u64 * 4)).max(1);
    let mut segs: Vec<(u64, &str, Chain)> = Vec::new();
    for (path, ids) in chains {
        let mut cost = 0;
        let mut seg = Vec::new();
        for i in ids {
            if cost >= cap {
                segs.push((cost, path, std::mem::take(&mut seg)));
                cost = 0;
            }
            let (inc, fresh) = unit_cost(todo[i].2);
            cost += sizes[i] * if seg.is_empty() { fresh } else { inc };
            seg.push((todo[i].1, todo[i].2));
        }
        segs.push((cost, path, seg));
    }
    segs.sort_by_key(|s| std::cmp::Reverse(s.0));
    segs.par_iter().with_max_len(1).for_each_init(
        || local_repo(tsr),
        |r, (_, path, seg)| analyze_chain(r, path, seg, cache, want_tokens),
    );
}

/// Metrics over history at `rev`, oldest snapshot first; the cache makes unchanged blobs free.
pub fn trend(repo: &Path, rev: &str, opts: &TrendOptions, cache: &Cache) -> Result<Vec<Snapshot>> {
    let (tsr, _) = crate::history::discover(repo)?;
    let local = local_repo(&tsr);
    let mut pts = select(&local, rev, opts)?;
    if !opts.prefix.is_empty() {
        for p in &mut pts {
            p.tree = crate::history::subtree(&local, p.tree, &opts.prefix)?.id;
        }
    }
    let want_tokens = opts.dup_min_tokens.is_some();
    let mut tree_ix: HashMap<ObjectId, usize> = HashMap::new();
    let mut trees = Vec::new();
    let snap_tree: Vec<usize> = pts
        .iter()
        .map(|p| {
            *tree_ix.entry(p.tree).or_insert_with(|| {
                trees.push(p.tree);
                trees.len() - 1
            })
        })
        .collect();
    let dup = opts.dup_min_tokens;
    let cached: Vec<Option<Snapshot>> = trees
        .iter()
        .map(|t| cache.get_snapshot(t.as_bytes(), dup))
        .collect();
    let mut dirs = Dirs::default();
    let roots: Vec<Option<u32>> = trees
        .iter()
        .zip(&cached)
        .map(|(t, c)| match c {
            Some(_) => Ok(None),
            None => dirs.load(&local, *t).map(Some),
        })
        .collect::<Result<_>>()?;
    let mut seen = HashSet::new();
    let mut done = vec![false; dirs.v.len()];
    let mut todo = Vec::new();
    let mut prefix = String::new();
    let misses: Vec<u32> = snap_tree
        .iter()
        .map(|&t| {
            let mut m = 0;
            if let Some(root) = roots[t] {
                let mut new = |d: u32| !std::mem::replace(&mut done[d as usize], true);
                dirs.walk(root, &mut prefix, &mut new, &mut |d, pre| {
                    for (name, oid, lang) in &d.files {
                        let k = Key::blob(oid.as_bytes(), *lang);
                        if seen.insert(k) && cache.get(k, want_tokens).is_none() {
                            todo.push((format!("{pre}{name}"), *oid, *lang));
                            m += 1;
                        }
                    }
                });
            }
            m
        })
        .collect();
    drop(seen);
    analyze_todo(&tsr, &todo, cache, want_tokens);
    let failed: HashSet<ObjectId> = todo
        .into_iter()
        .filter(|(_, oid, lang)| {
            cache
                .peek(Key::blob(oid.as_bytes(), *lang), want_tokens)
                .is_none()
                && local
                    .find_header(*oid)
                    .map_or(true, |h| h.size() <= MAX_FILE_BYTES as u64)
        })
        .map(|(_, oid, _)| oid)
        .collect();
    let aggs_by_dir = dirs.aggs(cache, want_tokens, &failed);
    let finish = |i: usize, dup_percent: f64| -> Snapshot {
        let a = &aggs_by_dir[roots[i].expect("uncached tree has a root") as usize];
        let s = Snapshot {
            dup_percent,
            ..a.snapshot()
        };
        if !a.failed {
            cache.put_snapshot(trees[i].as_bytes(), dup, s.clone());
        }
        s
    };
    let mut aggs: Vec<Option<Snapshot>> = cached.clone();
    let todo_trees: Vec<usize> = (0..trees.len()).filter(|&i| cached[i].is_none()).collect();
    if let Some(min) = dup {
        let k = DUP_PARALLELISM.min(rayon::current_num_threads()).max(1);
        let files_of = |i: usize| -> Vec<(String, (ObjectId, Lang), Arc<FileMetrics>)> {
            let mut list = Vec::new();
            let root = roots[i].expect("uncached tree has a root");
            dirs.walk(root, &mut String::new(), &mut |_| true, &mut |d, pre| {
                for (name, oid, lang) in &d.files {
                    list.push((format!("{pre}{name}"), *oid, *lang));
                }
            });
            list.into_iter()
                .filter_map(|(path, oid, lang)| {
                    let fm = cache.peek(Key::blob(oid.as_bytes(), lang), true)?;
                    Some((path, (oid, lang), fm))
                })
                .collect()
        };
        let done: Vec<(usize, Snapshot)> = if todo_trees.len() < k * INCREMENTAL_DUP_MIN {
            todo_trees
                .par_iter()
                .with_max_len(1)
                .map(|&i| {
                    let files = files_of(i);
                    let refs: Vec<&FileMetrics> = files.iter().map(|f| &*f.2).collect();
                    (i, finish(i, crate::dup::percent(&refs, min)))
                })
                .collect()
        } else {
            let chunks: Vec<&[usize]> = todo_trees.chunks(todo_trees.len().div_ceil(k)).collect();
            chunks
                .par_iter()
                .with_max_len(1)
                .flat_map_iter(|chunk| {
                    let mut inc = crate::dup::Incremental::new(min);
                    chunk
                        .iter()
                        .map(|&i| (i, finish(i, inc.update(files_of(i)))))
                        .collect::<Vec<_>>()
                })
                .collect()
        };
        for (i, s) in done {
            aggs[i] = Some(s);
        }
    } else {
        for i in todo_trees {
            aggs[i] = Some(finish(i, 0.0));
        }
    }
    let aggs: Vec<Snapshot> = aggs
        .into_iter()
        .map(|s| s.expect("every tree computed"))
        .collect();
    Ok(pts
        .iter()
        .zip(snap_tree)
        .zip(misses)
        .map(|((p, t), m)| {
            let listed = match roots[t] {
                Some(r) => dirs.v[r as usize].count,
                None => aggs[t].files,
            };
            Snapshot {
                commit: p.commit.to_string(),
                time: p.time,
                cache_hits: listed.saturating_sub(m),
                cache_misses: m,
                ..aggs[t].clone()
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{FileMetrics, FunctionMetrics, LineCounts};
    use std::path::PathBuf;

    fn bench(path: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("bench")
            .join(path)
    }

    fn target() -> Option<gix::Repository> {
        gix::open(bench("targets/mixed")).ok()
    }

    fn opts(selection: Selection, max: Option<usize>) -> TrendOptions {
        TrendOptions {
            selection,
            max,
            ..Default::default()
        }
    }

    #[test]
    fn selection_modes() {
        let Some(repo) = target() else { return };
        let all = select(&repo, "HEAD", &opts(Selection::EveryCommit, None)).unwrap();
        let head = resolve(&repo, "HEAD").unwrap().0;
        assert_eq!(all.last().unwrap().commit, head);
        let daily = select(&repo, "HEAD", &opts(Selection::Daily, None)).unwrap();
        assert!(daily.len() < all.len());
        assert!(daily.windows(2).all(|w| w[0].day != w[1].day));
        assert_eq!(daily.last().unwrap().commit, head);
        let n = select(&repo, "HEAD", &opts(Selection::EveryN(10), Some(5))).unwrap();
        assert_eq!(n.len(), 5);
        assert_eq!(n.last().unwrap().commit, head);
        assert_eq!(n[3].commit, all[all.len() - 11].commit);
        let c = select(
            &repo,
            "HEAD",
            &opts(
                Selection::Commits(vec!["HEAD~3".into(), "HEAD".into()]),
                None,
            ),
        )
        .unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(c[1].commit, head);
    }

    #[test]
    fn shallow_history_and_prefix() {
        let root = crate::history::tests::shallow();
        let repo = gix::open(root).unwrap();
        assert_eq!(
            select(&repo, "HEAD", &opts(Selection::EveryCommit, None))
                .unwrap()
                .len(),
            2
        );
        let o = TrendOptions {
            prefix: "pkg/".into(),
            ..opts(Selection::EveryCommit, None)
        };
        let v = trend(&root.join("pkg"), "HEAD", &o, &Cache::in_memory()).unwrap();
        assert_eq!(
            v.iter().map(|s| (s.files, s.nloc)).collect::<Vec<_>>(),
            [(1, 3), (1, 4)]
        );
    }

    #[test]
    fn failed_blob_snapshot_not_cached() {
        use crate::history::tests::{commit, git, scratch, write};
        let dir = scratch("trend-failed");
        let who = ("Ann", "ann@x.com");
        git(&dir, &["init", "-q", "-b", "main"], who, 1);
        write(&dir, "a.py", "x = 1\n");
        write(&dir, "b.py", "y = 2\n");
        commit(&dir, "init", who, 1);
        let repo = gix::open(&dir).unwrap();
        let tree = resolve(&repo, "HEAD").unwrap().1;
        let o = opts(Selection::Commits(vec!["HEAD".into()]), None);
        let c = Cache::in_memory();
        trend(&dir, "HEAD", &o, &c).unwrap();
        assert!(c.get_snapshot(tree.as_bytes(), None).is_some());
        let blob = repo
            .find_tree(tree)
            .unwrap()
            .find_entry("b.py")
            .unwrap()
            .object_id()
            .to_string();
        std::fs::remove_file(dir.join(".git/objects").join(&blob[..2]).join(&blob[2..])).unwrap();
        let c = Cache::in_memory();
        let v = trend(&dir, "HEAD", &o, &c).unwrap();
        assert_eq!(v[0].files, 1);
        assert!(c.get_snapshot(tree.as_bytes(), None).is_none());
    }

    #[test]
    fn aggregate_counts() {
        let f = |ccn: u32| FunctionMetrics {
            name: "f".into(),
            start_line: 1,
            end_line: 2,
            nloc: 2,
            ccn,
            cognitive: ccn * 2,
            ..Default::default()
        };
        let fm = FileMetrics {
            imports: Vec::new(),
            path: String::new(),
            lang: Lang::Rust,
            content_hash: 0,
            lines: LineCounts {
                code: 40,
                comment: 0,
                blank: 0,
            },
            functions: vec![f(1), f(25), f(4)],
            tokens: vec![],
        };
        let mut a = Agg::default();
        a.add_file(&fm);
        a.add_file(&fm);
        let s = a.snapshot();
        assert_eq!(
            (s.files, s.nloc, s.functions, s.max_ccn, s.ccn_over_20),
            (2, 80, 6, 25, 2)
        );
        assert!((s.avg_ccn - 10.0).abs() < 1e-9 && (s.avg_cognitive - 20.0).abs() < 1e-9);
    }

    #[test]
    fn trend_matches_scan_and_reuses_cache() {
        let root = bench("targets/mixed");
        if target().is_none() {
            return;
        }
        let dir = bench("out/trend/trend-test");
        let _ = std::fs::remove_file(dir.join("cache.bin"));
        let _ = std::fs::remove_file(dir.join("snapshots.bin"));
        let o = opts(
            Selection::Commits(vec!["HEAD~1".into(), "HEAD".into()]),
            None,
        );
        let c = Cache::open(&dir);
        let v = trend(&root, "HEAD", &o, &c).unwrap();
        assert_eq!(v.len(), 2);
        assert!(v[0].cache_misses > 0);
        assert!(v[1].cache_hits > v[1].cache_misses);
        c.save().unwrap();
        let files = crate::scan::scan_tree(&root, "HEAD", &c, false).unwrap();
        let mut sum = Agg::default();
        for f in &files {
            sum.add_file(f);
        }
        let a = sum.snapshot();
        assert_eq!(
            (a.files, a.nloc, a.functions),
            (v[1].files, v[1].nloc, v[1].functions)
        );
        assert_eq!(a.max_ccn, v[1].max_ccn);
        let c2 = Cache::open(&dir);
        let w = trend(&root, "HEAD", &o, &c2).unwrap();
        assert!(
            w.iter()
                .all(|s| s.cache_misses == 0 && s.cache_hits == s.files)
        );
        assert_eq!(w[1].commit, v[1].commit);
        assert_eq!(w[1].nloc, v[1].nloc);
        assert_eq!(c2.len(), c.len());
    }

    /// Analyze every blob of `repo`'s selected snapshots the way `trend` does and compare each with a fresh analysis.
    fn check_incremental(repo: &str, selection: Selection, max: Option<usize>) -> usize {
        let root = bench("targets").join(repo);
        let Ok((tsr, _)) = crate::history::discover(&root) else {
            return 0;
        };
        let local = local_repo(&tsr);
        let pts = select(&local, "HEAD", &opts(selection, max)).unwrap();
        let mut dirs = Dirs::default();
        let mut done = Vec::new();
        let mut todo = Vec::new();
        let mut seen = HashSet::new();
        for p in &pts {
            let r = dirs.load(&local, p.tree).unwrap();
            done.resize(dirs.v.len(), false);
            let mut new = |d: u32| !std::mem::replace(&mut done[d as usize], true);
            dirs.walk(r, &mut String::new(), &mut new, &mut |d, pre| {
                for (name, oid, lang) in &d.files {
                    if seen.insert(*oid) {
                        todo.push((format!("{pre}{name}"), *oid, *lang));
                    }
                }
            });
        }
        let cache = Cache::in_memory();
        analyze_todo(&tsr, &todo, &cache, true);
        todo.par_iter().for_each_init(
            || local_repo(&tsr),
            |r, (path, oid, lang)| {
                let src = r.find_blob(*oid).unwrap().data.clone();
                if src.len() > MAX_FILE_BYTES {
                    return;
                }
                let got = cache.peek(Key::blob(oid.as_bytes(), *lang), true);
                match crate::lang::analyze(path, *lang, &src, true) {
                    Ok(mut want) => {
                        want.path.clear();
                        let got = got.unwrap_or_else(|| panic!("{repo} {path} {oid} missing"));
                        assert_eq!(
                            format!("{got:?}"),
                            format!("{want:?}"),
                            "{repo} {path} {oid}"
                        );
                    }
                    Err(_) => assert!(got.is_none()),
                }
            },
        );
        todo.len()
    }

    /// Analyze `versions` of one path as `analyze_chain` does, asserting each equals a fresh analysis; returns replayed bytes.
    fn replay_chain(path: &str, lang: Lang, versions: &[Vec<u8>]) -> usize {
        let mut replayed = 0;
        let mut prev: Option<(tree_sitter::Tree, crate::lang::Memo, FileMetrics)> = None;
        for (i, v) in versions.iter().enumerate() {
            let edited = prev.as_ref().map(|(t, ..)| {
                let mut t = t.clone();
                for e in &edits_between(&versions[i - 1], v) {
                    t.edit(e);
                }
                t
            });
            let p = prev
                .as_ref()
                .zip(edited.as_ref())
                .map(|((_, memo, fm), tree)| crate::lang::Prev {
                    tree,
                    src: &versions[i - 1],
                    tokens: &fm.tokens,
                    memo,
                });
            let h = content_hash(v);
            let (fm, tree, memo) =
                crate::lang::analyze_incremental(path, lang, v, true, h, p).unwrap();
            let want = crate::lang::analyze(path, lang, v, true).unwrap();
            assert_eq!(format!("{fm:?}"), format!("{want:?}"), "{path} version {i}");
            replayed += memo.replayed;
            prev = Some((tree, memo, fm));
        }
        replayed
    }

    /// Apply `steps` (find, replace) cumulatively to `base`, keeping every intermediate version.
    fn versions(base: &str, steps: &[(&str, &str)]) -> Vec<Vec<u8>> {
        let mut cur = base.to_string();
        let mut out = vec![cur.clone().into_bytes()];
        for (a, b) in steps {
            assert!(cur.contains(a), "{a}");
            cur = cur.replacen(a, b, 1);
            out.push(cur.clone().into_bytes());
        }
        out
    }

    #[test]
    fn replay_keeps_nested_clock_counts() {
        let ts = "describe(\"t\", () => {\n  it(\"waits\", async () => {\n    await new Promise((r) => setTimeout(r, 10));\n    expect(Date.now()).toBeTruthy();\n  });\n});\n";
        let steps = [("  it(", "  const q = 1;\n  it(")];
        assert!(replay_chain("a.test.ts", Lang::TypeScript, &versions(ts, &steps)) > 0);
        let rs = "fn helper() {\n    fn inner() {\n        std::thread::sleep(std::time::Duration::from_millis(5));\n    }\n    inner();\n}\n";
        let steps = [("    inner();", "    let q = 1;\n    inner();")];
        replay_chain("tests/a.rs", Lang::Rust, &versions(rs, &steps));
    }

    #[test]
    fn replay_matches_fresh() {
        let py = r#"import os

def helper(x):
    if x and os.path:
        return helper(x - 1)
    return 0

class Store:
    """Doc."""

    def get(self, key, default=None):
        for k in self.keys:
            if k == key:
                return self.get(k)
        return default

    @property
    def size(self):
        def inner(y):
            while y:
                y -= 1
            return y
        return inner(len(self.keys))

    def put(self, key, value):
        try:
            self.keys.append(key)
        except ValueError:
            pass
        return value if value else None

def tail(a, b):
    return [i for i in a if i in b]
"#;
        let ts = r#"export class Store {
  private keys: string[] = [];

  get(key: string, fallback?: string): string | undefined {
    for (const k of this.keys) {
      if (k === key && fallback) {
        return this.get(k);
      }
    }
    return fallback ?? undefined;
  }

  put(key: string): void {
    const cb = (x: number) => {
      if (x > 1) {
        return x || 2;
      }
      return 0;
    };
    this.keys.push(key);
    cb(1);
  }
}

export function helper(n: number): number {
  return n > 0 ? helper(n - 1) : 0;
}

describe("store", () => {
  it("gets", () => {
    const s = new Store();
    expect(s.get("a")).toBe(undefined);
  });
  it("puts", () => {
    const s = new Store();
    s.put("a");
    expect(s.get("a", "b")).toBe("a");
  });
});
"#;
        let rs = r#"use std::collections::HashMap;

pub struct Store {
    keys: HashMap<String, u32>,
}

impl Store {
    pub fn get(&self, key: &str) -> Option<u32> {
        match self.keys.get(key) {
            Some(v) if *v > 1 => Some(*v),
            Some(_) => None,
            None => self.get("fallback"),
        }
    }

    pub fn put(&mut self, key: String, v: u32) {
        let f = |x: u32| if x > 1 { x } else { 0 };
        self.keys.insert(key, f(v));
    }
}

fn helper(n: u32) -> u32 {
    if n > 0 && n < 100 { helper(n - 1) } else { 0 }
}
"#;
        let py_steps = [
            ("import os\n", "import os\nimport sys\n\n# note\n"),
            (
                "        return default\n",
                "        return default or None\n",
            ),
            ("class Store:", "class Store2:"),
            ("            return y\n", "            return y + 1\n"),
            ("def tail(a, b):", "def tail(a, b, c=1):"),
            (
                "    def put(self",
                "    def extra(self):\n        return self.put(1, 2)\n\n    def put(self",
            ),
            (
                "        return helper(x - 1)\n",
                "        return tail(x, x)\n",
            ),
            (
                "def tail(a, b, c=1):\n    return",
                "def tail(a, b, c=1):\n    return helper(a) or",
            ),
        ];
        let ts_steps = [
            ("export class Store {", "// header\n\nexport class Store {"),
            (
                "    this.keys.push(key);",
                "    this.keys.push(key);\n    this.keys.sort();",
            ),
            ("return n > 0", "return n >= 0"),
            (
                "    expect(s.get(\"a\")).toBe(undefined);",
                "    expect(s.get(\"z\")).toBe(undefined);",
            ),
            ("export class Store {", "export class Store2 {"),
            (
                "  it(\"puts\"",
                "  it(\"more\", () => {\n    if (true && false) { helper(1); }\n  });\n  it(\"puts\"",
            ),
            ("const cb = (x: number)", "const cb2 = (x: number)"),
        ];
        let rs_steps = [
            (
                "use std::collections::HashMap;",
                "use std::collections::HashMap;\nuse std::fmt;",
            ),
            (
                "            Some(_) => None,",
                "            Some(_) => None,\n            Some(0) => Some(0),",
            ),
            ("impl Store {", "impl Store2 {"),
            ("fn helper(n: u32)", "fn helper2(n: u32)"),
            ("helper(n - 1)", "helper2(n - 1)"),
        ];
        let mut n = vec![replay_chain("a.py", Lang::Python, &versions(py, &py_steps))];
        for (path, lang) in [
            ("a.ts", Lang::TypeScript),
            ("a.tsx", Lang::Tsx),
            ("a.js", Lang::JavaScript),
        ] {
            let src = if lang == Lang::JavaScript {
                ts.replace(": string[]", "").replace("private ", "")
            } else {
                ts.to_string()
            };
            n.push(replay_chain(path, lang, &versions(&src, &ts_steps)));
        }
        n.push(replay_chain("a.rs", Lang::Rust, &versions(rs, &rs_steps)));
        eprintln!("replayed {n:?}");
        assert!(n.iter().all(|&b| b > 0), "{n:?}");
    }

    #[test]
    fn incremental_matches_fresh_daily() {
        check_incremental("flask", Selection::Daily, Some(40));
        check_incremental("zod", Selection::Daily, Some(20));
    }

    #[test]
    #[ignore]
    fn incremental_matches_fresh_history() {
        let max = std::env::var("TRACKIT_INC_MAX").map_or(400, |v| v.parse().unwrap());
        for repo in ["mixed", "fastapi", "flask", "zod"] {
            for sel in [Selection::Daily, Selection::EveryCommit] {
                let n = check_incremental(repo, sel.clone(), Some(max));
                eprintln!("{repo} {sel:?}: {n} blobs match");
            }
        }
    }

    /// Versions of one path at the daily snapshots of a target repo, oldest first, deduplicated.
    fn path_versions(repo: &str, path: &str) -> Vec<Vec<u8>> {
        let repo = gix::open(bench("targets").join(repo)).unwrap();
        let pts = select(&repo, "HEAD", &TrendOptions::default()).unwrap();
        let mut out: Vec<Vec<u8>> = Vec::new();
        for p in pts {
            let mut tree = repo.find_tree(p.tree).unwrap();
            let Ok(Some(e)) = tree.peel_to_entry_by_path(path) else {
                continue;
            };
            let data = repo.find_blob(e.object_id()).unwrap().data.clone();
            if out.last() != Some(&data) {
                out.push(data);
            }
        }
        out
    }

    /// Time one path's daily versions analyzed from scratch, with incremental parsing, and with walk replay.
    #[test]
    #[ignore]
    fn chain_bench() {
        let repo = std::env::var("TRACKIT_BENCH_REPO").unwrap_or("mixed".into());
        let path = std::env::var("TRACKIT_BENCH_FILE").unwrap();
        let lang = crate::lang::detect(&path).unwrap();
        let vs = path_versions(&repo, &path);
        let edit = |tree: &tree_sitter::Tree, a: &[u8], b: &[u8]| {
            let mut t = tree.clone();
            for e in &edits_between(a, b) {
                t.edit(e);
            }
            t
        };
        for _ in 0..3 {
            let s = std::time::Instant::now();
            for v in &vs {
                crate::lang::analyze(&path, lang, v, true).unwrap();
            }
            let fresh = s.elapsed();
            let s = std::time::Instant::now();
            let mut prev: Option<tree_sitter::Tree> = None;
            for (i, v) in vs.iter().enumerate() {
                let old = prev.as_ref().map(|t| edit(t, &vs[i - 1], v));
                prev = Some(
                    crate::lang::analyze_with(&path, lang, v, true, old.as_ref())
                        .unwrap()
                        .1,
                );
            }
            let incr = s.elapsed();
            let s = std::time::Instant::now();
            let mut prev: Option<(tree_sitter::Tree, crate::lang::Memo, FileMetrics)> = None;
            let mut replayed = 0;
            for (i, v) in vs.iter().enumerate() {
                let old = prev.as_ref().map(|t| edit(&t.0, &vs[i - 1], v));
                let p = prev
                    .as_ref()
                    .zip(old.as_ref())
                    .map(|((_, memo, fm), tree)| crate::lang::Prev {
                        tree,
                        src: &vs[i - 1],
                        tokens: &fm.tokens,
                        memo,
                    });
                let (fm, t, m) =
                    crate::lang::analyze_incremental(&path, lang, v, true, 0, p).unwrap();
                replayed += m.replayed;
                prev = Some((t, m, fm));
            }
            let replay = s.elapsed();
            let bytes: usize = vs.iter().map(|v| v.len()).sum();
            eprintln!(
                "{} versions {bytes} bytes: fresh {fresh:?} incremental {incr:?} replay {replay:?} ({replayed} bytes replayed)",
                vs.len()
            );
        }
    }

    #[test]
    #[ignore]
    fn bench_mixed() {
        let root = bench("targets/mixed");
        let dir = bench("out/trend/bench-cache");
        let _ = std::fs::remove_file(dir.join("cache.bin"));
        let dup = std::env::var("TRACKIT_BENCH_DUP")
            .ok()
            .map(|v| v.parse().unwrap());
        let want = dup.is_some();
        let t = std::time::Instant::now;
        let c = Cache::open(&dir);
        let s = t();
        let w = crate::scan::scan_worktree(&root, &c, want);
        eprintln!(
            "worktree cold: {} files {:?} stats {:?}",
            w.len(),
            s.elapsed(),
            c.stats()
        );
        let s = t();
        crate::scan::scan_worktree(&root, &c, want);
        eprintln!(
            "worktree warm (in-mem): {:?} stats {:?}",
            s.elapsed(),
            c.stats()
        );
        c.save().unwrap();
        let s = t();
        let c = Cache::open(&dir);
        let n = c.len();
        eprintln!("cache load {} entries: {:?}", n, s.elapsed());
        let s = t();
        crate::scan::scan_worktree(&root, &c, want);
        eprintln!(
            "worktree warm (from disk): {:?} stats {:?}",
            s.elapsed(),
            c.stats()
        );
        let s = t();
        let h = crate::scan::scan_tree(&root, "HEAD", &Cache::in_memory(), want).unwrap();
        eprintln!("scan_tree HEAD cold: {} files {:?}", h.len(), s.elapsed());
        let mut sels = vec![("daily", Selection::Daily)];
        if std::env::var("TRACKIT_BENCH_EVERY").is_ok() {
            sels.push(("every", Selection::EveryCommit));
        }
        for (label, sel) in sels {
            let o = TrendOptions {
                selection: sel,
                dup_min_tokens: dup,
                ..Default::default()
            };
            let c = Cache::open(&dir);
            let s = t();
            let v = trend(&root, "HEAD", &o, &c).unwrap();
            let (h, m) = v
                .iter()
                .fold((0, 0), |a, x| (a.0 + x.cache_hits, a.1 + x.cache_misses));
            eprintln!(
                "trend {label} run1: {} snapshots {:?} hits {h} misses {m} hit-rate {:.1}%",
                v.len(),
                s.elapsed(),
                100.0 * h as f64 / (h + m).max(1) as f64
            );
            let s = t();
            c.save().unwrap();
            eprintln!("  save {} entries: {:?}", c.len(), s.elapsed());
            let c = Cache::open(&dir);
            let s = t();
            let v2 = trend(&root, "HEAD", &o, &c).unwrap();
            let m2: u32 = v2.iter().map(|x| x.cache_misses).sum();
            eprintln!("trend {label} warm: {:?} misses {m2}", s.elapsed());
            eprintln!("  last: {:?}", v.last().unwrap());
        }
    }
}
