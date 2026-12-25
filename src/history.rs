use crate::model::*;
use gix::bstr::ByteSlice;
use gix::diff::tree_with_rewrites::Change as TreeChange;
use gix::hash::ObjectId;
use gix::objs::TreeRefIter;
use gix::revision::walk::{CommitTimeOrder, Sorting};
use std::collections::HashMap;
use std::ops::ControlFlow;
use std::path::Path;

mod attr;
mod lines;
mod numstat;
mod owner;
mod pack;
mod store;

use store::{Change, Commit, LineChange, NONE, SKIPPED, Store, Strings, WalkKey};

#[derive(Debug, Clone)]
pub struct HistoryOpts {
    pub max_commits: Option<u32>,
    pub since: Option<i64>,
    pub min_shared: u32,
    pub max_changeset: u32,
    pub first_parent: bool,
    pub diff_merges: bool,
    pub follow_renames: bool,
    pub ignore_bots: bool,
    pub bot_patterns: Vec<String>,
    pub ignore_paths: Vec<String>,
    pub max_coupling: usize,
    pub period_days: u32,
    pub prefix: String,
    pub line_metrics: bool,
    pub rework_days: u32,
    pub island_threshold: f64,
    pub former: Vec<String>,
    pub module_depth: usize,
}

impl Default for HistoryOpts {
    fn default() -> Self {
        Self {
            max_commits: None,
            since: None,
            min_shared: 5,
            max_changeset: 30,
            first_parent: false,
            diff_merges: false,
            follow_renames: true,
            ignore_bots: true,
            bot_patterns: ["[bot]", "dependabot", "renovate", "github-actions"]
                .map(String::from)
                .to_vec(),
            ignore_paths: [
                "package-lock.json",
                "npm-shrinkwrap.json",
                "pnpm-lock.yaml",
                "go.sum",
                "go.work.sum",
                "packages.lock.json",
                "Package.resolved",
                "*.lock",
                "*.min.js",
                "*.min.css",
                "*.map",
                "dist/",
                "build/",
                "node_modules/",
            ]
            .map(String::from)
            .to_vec(),
            max_coupling: 500,
            period_days: 14,
            prefix: String::new(),
            line_metrics: true,
            rework_days: 21,
            island_threshold: 0.95,
            former: Vec::new(),
            module_depth: 1,
        }
    }
}

struct Meta {
    id: ObjectId,
    time: i64,
    author: u32,
    fix: bool,
}

struct FileChange {
    path: String,
    source: Option<String>,
    added: u32,
    removed: u32,
}

#[derive(Default)]
struct Acc {
    commits: u32,
    small: u32,
    fix_commits: u32,
    by: HashMap<u32, owner::Contrib>,
    creator: u32,
    added: u64,
    removed: u64,
    first: i64,
    last: i64,
    entropy: f64,
}

struct Worker {
    repo: gix::Repository,
    cache: gix::diff::blob::Platform,
    state: gix::diff::tree::State,
    differ: numstat::Differ,
    odb: pack::Reader,
}

/// Discover the repository containing `path` and return it with `path` relative to the workdir ("" or "dir/").
pub fn discover(path: &Path) -> anyhow::Result<(gix::ThreadSafeRepository, String)> {
    let sync = gix::ThreadSafeRepository::discover(path)?;
    let local = sync.to_thread_local();
    let Some(workdir) = local.workdir() else {
        return Ok((sync, String::new()));
    };
    let full = path.canonicalize()?;
    let rel = full
        .strip_prefix(workdir.canonicalize()?)
        .map_err(|_| anyhow::anyhow!("{} is outside {}", path.display(), workdir.display()))?;
    let prefix = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned() + "/")
        .collect();
    Ok((sync, prefix))
}

/// Any displayable error as an `anyhow::Error`.
pub(crate) fn err(e: impl std::fmt::Display) -> anyhow::Error {
    anyhow::anyhow!("{e}")
}

/// `path` without leading "./".
pub(crate) fn rel(path: &str) -> &str {
    path.trim_start_matches("./")
}

/// Newest-first walk order, cut off at `since` when given.
pub(crate) fn sorting(since: Option<i64>) -> Sorting {
    let order = CommitTimeOrder::NewestFirst;
    match since {
        Some(seconds) => Sorting::ByCommitTimeCutoff { order, seconds },
        None => Sorting::ByCommitTime(order),
    }
}

/// Entry `name` of the raw tree `data`.
pub(crate) fn tree_entry(
    data: &[u8],
    kind: gix::hash::Kind,
    name: &[u8],
) -> Option<(ObjectId, gix::objs::tree::EntryMode)> {
    TreeRefIter::from_bytes(data, kind)
        .filter_map(Result::ok)
        .find(|e| e.filename == name)
        .map(|e| (e.oid.to_owned(), e.mode))
}

struct Ignore<'a> {
    patterns: &'a [String],
    memo: Vec<u8>,
}

impl<'a> Ignore<'a> {
    fn new(patterns: &'a [String]) -> Self {
        Self {
            patterns,
            memo: Vec::new(),
        }
    }

    /// `ignored` of interned path `path`, computed once per id.
    fn hit(&mut self, strings: &Strings, path: u32) -> bool {
        let i = path as usize;
        if self.memo.len() <= i {
            self.memo.resize(strings.len(), 0);
        }
        if self.memo[i] == 0 {
            self.memo[i] = 1 + u8::from(ignored(strings.get(path), self.patterns));
        }
        self.memo[i] == 2
    }
}

const CACHE_BYTES: usize = 128 << 20;
const CHUNK: usize = 8;

struct Job {
    id: ObjectId,
    tree: ObjectId,
    parents: Vec<ObjectId>,
    diff: bool,
    lines: bool,
}

type Done = (Option<Vec<FileChange>>, Option<Vec<(String, LineChange)>>);

/// Mine churn, authors, fixes, Hassan entropy and coupling from `rev`, reusing per-commit records under `cache_dir`.
pub fn mine_cached(
    repo: &Path,
    rev: &str,
    opts: &HistoryOpts,
    cache_dir: Option<&Path>,
) -> anyhow::Result<HistoryReport> {
    let (sync, _) = discover(repo)?;
    let local = sync.to_thread_local();
    let persist = cache_dir.filter(|_| !pack::has_replacements(&local));
    let mut store = persist.map(Store::open).unwrap_or_default();
    let tip = local.rev_parse_single(rev)?.object()?.peel_to_commit()?.id;
    let preload = !stored_near(&local, tip, &store);
    let v = store.variant(&opts.prefix, opts.follow_renames);
    let rewrites = opts.follow_renames.then_some(gix::diff::Rewrites {
        copies: None,
        percentage: Some(0.5),
        limit: 1000,
        track_empty: false,
    });
    let packs = pack::Packs::open(&local, CACHE_BYTES, preload);
    let (tx, rx) = std::sync::mpsc::channel::<Vec<Job>>();
    let rx = std::sync::Mutex::new(rx);
    let strings = std::mem::take(&mut store.strings);
    let (sync, packs, rx, known) = (&sync, &packs, &rx, &store);
    let key = WalkKey {
        tip,
        first_parent: opts.first_parent,
        since: opts.since,
    };
    let memo = store.walk(&key);
    let (walked, parts) = std::thread::scope(|s| {
        let mut workers = Vec::new();
        let walked = {
            let odb = pack::Reader::new(packs.clone(), local.objects.clone());
            let mut batch = Vec::with_capacity(CHUNK);
            let mut sent = 0;
            let mut send = |jobs: Vec<Job>| {
                if workers.len() < rayon::current_num_threads() {
                    workers.push(s.spawn(move || {
                        let mut w = Worker::new(sync, packs)?;
                        let mut done = Vec::new();
                        loop {
                            let next = rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
                            let Ok(jobs) = next else {
                                break;
                            };
                            for job in jobs {
                                let out =
                                    w.run(&job, rewrites, &opts.prefix, &opts.ignore_paths)?;
                                done.push((job.id, out));
                            }
                        }
                        anyhow::Ok(done)
                    }));
                }
                let _ = tx.send(jobs);
            };
            let walked = walk(
                &local,
                &odb,
                tip,
                memo,
                opts,
                known,
                v,
                strings,
                &mut |job| {
                    batch.push(job);
                    if batch.len() == CHUNK || sent < rayon::current_num_threads() {
                        send(std::mem::replace(&mut batch, Vec::with_capacity(CHUNK)));
                        sent += 1;
                    }
                },
            );
            if !batch.is_empty() {
                send(batch);
            }
            drop(tx);
            walked
        };
        let parts = workers
            .into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("history diff panicked")))
            })
            .collect::<anyhow::Result<Vec<_>>>();
        (walked, parts)
    });
    let mut walked = walked?;
    let remember = walked.complete && memo.is_none() && opts.since.is_none();
    store.strings = std::mem::take(&mut walked.strings);
    for (id, c) in std::mem::take(&mut walked.fresh) {
        store.put_commit(id, c);
    }
    for (id, (files, lines)) in parts?.into_iter().flatten() {
        if let Some(files) = files {
            let changes = files
                .into_iter()
                .map(|fc| Change {
                    path: store.strings.intern(fc.path.as_bytes()),
                    source: fc
                        .source
                        .map_or(NONE, |s| store.strings.intern(s.as_bytes())),
                    added: fc.added,
                    removed: fc.removed,
                })
                .collect();
            store.put_diff(v, id, changes);
        }
        if let Some(lines) = lines {
            let changes = lines
                .into_iter()
                .map(|(path, mut lc)| {
                    lc.path = store.strings.intern(path.as_bytes());
                    lc
                })
                .collect();
            store.put_lines(v, id, changes);
        }
    }
    let (mut report, owners) = aggregate(
        &walked.metas,
        |id| store.diff(v, id).unwrap_or_default(),
        &store.strings,
        opts,
    );
    let summary = if line_mode(opts) {
        let s = line_summary(&local, &walked, &mut store, v, tip, opts)?;
        report.lines = Some(line_metrics(&s, opts.rework_days));
        Some(s)
    } else {
        None
    };
    let tip_paths: Option<std::collections::HashSet<String>> = match summary {
        Some(s) => Some(s.tip_paths.into_iter().collect()),
        None => tip_blobs(&local, tip, opts)
            .ok()
            .map(|l| l.into_iter().map(|(p, _)| p).collect()),
    };
    report.ownership = Some(owner::ownership(
        &owners,
        &walked.author_names,
        &walked.author_keys,
        tip_paths.as_ref(),
        &owner::OwnerOpts {
            threshold: opts.island_threshold,
            former: &opts.former,
            module_depth: opts.module_depth,
        },
    ));
    if persist.is_some() {
        if remember {
            store.put_walk(key, walked.seen.clone());
        }
        let _ = store.save(&walked.seen);
    }
    Ok(report)
}

fn line_mode(opts: &HistoryOpts) -> bool {
    opts.line_metrics && !opts.first_parent
}

/// Hash of the tip and every option a line summary depends on (the rework window is applied later).
fn summary_key(tip: ObjectId, notes: Option<ObjectId>, opts: &HistoryOpts) -> u64 {
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    h.update(b"lines1");
    h.update(tip.as_bytes());
    h.update(notes.as_ref().map_or(&[][..], |n| n.as_bytes()));
    h.update(opts.prefix.as_bytes());
    h.update(&[0, u8::from(opts.follow_renames), u8::from(opts.ignore_bots)]);
    h.update(&opts.since.map_or(i64::MIN, |s| s).to_le_bytes());
    h.update(&opts.max_commits.map_or(u64::MAX, u64::from).to_le_bytes());
    for list in [&opts.ignore_paths, &opts.bot_patterns] {
        for p in list {
            h.update(p.as_bytes());
            h.update(&[0]);
        }
        h.update(&[1]);
    }
    h.digest()
}

/// Order commits parents first (depth-first from the oldest), so a blob's origins exist before a child reads them.
fn topo_order(
    seen: &[ObjectId],
    commits: &gix::hashtable::HashMap<ObjectId, Commit>,
) -> Vec<usize> {
    let index: gix::hashtable::HashMap<ObjectId, usize> =
        seen.iter().enumerate().map(|(i, id)| (*id, i)).collect();
    let mut done = vec![false; seen.len()];
    let mut order = Vec::with_capacity(seen.len());
    let mut stack: Vec<(usize, usize)> = Vec::new();
    for start in (0..seen.len()).rev() {
        if done[start] {
            continue;
        }
        stack.push((start, 0));
        done[start] = true;
        while let Some(&mut (i, ref mut next)) = stack.last_mut() {
            let parents = commits
                .get(&seen[i])
                .map_or(&[][..], |c| c.parents.as_slice());
            let mut pushed = false;
            while *next < parents.len() {
                let p = parents[*next];
                *next += 1;
                if let Some(&j) = index.get(&p)
                    && !done[j]
                {
                    done[j] = true;
                    stack.push((j, 0));
                    pushed = true;
                    break;
                }
            }
            if !pushed {
                order.push(i);
                stack.pop();
            }
        }
    }
    order
}

/// Blobs of the tip tree below the prefix, minus ignored paths, sorted by path.
fn tip_blobs(
    repo: &gix::Repository,
    tip: ObjectId,
    opts: &HistoryOpts,
) -> anyhow::Result<Vec<(String, ObjectId)>> {
    let tree = subtree(
        repo,
        repo.find_commit(tip)?.tree_id()?.detach(),
        &opts.prefix,
    )?;
    let mut rec = gix::traverse::tree::Recorder::default();
    tree.traverse().breadthfirst(&mut rec).map_err(err)?;
    let mut out: Vec<(String, ObjectId)> = rec
        .records
        .into_iter()
        .filter(|e| !e.mode.is_tree() && !e.mode.is_commit())
        .filter(|e| !ignored(&e.filepath, &opts.ignore_paths))
        .map(|e| (e.filepath.to_str_lossy().into_owned(), e.oid))
        .collect();
    out.sort_unstable();
    Ok(out)
}

/// Line summary for this walk, from the store if already computed, else replayed from the stored line records.
fn line_summary(
    repo: &gix::Repository,
    walked: &Walked,
    store: &mut Store,
    v: usize,
    tip: ObjectId,
    opts: &HistoryOpts,
) -> anyhow::Result<lines::Summary> {
    let notes = attr::read_notes(repo);
    let key = summary_key(tip, notes.tip, opts);
    if let Some(s) = store
        .summary(key)
        .and_then(|b| postcard::from_bytes::<lines::Summary>(b).ok())
    {
        return Ok(s);
    }
    store.decode_lines(v, tip.as_bytes().len());
    let mut counted: gix::hashtable::HashSet<ObjectId> =
        walked.metas.iter().map(|m| m.id).collect();
    counted.extend(walked.agent_bots.iter().copied());
    let order = topo_order(&walked.seen, &store.commits);
    let pos: gix::hashtable::HashMap<ObjectId, u32> = order
        .iter()
        .enumerate()
        .map(|(k, &i)| (walked.seen[i], k as u32))
        .collect();
    let steps: Vec<lines::Step> = order
        .into_iter()
        .map(|i| {
            let id = walked.seen[i];
            let c = &store.commits[&id];
            lines::Step {
                id,
                parents: c
                    .parents
                    .iter()
                    .filter_map(|p| pos.get(p).copied())
                    .collect(),
                time: c.time,
                counted: counted.contains(&id),
                class: if c.ai { attr::AI } else { attr::UNTRACKED },
            }
        })
        .collect();
    let tip_time = store.commits.get(&tip).map_or(0, |c| c.time);
    let tip_list = tip_blobs(repo, tip, opts)?;
    let memo = std::cell::RefCell::new(Ignore::new(&opts.ignore_paths));
    let strings = &store.strings;
    let is_ignored = |p: u32| memo.borrow_mut().hit(strings, p);
    let r = lines::Replay {
        strings,
        prefix: &opts.prefix,
        notes: &notes,
        ignored: &is_ignored,
        tip_time,
        tip_id: tip,
        tip: &tip_list,
    };
    let summary = lines::replay(&r, &steps, &|id| store.lines(v, id));
    if walked.complete
        && let Ok(b) = postcard::to_allocvec(&summary)
    {
        store.put_summary(key, b);
    }
    Ok(summary)
}

/// Report form of a line summary with the rework window applied.
fn line_metrics(s: &lines::Summary, rework_days: u32) -> LineMetrics {
    let window = (rework_days as usize).min(lines::AGES - 1);
    let stats = |cells: &[&lines::Cell], ages: &[&[u32]]| {
        let sum = |f: fn(&lines::Cell) -> u64| cells.iter().map(|c| f(c)).sum::<u64>();
        let (added, removed, new_work) =
            (sum(|c| c.added), sum(|c| c.removed), sum(|c| c.new_work));
        let rework: u64 = ages
            .iter()
            .map(|a| a[..window].iter().map(|&x| u64::from(x)).sum::<u64>())
            .sum();
        let refactor = removed - rework;
        let (alive, moved, copied) = (sum(|c| c.alive), sum(|c| c.moved), sum(|c| c.copied));
        let ratio = |a: u64, b: u64| if b == 0 { 0.0 } else { a as f64 / b as f64 };
        LineStats {
            added,
            removed,
            new_work,
            rework,
            refactor,
            rework_rate: ratio(rework, new_work + rework + refactor),
            alive,
            survivorship: ratio(alive, added),
            moved,
            copied,
            moved_pct: 100.0 * ratio(moved, added),
            copied_pct: 100.0 * ratio(copied, added),
        }
    };
    let periods = lines::PERIODS
        .iter()
        .enumerate()
        .map(|(p, &(name, days))| {
            let cells = &s.cells[p];
            let ages = |c: usize| s.ages(p, c);
            let one = |c: usize| stats(&[&cells[c]], &[ages(c)]);
            LinePeriod {
                period: name.into(),
                days: days as u32,
                commits: s.commits[p],
                all: stats(
                    &[&cells[0], &cells[1], &cells[2]],
                    &[ages(0), ages(1), ages(2)],
                ),
                untracked: one(attr::UNTRACKED as usize),
                ai: one(attr::AI as usize),
                human: one(attr::HUMAN as usize),
            }
        })
        .collect();
    let defs = [
        (
            "new_work",
            "added lines beyond the lines each hunk replaces",
        ),
        (
            "rework",
            "modified or deleted lines whose previous version is younger than rework_days",
        ),
        (
            "refactor",
            "modified or deleted lines rework_days old or older, or older than the mined history",
        ),
        ("rework_rate", "rework / (new_work + rework + refactor)"),
        (
            "survivorship",
            "lines added in the period still present at the tip commit / lines added in the period",
        ),
        (
            "moved",
            "added runs of 3+ meaningful lines whose text was deleted in the same commit",
        ),
        (
            "copied",
            "added blocks of 5+ consecutive meaningful lines already present in the commit's files",
        ),
        (
            "origin",
            "ai: git-ai note session or agent trailer / agent author; human: git-ai note human key; untracked: everything else",
        ),
        (
            "by origin",
            "added, new_work, alive, moved, copied by the origin of the added line; removed, rework, refactor by the origin of the old line",
        ),
        (
            "periods",
            "commits within N days before the tip commit, excluding merges and non-agent bots",
        ),
    ];
    LineMetrics {
        rework_days,
        definitions: defs.map(|(k, d)| (k.to_string(), d.to_string())).to_vec(),
        periods,
        note_commits: s.note_commits,
        trailer_commits: s.trailer_commits,
        tip_lines: s.tip_lines,
        tip_unknown: s.tip_unknown,
    }
}

/// True if `tip` or one of its first 32 first-parent ancestors is stored, so inflating all commits won't pay off.
fn stored_near(repo: &gix::Repository, tip: ObjectId, store: &Store) -> bool {
    let mut id = tip;
    for _ in 0..32 {
        if store.commits.contains_key(&id) {
            return true;
        }
        match repo
            .find_commit(id)
            .ok()
            .and_then(|c| c.parent_ids().next())
        {
            Some(p) => id = p.detach(),
            None => return false,
        }
    }
    false
}

struct Walked {
    metas: Vec<Meta>,
    seen: Vec<ObjectId>,
    complete: bool,
    fresh: Vec<(ObjectId, Commit)>,
    strings: Strings,
    author_names: Vec<String>,
    author_keys: Vec<String>,
    agent_bots: Vec<ObjectId>,
}

/// Commit facts parsed from raw commit data.
fn decode(data: &[u8], kind: gix::hash::Kind, strings: &mut Strings) -> anyhow::Result<Commit> {
    let iter = || gix::objs::CommitRefIter::from_bytes(data, kind);
    let sig = iter().author().map_err(err)?.trim();
    let time = iter()
        .committer()
        .map_err(err)?
        .trim()
        .time()
        .map_err(err)?
        .seconds;
    let msg = data
        .find(b"\n\n")
        .map(|pos| &data[pos + 2..])
        .unwrap_or_default();
    Ok(Commit {
        tree: iter().tree_id().map_err(err)?,
        parents: iter().parent_ids().collect(),
        time,
        name: strings.intern(sig.name),
        email: strings.intern(sig.email),
        fix: is_fix(msg.lines().next().unwrap_or_default()),
        ai: attr::agent_trailer(msg) || attr::agent_author(sig.name, sig.email),
    })
}

struct Cached<'a> {
    odb: &'a pack::Reader,
    commits: &'a gix::hashtable::HashMap<ObjectId, Commit>,
}

impl gix::objs::Find for Cached<'_> {
    fn try_find<'a>(
        &self,
        id: &gix::hash::oid,
        buffer: &'a mut Vec<u8>,
    ) -> gix::error::Result<Option<gix::objs::Data<'a>>> {
        match self.commits.get(id).filter(|c| c.time >= 0) {
            Some(c) => {
                use std::io::Write;
                buffer.clear();
                let _ = writeln!(buffer, "tree {}", c.tree);
                for p in &c.parents {
                    let _ = writeln!(buffer, "parent {p}");
                }
                let _ = write!(
                    buffer,
                    "author a <a> 0 +0000\ncommitter c <c> {} +0000\n\n",
                    c.time
                );
                Ok(Some(gix::objs::Data {
                    kind: gix::objs::Kind::Commit,
                    object_hash: id.kind(),
                    data: buffer,
                }))
            }
            None => self.odb.try_find(id, buffer),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn walk(
    repo: &gix::Repository,
    odb: &pack::Reader,
    tip: ObjectId,
    memo: Option<&[ObjectId]>,
    opts: &HistoryOpts,
    store: &Store,
    v: usize,
    mut strings: Strings,
    emit: &mut dyn FnMut(Job),
) -> anyhow::Result<Walked> {
    let mailmap = repo.open_mailmap();
    let cached = Cached {
        odb,
        commits: &store.commits,
    };
    let plain = repo.shallow_commits()?.is_none() && !pack::has_replacements(repo);
    let ids: Box<dyn Iterator<Item = anyhow::Result<ObjectId>>> =
        if let Some(seq) = memo.filter(|_| plain) {
            Box::new(seq.iter().map(|&id| Ok(id)))
        } else if !plain {
            let mut platform = repo.rev_walk([tip]).sorting(sorting(opts.since));
            if opts.first_parent {
                platform = platform.first_parent_only();
            }
            Box::new(platform.all()?.map(|i| Ok(i?.id)))
        } else {
            use gix::traverse::commit::{Parents, Simple, simple};
            let graph = if repo
                .config_snapshot()
                .boolean("core.commitGraph")
                .unwrap_or(true)
            {
                repo.commit_graph().ok()
            } else {
                None
            };
            let order = CommitTimeOrder::NewestFirst;
            let sorting = match opts.since {
                Some(seconds) => simple::Sorting::ByCommitTimeCutoff { order, seconds },
                None => simple::Sorting::ByCommitTime(order),
            };
            let parents = if opts.first_parent {
                Parents::First
            } else {
                Parents::All
            };
            let walk = Simple::new([tip], &cached)
                .sorting(sorting)
                .map_err(err)?
                .parents(parents)
                .commit_graph(graph);
            Box::new(walk.map(|i| i.map(|i| i.id).map_err(err)))
        };
    let bots: Vec<String> = opts.bot_patterns.iter().map(|p| p.to_lowercase()).collect();
    let mut authors: HashMap<Vec<u8>, u32> = HashMap::new();
    let mut author_names: Vec<String> = Vec::new();
    let mut author_keys: Vec<String> = Vec::new();
    let mut agent_bots: Vec<ObjectId> = Vec::new();
    let lines = line_mode(opts);
    let mut ignore = Ignore::new(&opts.ignore_paths);
    let mut idents: FxMap<(u32, u32), Option<u32>> = FxMap::default();
    let mut complete = plain;
    let mut metas = Vec::new();
    let mut seen = Vec::new();
    let mut fresh: Vec<(ObjectId, Commit)> = Vec::new();
    let mut kept = 0u32;
    let kind = tip.kind();
    let merge_only = !(opts.first_parent && opts.diff_merges);
    for id in ids {
        let id = id?;
        let c = match store.commits.get(&id) {
            Some(c) => c,
            None => {
                let data = odb.get(&id)?.1;
                match decode(&data, kind, &mut strings) {
                    Ok(c) => {
                        fresh.push((id, c));
                        &fresh[fresh.len() - 1].1
                    }
                    Err(_)
                        if merge_only
                            && gix::objs::CommitRefIter::from_bytes(&data, kind)
                                .parent_ids()
                                .nth(1)
                                .is_some() =>
                    {
                        complete = false;
                        continue;
                    }
                    Err(e) => return Err(e),
                }
            }
        };
        seen.push(id);
        let mut parents = c.parents.iter().copied();
        let parent = parents.next();
        let present = |p: &ObjectId| odb.contains(p) || repo.has_object(p);
        let want_lines = lines
            && c.parents.iter().all(present)
            && !store
                .lines_skipped(v, &id)
                .is_some_and(|d| d.iter().all(|&p| ignore.hit(&strings, p)));
        let line_job = |c: &Commit| Job {
            id,
            tree: c.tree,
            parents: c.parents.clone(),
            diff: false,
            lines: true,
        };
        if parents.next().is_some() && merge_only {
            if want_lines {
                emit(line_job(c));
            }
            continue;
        }
        let author = *idents.entry((c.name, c.email)).or_insert_with(|| {
            let sig = gix::actor::SignatureRef {
                name: strings.get(c.name).as_bstr(),
                email: strings.get(c.email).as_bstr(),
                time: "",
            };
            let resolved = mailmap.resolve_cow(sig);
            let name = resolved.name.to_lowercase();
            let email = resolved.email.trim().to_lowercase();
            if opts.ignore_bots
                && bots
                    .iter()
                    .any(|b| name.find(b).is_some() || email.find(b).is_some())
            {
                return None;
            }
            let display = resolved.name.to_str_lossy().trim().to_string();
            let key = if email.is_empty() { name } else { email };
            let next = authors.len() as u32;
            Some(*authors.entry(key.clone()).or_insert_with(|| {
                author_names.push(display);
                author_keys.push(String::from_utf8_lossy(&key).into_owned());
                next
            }))
        });
        let Some(author) = author else {
            if want_lines {
                emit(line_job(c));
            }
            if lines && c.ai && c.parents.len() == 1 && parent.is_some_and(|p| present(&p)) {
                agent_bots.push(id);
            }
            continue;
        };
        if parent.is_some_and(|p| !present(&p)) {
            continue;
        }
        if opts.max_commits.is_some_and(|n| kept >= n) {
            complete = false;
            break;
        }
        kept += 1;
        let reuse = store.diff(v, &id).is_some_and(|d| {
            d.iter()
                .all(|c| c.added != SKIPPED || ignore.hit(&strings, c.path))
        });
        if !reuse || want_lines {
            emit(Job {
                id,
                tree: c.tree,
                parents: parent.into_iter().collect(),
                diff: !reuse,
                lines: want_lines,
            });
        }
        metas.push(Meta {
            id,
            time: c.time,
            author,
            fix: c.fix,
        });
    }
    Ok(Walked {
        metas,
        seen,
        complete,
        fresh,
        strings,
        author_names,
        author_keys,
        agent_bots,
    })
}

impl Worker {
    fn new(
        sync: &gix::ThreadSafeRepository,
        packs: &std::sync::Arc<pack::Packs>,
    ) -> anyhow::Result<Self> {
        let mut repo = sync.to_thread_local();
        repo.object_cache_size_if_unset(1 << 20);
        let cache = repo.diff_resource_cache_for_tree_diff()?;
        Ok(Self {
            cache,
            state: Default::default(),
            differ: Default::default(),
            odb: pack::Reader::new(packs.clone(), repo.objects.clone()),
            repo,
        })
    }

    /// Id and raw data of the tree at `prefix` inside `tree` (the empty tree when absent).
    fn tree_at(
        &self,
        tree: ObjectId,
        prefix: &str,
    ) -> anyhow::Result<(ObjectId, std::sync::Arc<Vec<u8>>)> {
        if prefix.is_empty() {
            return Ok((tree, self.odb.get(&tree)?.1));
        }
        let t = subtree(&self.repo, tree, prefix)?;
        Ok((t.id, std::sync::Arc::new(t.data.clone())))
    }

    /// Tree id at `prefix` of commit `id`'s tree.
    fn commit_tree(
        &self,
        id: &ObjectId,
        prefix: &str,
    ) -> anyhow::Result<(ObjectId, std::sync::Arc<Vec<u8>>)> {
        let c = self.odb.get(id)?.1;
        let tree = gix::objs::CommitRefIter::from_bytes(&c, id.kind())
            .tree_id()
            .map_err(err)?;
        self.tree_at(tree, prefix)
    }

    /// Blob changes (no trees or submodules) from `old` to `new`.
    fn changes(
        &mut self,
        old: &(ObjectId, std::sync::Arc<Vec<u8>>),
        new: &(ObjectId, std::sync::Arc<Vec<u8>>),
        rewrites: Option<gix::diff::Rewrites>,
    ) -> anyhow::Result<Vec<TreeChange>> {
        let kind = new.0.kind();
        let mut raw = Vec::new();
        if old.0 == new.0 {
            return Ok(raw);
        }
        gix::diff::tree_with_rewrites(
            TreeRefIter::from_bytes(&old.1, kind),
            TreeRefIter::from_bytes(&new.1, kind),
            &mut self.cache,
            &mut self.state,
            &self.odb,
            |c| {
                let mode = c.entry_mode();
                if !mode.is_tree() && !mode.is_commit() {
                    raw.push(c.into_owned());
                }
                Ok(ControlFlow::Continue(()))
            },
            gix::diff::tree_with_rewrites::Options {
                location: Some(gix::diff::tree::recorder::Location::Path),
                rewrites,
            },
        )
        .map_err(err)?;
        self.cache.clear_resource_cache_keep_allocation();
        Ok(raw)
    }

    /// File changes against the first parent (when `job.diff`) and line changes (when `job.lines`).
    fn run(
        &mut self,
        job: &Job,
        rewrites: Option<gix::diff::Rewrites>,
        prefix: &str,
        ignore: &[String],
    ) -> anyhow::Result<Done> {
        let kind = job.tree.kind();
        let old = match job.parents.first() {
            Some(p) => self.commit_tree(p, prefix)?,
            None => (ObjectId::empty_tree(kind), Default::default()),
        };
        let new = self.tree_at(job.tree, prefix)?;
        let raw = self.changes(&old, &new, rewrites)?;
        if job.parents.len() > 1 {
            let p2 = self.commit_tree(&job.parents[1], prefix)?;
            if p2.0 == new.0 {
                return Ok((None, Some(Vec::new())));
            }
            return Ok((
                None,
                Some(self.merge_lines(&raw, &p2, &new, rewrites, ignore)?),
            ));
        }
        let mut out = Vec::with_capacity(raw.len());
        let mut lines: Vec<(String, LineChange)> = Vec::new();
        type Blob = std::sync::Arc<Vec<u8>>;
        let mut sides: Vec<(usize, Blob, Blob, Vec<u32>)> = Vec::new();
        let empty: Blob = Default::default();
        for c in &raw {
            let odb = &self.odb;
            let path = c.location().to_str_lossy().into_owned();
            let skip = ignored(c.location(), ignore);
            let mut lc = LineChange {
                skipped: skip,
                ..Default::default()
            };
            let (added, removed) = match c {
                _ if skip => (SKIPPED, SKIPPED),
                TreeChange::Addition { id, .. } => {
                    let d = odb.get(id)?.1;
                    let n = numstat::count_lines(&d);
                    if !numstat::is_binary(&d) {
                        lc.new = Some((*id, n));
                        sides.push((lines.len(), empty.clone(), d, vec![0, 0, 0, n]));
                    }
                    (n, 0)
                }
                TreeChange::Deletion { id, .. } => {
                    let d = odb.get(id)?.1;
                    let n = numstat::count_lines(&d);
                    if !numstat::is_binary(&d) {
                        lc.old = Some((*id, n));
                        sides.push((lines.len(), d, empty.clone(), vec![0, n, 0, 0]));
                    }
                    (0, n)
                }
                TreeChange::Modification {
                    previous_id: old,
                    id,
                    ..
                }
                | TreeChange::Rewrite {
                    source_id: old, id, ..
                } => {
                    if old == id {
                        (0, 0)
                    } else if job.lines {
                        let (a, b) = (odb.get(old)?.1, odb.get(id)?.1);
                        let mut h = Vec::new();
                        let counts = self.differ.hunks(&a, &b, &mut h);
                        if !numstat::is_binary(&a) && !numstat::is_binary(&b) {
                            lc.old = Some((*old, numstat::lines(&a) as u32));
                            lc.new = Some((*id, numstat::lines(&b) as u32));
                            sides.push((lines.len(), a, b, h.clone()));
                            lc.hunks = h;
                        }
                        counts
                    } else {
                        self.differ.numstat(&odb.get(old)?.1, &odb.get(id)?.1)
                    }
                }
            };
            let source = match c {
                TreeChange::Rewrite {
                    source_location,
                    copy: false,
                    ..
                } => Some(source_location.to_str_lossy().into_owned()),
                _ => None,
            };
            if job.lines && (skip || lc.old.is_some() || lc.new.is_some()) {
                lines.push((path.clone(), lc));
            }
            out.push(FileChange {
                path,
                source,
                added,
                removed,
            });
        }
        if !job.lines {
            return Ok((Some(out), None));
        }
        let mc = lines::moves_and_copies(
            &sides
                .iter()
                .map(|(_, a, b, h)| lines::Side {
                    old: a,
                    new: b,
                    hunks: h,
                })
                .collect::<Vec<_>>(),
        );
        for ((i, ..), (moved, copied)) in sides.iter().zip(mc) {
            lines[*i].1.moved = moved;
            lines[*i].1.copied = copied;
        }
        Ok((job.diff.then_some(out), Some(lines)))
    }

    /// Blob at `path` inside `tree`, if any.
    fn blob_at(&self, tree: ObjectId, path: &[u8]) -> anyhow::Result<Option<ObjectId>> {
        let mut cur = tree;
        let mut parts = path.split(|&b| b == b'/').peekable();
        while let Some(name) = parts.next() {
            let data = self.odb.get(&cur)?.1;
            let Some((id, mode)) = tree_entry(&data, cur.kind(), name) else {
                return Ok(None);
            };
            if parts.peek().is_none() {
                return Ok(mode.is_blob().then_some(id));
            }
            if !mode.is_tree() {
                return Ok(None);
            }
            cur = id;
        }
        Ok(None)
    }

    /// Data of blob `id`, or None if it is binary.
    fn text(&self, id: &ObjectId) -> anyhow::Result<Option<std::sync::Arc<Vec<u8>>>> {
        let d = self.odb.get(id)?.1;
        Ok((!numstat::is_binary(&d)).then_some(d))
    }

    /// Line changes of a merge: files whose result differs from both parents, with hunks from each side.
    fn merge_lines(
        &mut self,
        raw: &[TreeChange],
        p2: &(ObjectId, std::sync::Arc<Vec<u8>>),
        new_tree: &(ObjectId, std::sync::Arc<Vec<u8>>),
        rewrites: Option<gix::diff::Rewrites>,
        ignore: &[String],
    ) -> anyhow::Result<Vec<(String, LineChange)>> {
        let mut out = Vec::new();
        let mut renamed: Option<HashMap<Vec<u8>, ObjectId>> = None;
        for c in raw {
            let (old, id) = match c {
                TreeChange::Deletion { .. } => continue,
                TreeChange::Addition { id, .. } => (None, *id),
                TreeChange::Modification {
                    previous_id, id, ..
                } => (Some(*previous_id), *id),
                TreeChange::Rewrite { source_id, id, .. } => (Some(*source_id), *id),
            };
            let path = c.location().to_str_lossy().into_owned();
            let mut other = self.blob_at(p2.0, c.location())?;
            if other.is_none() && rewrites.is_some() {
                if renamed.is_none() {
                    let map = self
                        .changes(p2, new_tree, rewrites)?
                        .into_iter()
                        .filter_map(|r| match r {
                            TreeChange::Rewrite {
                                source_id,
                                location,
                                copy: false,
                                ..
                            } => Some((location.to_vec(), source_id)),
                            _ => None,
                        })
                        .collect();
                    renamed = Some(map);
                }
                other = renamed
                    .as_ref()
                    .and_then(|m| m.get(c.location().as_bytes()).copied());
            }
            if other == Some(id) {
                continue;
            }
            if ignored(c.location(), ignore) {
                out.push((
                    path,
                    LineChange {
                        skipped: true,
                        ..Default::default()
                    },
                ));
                continue;
            }
            let Some(new) = self.text(&id)? else {
                continue;
            };
            let mut hunks = Vec::new();
            let old = match old {
                Some(b) => self.text(&b)?.map(|d| {
                    self.differ.hunks(&d, &new, &mut hunks);
                    (b, numstat::lines(&d) as u32)
                }),
                None => None,
            };
            let second = match other {
                Some(b) => self.text(&b)?.map(|d| {
                    let pairs = lines::match_lines(&new, &hunks, old.is_none(), &d);
                    (b, numstat::lines(&d) as u32, pairs)
                }),
                None => None,
            };
            out.push((
                path,
                LineChange {
                    old,
                    new: Some((id, numstat::lines(&new) as u32)),
                    hunks,
                    p2: Some(second.unwrap_or((ObjectId::null(id.kind()), 0, Vec::new()))),
                    ..Default::default()
                },
            ));
        }
        Ok(out)
    }
}

/// The tree at `prefix` ("" or "dir/") inside `tree`, or the empty tree when absent.
pub fn subtree<'r>(
    repo: &'r gix::Repository,
    tree: ObjectId,
    prefix: &str,
) -> anyhow::Result<gix::Tree<'r>> {
    let tree = repo.find_tree(tree)?;
    let dir = prefix.trim_end_matches('/');
    if dir.is_empty() {
        return Ok(tree);
    }
    Ok(match tree.lookup_entry_by_path(dir)? {
        Some(e) if e.mode().is_tree() => e.object()?.into_tree(),
        _ => repo.empty_tree(),
    })
}

fn aggregate<'a>(
    metas: &[Meta],
    diff: impl Fn(&ObjectId) -> &'a [Change],
    strings: &Strings,
    opts: &HistoryOpts,
) -> (HistoryReport, Vec<owner::FileOwners>) {
    let max_changeset = if opts.max_changeset == 0 {
        30
    } else {
        opts.max_changeset
    } as usize;
    let min_shared = opts.min_shared.max(1);
    let period = i64::from(opts.period_days.max(1)) * 86_400;
    let mut ignore = Ignore::new(&opts.ignore_paths);
    let mut alias: FxMap<u32, u32> = FxMap::default();
    let mut names: Vec<u32> = Vec::new();
    let mut accs: Vec<Acc> = Vec::new();
    let mut periods: FxMap<i64, FxMap<u32, u32>> = FxMap::default();
    let mut pairs: FxMap<(u32, u32), u32> = FxMap::default();
    let mut ids: Vec<u32> = Vec::new();
    for m in metas {
        ids.clear();
        for fc in diff(&m.id) {
            if ignore.hit(strings, fc.path) {
                continue;
            }
            let id = match alias.get(&fc.path) {
                Some(&id) => id,
                None => {
                    let id = names.len() as u32;
                    names.push(fc.path);
                    accs.push(Acc {
                        first: m.time,
                        last: m.time,
                        ..Default::default()
                    });
                    alias.insert(fc.path, id);
                    id
                }
            };
            let a = &mut accs[id as usize];
            a.added += u64::from(fc.added);
            a.removed += u64::from(fc.removed);
            a.by.entry(m.author).or_default().added += u64::from(fc.added);
            a.creator = m.author;
            if fc.source != NONE {
                alias.remove(&fc.path);
                alias.insert(fc.source, id);
            }
            ids.push(id);
        }
        ids.sort_unstable();
        ids.dedup();
        let bucket = periods.entry(m.time.div_euclid(period)).or_default();
        for &id in &ids {
            let a = &mut accs[id as usize];
            a.commits += 1;
            a.fix_commits += u32::from(m.fix);
            a.by.entry(m.author).or_default().revs += 1;
            a.first = a.first.min(m.time);
            a.last = a.last.max(m.time);
            *bucket.entry(id).or_default() += 1;
        }
        if ids.len() <= max_changeset {
            for &id in &ids {
                accs[id as usize].small += 1;
            }
        }
        if ids.len() >= 2 && ids.len() <= max_changeset {
            for (i, &x) in ids.iter().enumerate() {
                for &y in &ids[i + 1..] {
                    *pairs.entry((x, y)).or_default() += 1;
                }
            }
        }
    }
    for bucket in periods.values() {
        if bucket.len() < 2 {
            continue;
        }
        let total: f64 = bucket.values().map(|&c| f64::from(c)).sum();
        let h: f64 = bucket
            .values()
            .map(|&c| {
                let p = f64::from(c) / total;
                -p * p.log2()
            })
            .sum::<f64>()
            / (bucket.len() as f64).log2();
        for (&id, &c) in bucket {
            accs[id as usize].entropy += f64::from(c) / total * h;
        }
    }
    let names: Vec<String> = names
        .into_iter()
        .map(|p| String::from_utf8_lossy(strings.get(p)).into_owned())
        .collect();
    let mut coupling: Vec<Coupling> = pairs
        .into_iter()
        .filter(|&(_, s)| s >= min_shared)
        .map(|((x, y), shared)| {
            let avg = f64::from(accs[x as usize].small + accs[y as usize].small) / 2.0;
            let (a, b) = (&names[x as usize], &names[y as usize]);
            let (a, b) = if a <= b { (a, b) } else { (b, a) };
            Coupling {
                a: a.clone(),
                b: b.clone(),
                shared,
                degree: f64::from(shared) / avg,
            }
        })
        .collect();
    coupling.sort_by(|p, q| {
        q.degree
            .total_cmp(&p.degree)
            .then(q.shared.cmp(&p.shared))
            .then_with(|| (&p.a, &p.b).cmp(&(&q.a, &q.b)))
    });
    coupling.truncate(if opts.max_coupling == 0 {
        500
    } else {
        opts.max_coupling
    });
    let mut owned = Vec::with_capacity(names.len());
    let mut files = Vec::with_capacity(names.len());
    for (path, a) in names.into_iter().zip(accs) {
        files.push(FileHistory {
            path: path.clone(),
            commits: a.commits,
            fix_commits: a.fix_commits,
            authors: a.by.len() as u32,
            lines_added: a.added,
            lines_removed: a.removed,
            first_seen: a.first,
            last_seen: a.last,
            entropy: a.entropy,
        });
        owned.push(owner::FileOwners {
            path,
            by: a.by,
            creator: Some(a.creator),
        });
    }
    files.sort_by(|a, b| b.commits.cmp(&a.commits).then_with(|| a.path.cmp(&b.path)));
    (
        HistoryReport {
            commits_scanned: metas.len() as u32,
            files,
            coupling,
            lines: None,
            ownership: None,
        },
        owned,
    )
}

#[derive(Default, Clone, Copy)]
struct Fx(u64);

impl std::hash::Hasher for Fx {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(u64::from(b));
        }
    }
    fn write_u32(&mut self, i: u32) {
        self.write_u64(u64::from(i));
    }
    fn write_i64(&mut self, i: i64) {
        self.write_u64(i as u64);
    }
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

type FxMap<K, V> = HashMap<K, V, std::hash::BuildHasherDefault<Fx>>;

fn ignored(path: &[u8], patterns: &[String]) -> bool {
    let base = path.rsplit(|&b| b == b'/').next().unwrap_or(path);
    patterns.iter().any(|p| {
        let p = p.as_bytes();
        if let Some(dir) = p.strip_suffix(b"/") {
            path.split(|&b| b == b'/')
                .rev()
                .skip(1)
                .any(|seg| seg == dir)
        } else if let Some(suffix) = p.strip_prefix(b"*") {
            base.ends_with(suffix)
        } else {
            base == p || path == p
        }
    })
}

fn is_fix(msg: &[u8]) -> bool {
    const KEYWORDS: [&[u8]; 7] = [
        b"bugfix",
        b"hotfix",
        b"fix",
        b"bug",
        b"patch",
        b"regression",
        b"revert",
    ];
    const SUFFIXES: [&[u8]; 5] = [b"", b"s", b"es", b"ed", b"ing"];
    let word = |b: u8| b.is_ascii_alphanumeric();
    let lower = msg.to_ascii_lowercase();
    let n = lower.len();
    (0..n).any(|i| {
        (i == 0 || !word(lower[i - 1]))
            && KEYWORDS.iter().any(|kw| {
                lower[i..].starts_with(kw)
                    && SUFFIXES.iter().any(|s| {
                        let j = i + kw.len();
                        lower[j..].starts_with(s) && (j + s.len() == n || !word(lower[j + s.len()]))
                    })
            })
    })
}

pub const MISSING_COCHANGE: &str = "history/missing-cochange";

/// Warn on unchanged, still existing files strongly coupled to a changed file, with fingerprints stable across runs.
pub fn missing_cochange(
    history: &HistoryReport,
    changed: &std::collections::HashSet<String>,
    min_degree: f64,
    min_shared: u32,
    exists: &dyn Fn(&str) -> bool,
) -> Vec<Finding> {
    let mut out = Vec::new();
    for c in &history.coupling {
        if c.degree < min_degree || c.shared < min_shared {
            continue;
        }
        for (path, partner) in [(&c.a, &c.b), (&c.b, &c.a)] {
            if !changed.contains(path) || changed.contains(partner) || !exists(partner) {
                continue;
            }
            out.push(Finding {
                rule: MISSING_COCHANGE.into(),
                severity: Severity::Warning,
                path: path.clone(),
                line: 1,
                symbol: Some(partner.clone()),
                message: format!(
                    "changed without {partner}, which changed with it in {} commits (coupling {:.0}%)",
                    c.shared,
                    c.degree * 100.0
                ),
                value: c.degree,
                fingerprint: crate::rules::fingerprint(MISSING_COCHANGE, path, partner),
                related: vec![CloneSpan {
                    path: partner.clone(),
                    start_line: 1,
                    end_line: 1,
                }],
            });
        }
    }
    out.sort_by(|a, b| (&a.path, &a.symbol).cmp(&(&b.path, &b.symbol)));
    out
}

/// Human-readable sections for the line metrics and ownership, with definitions next to the numbers.
pub fn human(h: &HistoryReport, top: usize) -> String {
    use std::fmt::Write;
    let mut o = String::new();
    if let Some(l) = &h.lines {
        let _ = writeln!(
            o,
            "\nline metrics (rework window {} days; {} commits with git-ai notes, {} attributed by agent trailer or author)",
            l.rework_days, l.note_commits, l.trailer_commits
        );
        let _ = writeln!(
            o,
            "  {:<6} {:>7} {:>9} {:>9} {:>9} {:>9} {:>8} {:>8} {:>7} {:>7}",
            "period",
            "commits",
            "added",
            "new",
            "rework",
            "refactor",
            "rework%",
            "survive%",
            "moved%",
            "copy%"
        );
        for p in &l.periods {
            for (origin, st) in [
                ("", &p.all),
                ("ai", &p.ai),
                ("human", &p.human),
                ("untrk", &p.untracked),
            ] {
                if !origin.is_empty() && st.added + st.removed == 0 {
                    continue;
                }
                let label = if origin.is_empty() {
                    p.period.clone()
                } else {
                    format!("  {origin}")
                };
                let commits = if origin.is_empty() {
                    p.commits.to_string()
                } else {
                    String::new()
                };
                let _ = writeln!(
                    o,
                    "  {:<6} {:>7} {:>9} {:>9} {:>9} {:>9} {:>7.1}% {:>7.1}% {:>6.1}% {:>6.1}%",
                    label,
                    commits,
                    st.added,
                    st.new_work,
                    st.rework,
                    st.refactor,
                    st.rework_rate * 100.0,
                    st.survivorship * 100.0,
                    st.moved_pct,
                    st.copied_pct
                );
            }
        }
        for (k, d) in &l.definitions {
            let _ = writeln!(o, "  {k}: {d}");
        }
    }
    if let Some(w) = &h.ownership {
        let _ = writeln!(
            o,
            "\nownership: truck factor {}, {} knowledge islands (main author >= {:.0}% of added lines) in {} files",
            w.truck_factor,
            w.knowledge_islands.len(),
            w.island_threshold * 100.0,
            w.files.len()
        );
        if let (Some(share), Some(loss), Some(after)) = (
            w.former_share,
            &w.knowledge_loss_files,
            w.truck_factor_after,
        ) {
            let _ = writeln!(
                o,
                "  former {}: {:.1}% of added lines, {} files with knowledge loss (>= 50%), truck factor after {}",
                w.former.join(","),
                share * 100.0,
                loss.len(),
                after
            );
        }
        let _ = writeln!(
            o,
            "  {:<32} {:>6} {:>6} {:>8}",
            "module", "files", "truck", "islands"
        );
        let mut mods: Vec<&ModuleOwnership> = w.modules.iter().collect();
        mods.sort_by(|a, b| b.files.cmp(&a.files).then_with(|| a.module.cmp(&b.module)));
        for m in mods.iter().take(top) {
            let _ = writeln!(
                o,
                "  {:<32} {:>6} {:>6} {:>8}",
                m.module, m.files, m.truck_factor, m.knowledge_islands
            );
        }
        let mut frag: Vec<&OwnerRow> = w.files.iter().filter(|f| f.authors > 1).collect();
        frag.sort_by(|a, b| {
            b.fragmentation
                .total_cmp(&a.fragmentation)
                .then_with(|| a.path.cmp(&b.path))
        });
        if !frag.is_empty() {
            let _ = writeln!(o, "  most fragmented files (fractal value, authors):");
            for f in frag.iter().take(top.min(5)) {
                let _ = writeln!(o, "    {:.2} {:>3}  {}", f.fragmentation, f.authors, f.path);
            }
        }
        for (k, d) in &w.definitions {
            let _ = writeln!(o, "  {k}: {d}");
        }
    }
    o
}

/// Rank files by normalized commit count times normalized complexity (total CCN, or nloc for files without functions); top 50.
pub fn hotspots(history: &HistoryReport, files: &[FileMetrics]) -> Vec<Hotspot> {
    let commits: HashMap<&str, u32> = history
        .files
        .iter()
        .map(|f| (rel(&f.path), f.commits))
        .collect();
    let rows: Vec<(&str, u32, u32, u32, bool)> = files
        .iter()
        .filter_map(|f| {
            let path = rel(&f.path);
            let c = *commits.get(path)?;
            let ccn: u32 = f.functions.iter().map(|x| x.ccn).sum();
            Some((path, c, ccn, f.lines.code, f.functions.is_empty()))
        })
        .collect();
    let max_c = rows.iter().map(|r| r.1).max().unwrap_or(0).max(1) as f64;
    let max_ccn = rows
        .iter()
        .filter(|r| !r.4)
        .map(|r| r.2)
        .max()
        .unwrap_or(0)
        .max(1) as f64;
    let max_nloc = rows
        .iter()
        .filter(|r| r.4)
        .map(|r| r.3)
        .max()
        .unwrap_or(0)
        .max(1) as f64;
    let mut out: Vec<Hotspot> = rows
        .into_iter()
        .map(|(path, c, ccn, nloc, plain)| Hotspot {
            path: path.to_string(),
            score: f64::from(c) / max_c
                * if plain {
                    f64::from(nloc) / max_nloc
                } else {
                    f64::from(ccn) / max_ccn
                },
            commits: c,
            complexity: ccn,
            nloc,
        })
        .filter(|h| h.score > 0.0)
        .collect();
    out.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.path.cmp(&b.path))
    });
    out.truncate(50);
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::OnceLock;

    pub(crate) fn git(dir: &Path, args: &[&str], who: (&str, &str), day: u32) {
        let date = format!("2026-01-{day:02}T12:00:00+00:00");
        let ok = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", who.0)
            .env("GIT_AUTHOR_EMAIL", who.1)
            .env("GIT_COMMITTER_NAME", who.0)
            .env("GIT_COMMITTER_EMAIL", who.1)
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    pub(crate) fn write(dir: &Path, path: &str, body: &str) {
        let p = dir.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    pub(crate) fn commit(dir: &Path, message: &str, who: (&str, &str), day: u32) {
        git(dir, &["add", "-A"], who, day);
        git(dir, &["commit", "-qm", message], who, day);
    }

    /// Clone `src` into `dst` through the git protocol so objects arrive packed.
    fn clone_into(src: &Path, dst: &Path, extra: &[&str]) {
        let url = format!("file://{}", src.display());
        let mut args = vec!["clone", "-q"];
        args.extend_from_slice(extra);
        args.extend([url.as_str(), "."]);
        git(dst, &args, ("Ann", "ann@x.com"), 9);
    }

    fn mine(repo: &Path, rev: &str, opts: &HistoryOpts) -> anyhow::Result<HistoryReport> {
        mine_cached(repo, rev, opts, None)
    }

    /// Serialized report of a run over `dir` at HEAD, through `cache` when given.
    fn json(dir: &Path, o: &HistoryOpts, cache: Option<&Path>) -> String {
        serde_json::to_string(&mine_cached(dir, "HEAD", o, cache).unwrap()).unwrap()
    }

    fn fixture() -> &'static Path {
        static DIR: OnceLock<PathBuf> = OnceLock::new();
        DIR.get_or_init(|| {
            let dir = scratch("fixture");
            let alice_old = ("Alice", "alice@old.com");
            let alice = ("Alice", "alice@new.com");
            let bob = ("Bob", "bob@x.com");
            let carol = ("Carol", "carol@x.com");
            let dan = ("Dan", "dan@x.com");
            let bot = (
                "dependabot[bot]",
                "49699333+dependabot[bot]@users.noreply.github.com",
            );
            let d = dir.as_path();
            git(d, &["init", "-q", "-b", "main"], alice, 1);
            write(d, ".mailmap", "Alice <alice@new.com> <alice@old.com>\n");
            write(d, "a.py", "1\n2\n3\n");
            write(d, "b.py", "x\ny\n");
            commit(d, "initial", alice_old, 1);
            write(d, "a.py", "1\n2\n3\n4\n");
            git(d, &["commit", "-qam", "Fix: crash in a"], alice, 2);
            write(d, "a.py", "one\n2\n3\n4\n");
            write(d, "b.py", "x\ny\nz\n");
            git(d, &["commit", "-qam", "add feature"], bob, 3);
            std::fs::create_dir_all(d.join("src")).unwrap();
            git(d, &["mv", "a.py", "src/a2.py"], bob, 4);
            git(d, &["commit", "-qm", "move a"], bob, 4);
            write(d, "b.py", "x\ny\nz\nw\n");
            git(d, &["commit", "-qam", "bump deps"], bot, 5);
            git(d, &["checkout", "-qb", "feat"], dan, 6);
            write(d, "b.py", "x\ny\nz\nw\nv\n");
            git(d, &["commit", "-qam", "prefix tweak"], dan, 6);
            git(d, &["checkout", "-q", "main"], carol, 7);
            write(d, "src/a2.py", "one\n2\n3\n4\n5\n");
            write(d, "package-lock.json", "{}\n");
            commit(d, "Revert something", carol, 7);
            git(
                d,
                &["merge", "-q", "--no-ff", "-m", "Merge branch feat", "feat"],
                alice,
                8,
            );
            dir
        })
    }

    pub(crate) fn scratch(name: &str) -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("bench/out/history")
            .join(format!("{name}-{}", std::process::id()));
        if dir.exists() {
            std::fs::remove_dir_all(&dir).unwrap();
        }
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    pub(crate) fn shallow() -> &'static Path {
        static DIR: OnceLock<PathBuf> = OnceLock::new();
        DIR.get_or_init(|| {
            let src = scratch("shallow-src");
            let who = ("Ann", "ann@x.com");
            git(&src, &["init", "-q", "-b", "main"], who, 1);
            for day in 1..=4 {
                write(&src, "pkg/a.py", &"x = 1\n".repeat(day as usize));
                commit(&src, "edit", who, day);
            }
            let dst = scratch("shallow");
            clone_into(&src, &dst, &["--depth", "2"]);
            dst
        })
    }

    #[test]
    fn shallow_clone_skips_boundary_commit() {
        let r = mine(shallow(), "HEAD", &opts()).unwrap();
        assert_eq!(r.commits_scanned, 1);
        assert_eq!(file(&r, "pkg/a.py").lines_added, 1);
    }

    /// Option sets whose cached results must match a cold run.
    fn option_sets() -> Vec<HistoryOpts> {
        let fp = HistoryOpts {
            first_parent: true,
            ..opts()
        };
        vec![
            opts(),
            HistoryOpts {
                ignore_paths: vec![],
                ..opts()
            },
            HistoryOpts {
                diff_merges: true,
                ..fp.clone()
            },
            fp,
            HistoryOpts {
                follow_renames: false,
                ignore_bots: false,
                ignore_paths: vec![],
                ..opts()
            },
            HistoryOpts {
                max_commits: Some(3),
                ..opts()
            },
            HistoryOpts {
                since: Some(1767268800 + 3 * 86_400),
                ..opts()
            },
            HistoryOpts {
                prefix: "src/".into(),
                ..opts()
            },
        ]
    }

    /// Mines `dir` cold and twice through the cache at `cache`, asserting all three reports are identical.
    fn assert_cached_matches(dir: &Path, cache: &Path) {
        for o in option_sets() {
            let cold = json(dir, &o, None);
            for pass in ["first", "warm"] {
                assert_eq!(json(dir, &o, Some(cache)), cold, "{pass} {o:?}");
            }
        }
    }

    fn head(dir: &Path) -> ObjectId {
        gix::open(dir).unwrap().head_id().unwrap().detach()
    }

    #[test]
    fn cache_tracks_new_and_rewritten_history() {
        let dir = scratch("cached");
        let cache = scratch("cached-store");
        let ann = ("Ann", "ann@x.com");
        clone_into(fixture(), &dir, &["--no-local"]);
        assert_cached_matches(&dir, &cache);
        let stored = Store::open(&cache);
        assert!(stored.commits.contains_key(&head(&dir)));
        assert!(!stored.walks_is_empty());

        write(&dir, "b.py", "x\ny\nz\nw\nv\nu\n");
        git(&dir, &["commit", "-qam", "fix b"], ann, 10);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        git(&dir, &["mv", "b.py", "src/b.py"], ann, 11);
        git(&dir, &["commit", "-qm", "move b"], ann, 11);
        assert_cached_matches(&dir, &cache);
        assert!(Store::open(&cache).commits.contains_key(&head(&dir)));

        git(&dir, &["reset", "-q", "--hard", "HEAD~4"], ann, 12);
        write(&dir, "c.py", "c\n");
        commit(&dir, "rewritten", ann, 12);
        assert_cached_matches(&dir, &cache);
    }

    #[test]
    fn corrupt_cache_is_ignored() {
        let cache = scratch("corrupt-store");
        let file = cache.join("history.bin");
        mine_cached(fixture(), "HEAD", &opts(), Some(&cache)).unwrap();
        let good = std::fs::read(&file).unwrap();
        let mut flipped = good.clone();
        let n = flipped.len();
        flipped[n - 3] ^= 0x40;
        let mut header = good.clone();
        header[3] ^= 1;
        let bad: [&[u8]; 5] = [
            b"TRKITH01garbage",
            &good[..good.len() / 2],
            &flipped,
            &header,
            b"",
        ];
        let cold = json(fixture(), &opts(), None);
        for b in bad {
            std::fs::write(&file, b).unwrap();
            assert!(Store::open(&cache).commits.is_empty());
            assert_eq!(json(fixture(), &opts(), Some(&cache)), cold);
            assert_eq!(Store::open(&cache).commits.len(), 8);
        }
    }

    #[test]
    fn shallow_clone_cached() {
        let cache = scratch("shallow-store");
        let cold = json(shallow(), &opts(), None);
        for _ in 0..2 {
            assert_eq!(json(shallow(), &opts(), Some(&cache)), cold);
        }
    }

    #[test]
    fn packed_matches_loose() {
        let dst = scratch("packed");
        let who = ("Ann", "ann@x.com");
        clone_into(fixture(), &dst, &["--no-local"]);
        git(&dst, &["repack", "-qadf", "--depth=3"], who, 9);
        let rows = |r: HistoryReport| {
            let mut v: Vec<_> = r
                .files
                .into_iter()
                .map(|f| (f.path, f.commits, f.lines_added, f.lines_removed, f.authors))
                .collect();
            v.sort();
            (r.commits_scanned, v)
        };
        let loose = rows(mine(fixture(), "HEAD", &opts()).unwrap());
        assert_eq!(rows(mine(&dst, "HEAD", &opts()).unwrap()), loose);
    }

    #[test]
    fn subdirectory_prefix() {
        let root = fixture();
        assert_eq!(discover(root).unwrap().1, "");
        let (_, prefix) = discover(&root.join("src")).unwrap();
        assert_eq!(prefix, "src/");
        let r = mine(&root.join("src"), "HEAD", &HistoryOpts { prefix, ..opts() }).unwrap();
        assert_eq!(r.commits_scanned, 6);
        assert_eq!(r.files.len(), 1);
        assert_eq!(file(&r, "a2.py").commits, 2);
        assert!(r.coupling.is_empty());
    }

    #[test]
    fn max_commits_ignores_bots() {
        let o = HistoryOpts {
            max_commits: Some(3),
            ..opts()
        };
        assert_eq!(mine(fixture(), "HEAD", &o).unwrap().commits_scanned, 3);
    }

    fn file<'a>(r: &'a HistoryReport, path: &str) -> &'a FileHistory {
        r.files
            .iter()
            .find(|f| f.path == path)
            .unwrap_or_else(|| panic!("{path} missing"))
    }

    fn opts() -> HistoryOpts {
        HistoryOpts {
            min_shared: 2,
            ..Default::default()
        }
    }

    #[test]
    fn dag_walk_follows_renames_mailmap_and_filters() {
        let r = mine(fixture(), "HEAD", &opts()).unwrap();
        assert_eq!(r.commits_scanned, 6);
        let a = file(&r, "src/a2.py");
        assert_eq!((a.commits, a.fix_commits, a.authors), (5, 2, 3));
        assert_eq!((a.lines_added, a.lines_removed), (6, 1));
        let b = file(&r, "b.py");
        assert_eq!((b.commits, b.fix_commits, b.authors), (3, 0, 3));
        assert_eq!((b.lines_added, b.lines_removed), (4, 0));
        assert!(
            r.files
                .iter()
                .all(|f| f.path != "package-lock.json" && f.path != "a.py")
        );
        assert!(a.first_seen < a.last_seen);
        assert!(
            r.files
                .iter()
                .all(|f| f.entropy.is_finite() && f.entropy >= 0.0)
        );
        assert!(a.entropy > 0.0);
        let c = &r.coupling[0];
        assert_eq!(
            (c.a.as_str(), c.b.as_str(), c.shared),
            ("b.py", "src/a2.py", 2)
        );
        assert!((c.degree - 0.5).abs() < 1e-9);
    }

    #[test]
    fn first_parent_modes() {
        let fp = HistoryOpts {
            first_parent: true,
            ..opts()
        };
        let r = mine(fixture(), "HEAD", &fp).unwrap();
        assert_eq!(r.commits_scanned, 5);
        assert_eq!(file(&r, "b.py").commits, 2);
        let dm = HistoryOpts {
            diff_merges: true,
            ..fp
        };
        let r = mine(fixture(), "HEAD", &dm).unwrap();
        assert_eq!(r.commits_scanned, 6);
        let b = file(&r, "b.py");
        assert_eq!((b.commits, b.authors, b.lines_added), (3, 2, 4));
    }

    #[test]
    fn no_follow_no_filters_and_limits() {
        let o = HistoryOpts {
            follow_renames: false,
            ignore_bots: false,
            ignore_paths: vec![],
            ..opts()
        };
        let r = mine(fixture(), "HEAD", &o).unwrap();
        assert_eq!(r.commits_scanned, 7);
        assert_eq!(file(&r, "a.py").commits, 4);
        assert_eq!(file(&r, "a.py").lines_removed, 5);
        assert_eq!(file(&r, "src/a2.py").commits, 2);
        assert_eq!(file(&r, "b.py").commits, 4);
        assert_eq!(file(&r, "package-lock.json").commits, 1);
        let r = mine(
            fixture(),
            "HEAD",
            &HistoryOpts {
                max_commits: Some(2),
                ..o.clone()
            },
        )
        .unwrap();
        assert_eq!(r.commits_scanned, 2);
        let since = 1767268800 + 5 * 86_400;
        let r = mine(
            fixture(),
            "HEAD",
            &HistoryOpts {
                since: Some(since),
                ..o
            },
        )
        .unwrap();
        assert_eq!(r.commits_scanned, 2);
    }

    #[test]
    fn line_diff_edges() {
        let cases: [(&str, &str, (u32, u32)); 7] = [
            ("x\n", "x\ny\n", (1, 0)),
            ("x", "x\ny", (2, 1)),
            ("1\n2\n", "1\n0\n2\n", (1, 0)),
            ("a\nb\nc\n", "a\nB\nc\n", (1, 1)),
            ("ab\ncd", "ab\nxd", (1, 1)),
            ("same\n", "same\n", (0, 0)),
            ("a\nb\n", "", (0, 2)),
        ];
        for (a, b, want) in cases {
            assert_eq!(
                numstat::Differ::default().numstat(a.as_bytes(), b.as_bytes()),
                want,
                "{a:?} -> {b:?}"
            );
        }
        assert_eq!(numstat::Differ::default().numstat(b"a\0b", b"c"), (0, 0));
        assert_eq!(numstat::count_lines(b"a\nb"), 2);
    }

    #[test]
    fn fix_words() {
        for m in [
            "fix: x",
            "Fixes #3",
            "hotfix",
            "Revert \"a\"",
            "bugfix(core)",
            "regressions",
            "patched it",
            "a bug",
        ] {
            assert!(is_fix(m.as_bytes()), "{m}");
        }
        for m in [
            "prefix tweak",
            "debugging",
            "dispatch",
            "suffixed",
            "add feature",
            "fixture",
        ] {
            assert!(!is_fix(m.as_bytes()), "{m}");
        }
    }

    #[test]
    fn ignore_patterns() {
        let p = HistoryOpts::default().ignore_paths;
        for path in [
            "package-lock.json",
            "web/yarn.lock",
            "Cargo.lock",
            "x/dist/a.js",
            "a.min.js",
            "build/x.py",
        ] {
            assert!(ignored(path.as_bytes(), &p), "{path}");
        }
        for path in ["src/build.rs", "lock.py", "distro/a.py", "src/a.js"] {
            assert!(!ignored(path.as_bytes(), &p), "{path}");
        }
    }

    #[test]
    fn hotspot_ranking() {
        let fh = |path: &str, commits| FileHistory {
            path: path.into(),
            commits,
            ..Default::default()
        };
        let fm = |path: &str, ccn: &[u32], code| FileMetrics {
            imports: Vec::new(),
            path: path.into(),
            lang: Lang::Python,
            content_hash: 0,
            lines: LineCounts {
                code,
                comment: 0,
                blank: 0,
            },
            functions: ccn
                .iter()
                .map(|&ccn| FunctionMetrics {
                    name: "f".into(),
                    start_line: 1,
                    end_line: 2,
                    nloc: 1,
                    ccn,
                    ..Default::default()
                })
                .collect(),
            tokens: vec![],
        };
        let h = HistoryReport {
            commits_scanned: 10,
            files: vec![fh("a.py", 10), fh("b.py", 5), fh("c.py", 1)],
            coupling: vec![],
            ..Default::default()
        };
        let files = vec![
            fm("./a.py", &[2, 3], 50),
            fm("b.py", &[12], 80),
            fm("c.py", &[], 40),
            fm("d.py", &[9], 9),
        ];
        let hs = hotspots(&h, &files);
        assert_eq!(
            hs.iter().map(|x| x.path.as_str()).collect::<Vec<_>>(),
            ["b.py", "a.py", "c.py"]
        );
        assert!((hs[0].score - 0.5).abs() < 1e-9);
        assert_eq!((hs[1].commits, hs[1].complexity, hs[1].nloc), (10, 5, 50));
    }

    #[test]
    #[ignore]
    fn dump() {
        let Ok(repo) = std::env::var("TRACKIT_HISTORY_REPO") else {
            return;
        };
        let flag = |k: &str| std::env::var(k).is_ok_and(|v| v == "1");
        let mut o = HistoryOpts {
            first_parent: flag("FP"),
            diff_merges: flag("DM"),
            follow_renames: !flag("NOFOLLOW"),
            ..Default::default()
        };
        if flag("NOFILTER") {
            o.ignore_bots = false;
            o.ignore_paths.clear();
        }
        let t = std::time::Instant::now();
        let sync = gix::ThreadSafeRepository::discover(&repo).unwrap();
        let local = sync.to_thread_local();
        let odb = pack::Reader::new(
            pack::Packs::open(&local, 64 << 20, true),
            local.objects.clone(),
        );
        let tip = local.head_id().unwrap().detach();
        let mut store = Store::default();
        let v = store.variant("", true);
        let w = walk(
            &local,
            &odb,
            tip,
            None,
            &o,
            &store,
            v,
            Strings::default(),
            &mut |_| {},
        )
        .unwrap();
        eprintln!("walk: {:?} metas={}", t.elapsed(), w.metas.len());
        let t = std::time::Instant::now();
        let r = mine(Path::new(&repo), "HEAD", &o).unwrap();
        eprintln!(
            "mine: {:?} commits={} files={} pairs={}",
            t.elapsed(),
            r.commits_scanned,
            r.files.len(),
            r.coupling.len()
        );
        if let Ok(out) = std::env::var("TRACKIT_HISTORY_OUT") {
            std::fs::write(out, serde_json::to_vec(&r).unwrap()).unwrap();
        }
    }

    /// Repo with untracked, trailer-attributed, git-ai-noted, plain-bot and agent-bot commits.
    fn attributed() -> &'static Path {
        static DIR: OnceLock<PathBuf> = OnceLock::new();
        DIR.get_or_init(|| {
            let dir = scratch("attributed");
            let d = dir.as_path();
            let hank = ("Hank", "hank@x.com");
            let ivy = ("Ivy", "ivy@x.com");
            let bot = ("dependabot[bot]", "49699333+dependabot[bot]@users.noreply.github.com");
            let agent = ("copilot-swe-agent[bot]", "198982749+Copilot@users.noreply.github.com");
            let f = |l: &[&str]| l.iter().map(|x| format!("{x}\n")).collect::<String>();
            let mut lines: Vec<String> = (1..=10).map(|i| format!("alpha_{i:02} = {i}")).collect();
            let cur = |l: &Vec<String>| f(&l.iter().map(String::as_str).collect::<Vec<_>>());
            git(d, &["init", "-q", "-b", "main"], hank, 1);
            write(d, "f.py", &cur(&lines));
            commit(d, "start", hank, 1);
            lines[0] = "beta_01 = 1".into();
            lines[1] = "beta_02 = 2".into();
            lines.extend(["beta_03 = 3", "beta_04 = 4", "beta_05 = 5"].map(String::from));
            write(d, "f.py", &cur(&lines));
            git(d, &["commit", "-qam", "tweak", "-m", "Co-authored-by: Claude <noreply@anthropic.com>"], hank, 2);
            write(d, "g.py", &f(&["gamma_1 = 1", "gamma_2 = 2", "gamma_3 = 3", "gamma_4 = 4"]));
            commit(d, "add g", hank, 3);
            let note = "g.py\n  s_aaaaaaaaaaaaaa::t_bbbbbbbbbbbbbb 1-2\n  h_cccccccccccccc 3\n---\n{\"schema_version\": \"authorship/3.0.0\", \"git_ai_version\": \"1.4.5\", \"base_commit_sha\": \"0\", \"prompts\": {}, \"humans\": {\"h_cccccccccccccc\": {\"author\": \"Hank <hank@x.com>\"}}, \"sessions\": {\"s_aaaaaaaaaaaaaa\": {\"agent_id\": {\"tool\": \"claude\", \"id\": \"c\", \"model\": \"m\"}, \"human_author\": \"hank@x.com\"}}}\n";
            git(d, &["notes", "--ref=ai", "add", "-m", note, "HEAD"], hank, 3);
            lines[9] = "bot_10 = 10".into();
            write(d, "f.py", &cur(&lines));
            git(d, &["commit", "-qam", "bump"], bot, 4);
            lines[2] = "ivy_03 = 3".into();
            write(d, "f.py", &cur(&lines));
            write(d, "g.py", &f(&["gamma_1 = 1", "gamma_2 = 2", "gamma_4 = 4"]));
            git(d, &["commit", "-qam", "edit"], ivy, 30);
            lines[3] = "agent_04 = 4".into();
            write(d, "f.py", &cur(&lines));
            git(d, &["commit", "-qam", "agent edit"], agent, 31);
            dir
        })
    }

    #[test]
    fn line_metrics_split_by_origin() {
        let o = HistoryOpts::default();
        let r = mine(attributed(), "HEAD", &o).unwrap();
        let l = r.lines.as_ref().unwrap();
        assert_eq!(
            (l.note_commits, l.trailer_commits, l.rework_days),
            (1, 2, 21)
        );
        let all = l.periods.iter().find(|p| p.period == "all").unwrap();
        assert_eq!(all.commits, 5);
        let key = |s: &LineStats| {
            (
                s.added, s.new_work, s.removed, s.rework, s.refactor, s.alive, s.moved, s.copied,
            )
        };
        assert_eq!(key(&all.untracked), (12, 11, 4, 2, 2, 7, 0, 0));
        assert_eq!(key(&all.ai), (8, 5, 0, 0, 0, 8, 0, 0));
        assert_eq!(key(&all.human), (1, 1, 1, 0, 1, 0, 0, 0));
        assert_eq!(key(&all.all), (21, 17, 5, 2, 3, 15, 0, 0));
        assert!((all.all.rework_rate - 2.0 / 22.0).abs() < 1e-12);
        assert!((all.untracked.survivorship - 7.0 / 12.0).abs() < 1e-12);
        assert_eq!((l.tip_lines, l.tip_unknown), (16, 1));
        let wide = mine(
            attributed(),
            "HEAD",
            &HistoryOpts {
                rework_days: 40,
                ..o.clone()
            },
        )
        .unwrap();
        let all = wide
            .lines
            .unwrap()
            .periods
            .into_iter()
            .find(|p| p.period == "all")
            .unwrap();
        assert_eq!((all.all.rework, all.all.refactor), (5, 0));
        let cache = scratch("attributed-store");
        let cold = serde_json::to_string(&r).unwrap();
        for _ in 0..2 {
            assert_eq!(json(attributed(), &o, Some(&cache)), cold);
        }
        let fp = mine(
            attributed(),
            "HEAD",
            &HistoryOpts {
                first_parent: true,
                ..o
            },
        )
        .unwrap();
        assert!(fp.lines.is_none());
    }

    #[test]
    fn ownership_from_mine() {
        let o = HistoryOpts {
            former: vec!["hank@x.com".into()],
            ..Default::default()
        };
        let r = mine(attributed(), "HEAD", &o).unwrap();
        let own = r.ownership.unwrap();
        let row = |p: &str| own.files.iter().find(|f| f.path == p).unwrap().clone();
        let f = row("f.py");
        assert_eq!(
            (
                f.main_author.as_str(),
                f.added,
                f.total_added,
                f.revisions,
                f.authors
            ),
            ("Hank", 15, 16, 3, 2)
        );
        assert!((f.fragmentation - 4.0 / 9.0).abs() < 1e-9);
        let g = row("g.py");
        assert_eq!((g.added, g.total_added, g.revisions), (4, 4, 2));
        assert!((g.fragmentation - 0.5).abs() < 1e-9);
        assert!(own.knowledge_islands.is_empty());
        assert_eq!(own.truck_factor, 1);
        assert_eq!(own.truck_factor_after, Some(0));
    }

    #[test]
    fn missing_cochange_warns_once_per_partner() {
        let pair = |a: &str, b: &str, shared, degree| Coupling {
            a: a.into(),
            b: b.into(),
            shared,
            degree,
        };
        let h = HistoryReport {
            coupling: vec![
                pair("a.rs", "b.rs", 8, 0.8),
                pair("a.rs", "c.rs", 8, 0.5),
                pair("a.rs", "d.rs", 3, 0.9),
                pair("a.rs", "gone.rs", 9, 0.9),
            ],
            ..Default::default()
        };
        let changed: std::collections::HashSet<String> = ["a.rs".to_string()].into();
        let exists = |p: &str| p != "gone.rs";
        let got = missing_cochange(&h, &changed, 0.6, 5, &exists);
        assert_eq!(got.len(), 1);
        assert_eq!(
            (got[0].path.as_str(), got[0].symbol.as_deref()),
            ("a.rs", Some("b.rs"))
        );
        assert_eq!(
            got[0].fingerprint,
            crate::rules::fingerprint(MISSING_COCHANGE, "a.rs", "b.rs")
        );
        let again = missing_cochange(&h, &changed, 0.6, 5, &exists);
        assert_eq!(again[0].fingerprint, got[0].fingerprint);
        let both: std::collections::HashSet<String> =
            ["a.rs".to_string(), "b.rs".to_string()].into();
        assert!(missing_cochange(&h, &both, 0.6, 5, &exists).is_empty());
        assert_eq!(missing_cochange(&h, &changed, 0.5, 3, &exists).len(), 3);
        let b: std::collections::HashSet<String> = ["b.rs".to_string()].into();
        assert_eq!(
            missing_cochange(&h, &b, 0.6, 5, &exists)[0]
                .symbol
                .as_deref(),
            Some("a.rs")
        );
    }
}
