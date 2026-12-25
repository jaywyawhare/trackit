use crate::cache::{Cache, Key};
use crate::coverage::innermost;
use crate::health::HealthReport;
use crate::history::{rel, sorting, tree_entry};
use crate::model::*;
use anyhow::Result;
use gix::hash::ObjectId;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::Path;

pub const FORMULA: &str = "t1: score = (10-health)/9 * commits/max_commits * (1 + (partners/max + authors/max + findings/max)/3); untested u1: (1-coverage) * ccn * ln(1+commits)";

const KEEP: usize = 50;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileTarget {
    pub path: String,
    pub score: f64,
    pub health: f64,
    pub commits: u32,
    pub authors: u32,
    pub coupled: u32,
    pub findings: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FunctionHotspot {
    pub path: String,
    pub name: String,
    pub start_line: u32,
    pub changes: u32,
    pub lines_changed: u32,
    pub ccn: u32,
    pub nloc: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveClone {
    pub a: CloneSpan,
    pub b: CloneSpan,
    pub tokens: u32,
    pub shared: u32,
    pub degree: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UntestedFunction {
    pub path: String,
    pub name: String,
    pub start_line: u32,
    pub ccn: u32,
    pub commits: u32,
    pub coverage: f64,
    pub risk: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TargetsReport {
    pub formula: String,
    pub files: Vec<FileTarget>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub xray_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub functions: Vec<FunctionHotspot>,
    pub live_clones: Vec<LiveClone>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub untested: Vec<UntestedFunction>,
}

/// Ranked file targets from health, history and findings.
pub fn file_targets(r: &Report, h: &HealthReport) -> Vec<FileTarget> {
    let Some(hist) = &r.history else {
        return Vec::new();
    };
    let fh: HashMap<&str, &FileHistory> = hist.files.iter().map(|f| (rel(&f.path), f)).collect();
    let mut partners: HashMap<&str, u32> = HashMap::new();
    for c in &hist.coupling {
        *partners.entry(rel(&c.a)).or_default() += 1;
        *partners.entry(rel(&c.b)).or_default() += 1;
    }
    let mut findings: HashMap<&str, u32> = HashMap::new();
    for f in &r.findings {
        if f.rule != "history/hotspot" {
            *findings.entry(rel(&f.path)).or_default() += 1;
        }
    }
    let rows: Vec<(&str, f64, u32, u32, u32, u32)> = h
        .files
        .iter()
        .filter_map(|f| {
            let p = rel(&f.path);
            let hi = fh.get(p)?;
            Some((
                p,
                f.score,
                hi.commits,
                hi.authors,
                partners.get(p).copied().unwrap_or(0),
                findings.get(p).copied().unwrap_or(0),
            ))
        })
        .collect();
    let max = |i: usize| -> f64 {
        rows.iter()
            .map(|r| [r.2, r.3, r.4, r.5][i])
            .max()
            .unwrap_or(0)
            .max(1) as f64
    };
    let (mc, ma, mp, mf) = (max(0), max(1), max(2), max(3));
    let mut out: Vec<FileTarget> = rows
        .into_iter()
        .map(|(p, health, commits, authors, coupled, nf)| {
            let s = (10.0 - health) / 9.0 * f64::from(commits) / mc
                * (1.0
                    + (f64::from(coupled) / mp + f64::from(authors) / ma + f64::from(nf) / mf)
                        / 3.0);
            FileTarget {
                path: p.to_string(),
                score: (s * 10_000.0).round() / 10_000.0,
                health,
                commits,
                authors,
                coupled,
                findings: nf,
            }
        })
        .filter(|t| t.score > 0.0)
        .collect();
    out.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.path.cmp(&b.path))
    });
    out.truncate(KEEP);
    out
}

/// Clone pairs across two files that also change together, by coupling degree then size.
pub fn live_clones(r: &Report) -> Vec<LiveClone> {
    let (Some(dup), Some(hist)) = (&r.dup, &r.history) else {
        return Vec::new();
    };
    let coupled: HashMap<(&str, &str), &Coupling> = hist
        .coupling
        .iter()
        .flat_map(|c| [((rel(&c.a), rel(&c.b)), c), ((rel(&c.b), rel(&c.a)), c)])
        .collect();
    let mut out: Vec<LiveClone> = dup
        .pairs
        .iter()
        .filter_map(|p| {
            let c = coupled.get(&(rel(&p.a.path), rel(&p.b.path)))?;
            Some(LiveClone {
                a: p.a.clone(),
                b: p.b.clone(),
                tokens: p.tokens,
                shared: c.shared,
                degree: c.degree,
            })
        })
        .collect();
    out.sort_by(|x, y| {
        y.degree
            .total_cmp(&x.degree)
            .then(y.tokens.cmp(&x.tokens))
            .then_with(|| (&x.a.path, x.a.start_line).cmp(&(&y.a.path, y.a.start_line)))
    });
    out.truncate(KEEP);
    out
}

/// Complex, churned, untested functions: `(1 - coverage) * ccn * ln(1 + commits)`, top `n`.
pub fn untested(
    r: &Report,
    cov: &crate::coverage::CoverageReport,
    n: usize,
) -> Vec<UntestedFunction> {
    let commits: HashMap<&str, u32> = r
        .history
        .as_ref()
        .map(|h| h.files.iter().map(|f| (rel(&f.path), f.commits)).collect())
        .unwrap_or_default();
    let funcs: HashMap<(&str, &str, u32), &FunctionMetrics> = r
        .files
        .iter()
        .flat_map(|f| {
            f.functions
                .iter()
                .map(move |g| ((f.path.as_str(), g.name.as_str(), g.start_line), g))
        })
        .collect();
    let mut out: Vec<UntestedFunction> = cov
        .functions
        .iter()
        .filter_map(|c| {
            let g = funcs.get(&(c.path.as_str(), c.name.as_str(), c.start_line))?;
            let commits = commits.get(rel(&c.path)).copied().unwrap_or(0);
            let risk = (1.0 - c.ratio) * f64::from(g.ccn) * (1.0 + f64::from(commits)).ln();
            Some(UntestedFunction {
                path: c.path.clone(),
                name: c.name.clone(),
                start_line: c.start_line,
                ccn: g.ccn,
                commits,
                coverage: c.ratio,
                risk: (risk * 1000.0).round() / 1000.0,
            })
        })
        .filter(|u| u.risk > 0.0)
        .collect();
    out.sort_by(|a, b| {
        b.risk
            .total_cmp(&a.risk)
            .then_with(|| (&a.path, a.start_line).cmp(&(&b.path, b.start_line)))
    });
    out.truncate(n);
    out
}

/// Health, file targets and live clones for a finished report. Cheap: no I/O.
pub fn enrich(r: &mut Report, t: &crate::rules::Thresholds) {
    if r.files.is_empty() {
        return;
    }
    let h = crate::health::report(r, t);
    if r.history.is_some() {
        let mut tr = r.targets.take().unwrap_or_default();
        tr.formula = FORMULA.into();
        tr.files = file_targets(r, &h);
        tr.live_clones = live_clones(r);
        if let Some(c) = &r.coverage {
            tr.untested = untested(r, c, KEEP);
        }
        r.targets = Some(tr);
    }
    r.health = Some(h);
}

/// Child entry `name` of tree `tree`.
fn child(repo: &gix::Repository, tree: ObjectId, name: &[u8]) -> Option<ObjectId> {
    let obj = repo.find_object(tree).ok()?;
    tree_entry(&obj.data, tree.kind(), name).map(|e| e.0)
}

/// Blob ids of `path` in the `new` and `old` trees, descending only while they differ; None when unchanged.
fn changed(
    repo: &gix::Repository,
    new: ObjectId,
    old: Option<ObjectId>,
    path: &[&[u8]],
) -> Option<(Option<ObjectId>, ObjectId)> {
    let (mut n, mut o) = (new, old);
    for comp in path {
        if Some(n) == o {
            return None;
        }
        n = child(repo, n, comp)?;
        o = o.and_then(|o| child(repo, o, comp));
    }
    (Some(n) != o).then_some((o, n))
}

/// Touched new-revision line spans with changed-line counts; a pure removal touches the line after it.
fn hunks(old: &[u8], new: &[u8]) -> Vec<(u32, u32, u32)> {
    use gix::diff::blob::{Algorithm, Diff, InternedInput};
    let input = InternedInput::new(old, new);
    let mut d = Diff::compute(Algorithm::Myers, &input);
    d.postprocess_lines(&input);
    d.hunks()
        .map(|h| {
            let removed = h.before.end - h.before.start;
            let added = h.after.end - h.after.start;
            if added == 0 {
                let at = h.after.start.max(1).min(input.after.len() as u32);
                let at = if h.after.start < input.after.len() as u32 {
                    h.after.start + 1
                } else {
                    at
                };
                (at, at, removed)
            } else {
                (h.after.start + 1, h.after.end, added + removed)
            }
        })
        .collect()
}

/// Per function name: (changes, lines) from one diff, attributing each line to the innermost function.
fn attribute(
    funcs: &[FunctionMetrics],
    spans: &[(u32, u32, u32)],
    out: &mut HashMap<String, (u32, u32)>,
) {
    let mut touched: HashMap<usize, u32> = HashMap::new();
    for &(lo, hi, weight) in spans {
        let n = hi - lo + 1;
        let mut hit: HashMap<usize, u32> = HashMap::new();
        for line in lo..=hi {
            if let Some(i) = innermost(funcs, line, 0) {
                *hit.entry(i).or_default() += 1;
            }
        }
        for (i, c) in hit {
            *touched.entry(i).or_default() +=
                (u64::from(weight) * u64::from(c)).div_ceil(u64::from(n)) as u32;
        }
    }
    for (i, lines) in touched {
        let e = out.entry(funcs[i].name.clone()).or_default();
        e.0 += 1;
        e.1 += lines;
    }
}

pub struct XrayOpts {
    pub files: usize,
    pub max_commits: Option<u32>,
    pub since: Option<i64>,
}

/// Rank functions of the top hotspot files by non-merge commits touching them; HEAD only, renames not followed.
pub fn xray(
    root: &Path,
    r: &Report,
    cache: &Cache,
    opts: &XrayOpts,
) -> Result<(Vec<String>, Vec<FunctionHotspot>)> {
    let files: Vec<String> = r
        .hotspots
        .iter()
        .take(opts.files)
        .map(|h| h.path.clone())
        .collect();
    if files.is_empty() {
        return Ok((files, Vec::new()));
    }
    let (tsr, prefix) = crate::history::discover(root)?;
    let repo = tsr.to_thread_local();
    let tip = repo
        .rev_parse_single("HEAD")?
        .object()?
        .peel_to_commit()?
        .id;
    let head = |p: &str| r.files.iter().find(|f| rel(&f.path) == rel(p));
    let memo_key = {
        let mut h = xxhash_rust::xxh3::Xxh3::new();
        h.update(b"xray1");
        h.update(tip.as_bytes());
        h.update(&opts.max_commits.map_or(u64::MAX, u64::from).to_le_bytes());
        h.update(&opts.since.unwrap_or(i64::MIN).to_le_bytes());
        for p in &files {
            h.update(p.as_bytes());
            let hash = head(p).map_or(0, |f| f.content_hash);
            h.update(&hash.to_le_bytes());
        }
        h.digest()
    };
    if let Some(hit) = cache.get_memo::<Vec<FunctionHotspot>>(memo_key) {
        return Ok((files, hit));
    }
    let mut commits: Vec<(ObjectId, Option<ObjectId>)> = Vec::new();
    for info in repo.rev_walk([tip]).sorting(sorting(opts.since)).all()? {
        let info = info?;
        if info.parent_ids.len() > 1 {
            continue;
        }
        if opts
            .max_commits
            .is_some_and(|m| commits.len() >= m as usize)
        {
            break;
        }
        commits.push((info.id, info.parent_ids.first().copied()));
    }
    let full: Vec<String> = files.iter().map(|p| format!("{prefix}{p}")).collect();
    let comps: Vec<Vec<&[u8]>> = full
        .iter()
        .map(|p| p.split('/').map(str::as_bytes).collect())
        .collect();
    let changes: Vec<(usize, usize, Option<ObjectId>, ObjectId)> = commits
        .par_iter()
        .enumerate()
        .map_init(
            || crate::scan::local_repo(&tsr),
            |repo, (ci, &(id, parent))| {
                let tree = |c: ObjectId| {
                    repo.find_commit(c)
                        .ok()
                        .and_then(|c| c.tree_id().ok())
                        .map(|t| t.detach())
                };
                let Some(nt) = tree(id) else {
                    return Vec::new();
                };
                let ot = parent.and_then(tree);
                comps
                    .iter()
                    .enumerate()
                    .filter_map(|(fi, c)| changed(repo, nt, ot, c).map(|(o, n)| (ci, fi, o, n)))
                    .collect::<Vec<_>>()
            },
        )
        .flatten()
        .collect();
    let langs: Vec<Option<Lang>> = files.iter().map(|p| crate::lang::detect(p)).collect();
    let mut seen = HashSet::new();
    let mut todo: Vec<(String, ObjectId, Lang)> = changes
        .iter()
        .rev()
        .filter_map(|&(_, fi, _, n)| Some((files[fi].clone(), n, langs[fi]?)))
        .filter(|(_, n, _)| seen.insert(*n))
        .collect();
    let blobs: Vec<(ObjectId, Lang)> = todo.iter().map(|(_, o, l)| (*o, *l)).collect();
    todo.retain(|(_, o, l)| cache.peek(Key::blob(o.as_bytes(), *l), false).is_none());
    crate::trend::analyze_todo(&tsr, &todo, cache, false);
    let metrics: HashMap<ObjectId, std::sync::Arc<FileMetrics>> = blobs
        .into_iter()
        .filter_map(|(o, l)| Some((o, cache.peek(Key::blob(o.as_bytes(), l), false)?)))
        .collect();
    let per_file: Vec<HashMap<String, (u32, u32)>> = (0..files.len())
        .into_par_iter()
        .map_init(
            || crate::scan::local_repo(&tsr),
            |repo, fi| {
                let mut acc = HashMap::new();
                for &(_, _, o, n) in changes.iter().filter(|c| c.1 == fi) {
                    let Some(fm) = metrics.get(&n) else { continue };
                    let Ok(new) = repo.find_object(n) else {
                        continue;
                    };
                    let old = o.and_then(|o| repo.find_object(o).ok());
                    let old_data: &[u8] = old.as_ref().map_or(&[], |o| &o.data);
                    attribute(&fm.functions, &hunks(old_data, &new.data), &mut acc);
                }
                acc
            },
        )
        .collect();
    let mut out = Vec::new();
    for (fi, acc) in per_file.into_iter().enumerate() {
        let Some(head) = head(&files[fi]) else {
            continue;
        };
        let mut largest: HashMap<&str, &FunctionMetrics> = HashMap::new();
        for g in &head.functions {
            let e = largest.entry(g.name.as_str()).or_insert(g);
            if g.nloc > e.nloc {
                *e = g;
            }
        }
        let mut done = HashSet::new();
        for g in &head.functions {
            if !done.insert(g.name.as_str()) {
                continue;
            }
            let g = largest[g.name.as_str()];
            let Some(&(changes, lines)) = acc.get(&g.name) else {
                continue;
            };
            out.push(FunctionHotspot {
                path: files[fi].clone(),
                name: g.name.clone(),
                start_line: g.start_line,
                changes,
                lines_changed: lines,
                ccn: g.ccn,
                nloc: g.nloc,
            });
        }
    }
    out.sort_by(|a, b| {
        b.changes
            .cmp(&a.changes)
            .then(b.ccn.cmp(&a.ccn))
            .then_with(|| (&a.path, a.start_line).cmp(&(&b.path, b.start_line)))
    });
    cache.put_memo(memo_key, &out);
    Ok((files, out))
}

/// Text section for the human report.
pub fn summary(t: &TargetsReport, top: usize) -> String {
    let mut o = String::new();
    if !t.files.is_empty() {
        let _ = writeln!(o, "\nrefactoring targets (fix first):");
        let _ = writeln!(
            o,
            "  {:>7} {:>6} {:>7} {:>7} {:>7} {:>8}  path",
            "score", "health", "commits", "authors", "coupled", "findings"
        );
        for f in t.files.iter().take(top) {
            let _ = writeln!(
                o,
                "  {:>7.3} {:>6.2} {:>7} {:>7} {:>7} {:>8}  {}",
                f.score, f.health, f.commits, f.authors, f.coupled, f.findings, f.path
            );
        }
    }
    if !t.functions.is_empty() {
        let _ = writeln!(
            o,
            "\nfunction hotspots (x-ray of {} files):",
            t.xray_files.len()
        );
        let _ = writeln!(
            o,
            "  {:>7} {:>7} {:>5} {:>5}  function",
            "changes", "lines", "ccn", "nloc"
        );
        for f in t.functions.iter().take(top) {
            let _ = writeln!(
                o,
                "  {:>7} {:>7} {:>5} {:>5}  {}:{} {}",
                f.changes, f.lines_changed, f.ccn, f.nloc, f.path, f.start_line, f.name
            );
        }
    }
    if !t.live_clones.is_empty() {
        let _ = writeln!(
            o,
            "\nlive clones (duplicated and changed together): {}",
            t.live_clones.len()
        );
        for c in t.live_clones.iter().take(top) {
            let _ = writeln!(
                o,
                "  {:>5.1}% {:>4} shared {:>5} tok  {}:{}-{} <-> {}:{}-{}",
                c.degree * 100.0,
                c.shared,
                c.tokens,
                c.a.path,
                c.a.start_line,
                c.a.end_line,
                c.b.path,
                c.b.start_line,
                c.b.end_line
            );
        }
    }
    if !t.untested.is_empty() {
        let _ = writeln!(o, "\ncomplex, churned, untested:");
        let _ = writeln!(
            o,
            "  {:>7} {:>5} {:>7} {:>6}  function",
            "risk", "ccn", "commits", "cov%"
        );
        for u in t.untested.iter().take(top) {
            let _ = writeln!(
                o,
                "  {:>7.2} {:>5} {:>7} {:>6.1}  {}:{} {}",
                u.risk,
                u.ccn,
                u.commits,
                u.coverage * 100.0,
                u.path,
                u.start_line,
                u.name
            );
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::coverage::tests::func as f;

    #[test]
    fn hunks_and_attribution() {
        let old = b"a\nb\nc\nd\ne\nf\n";
        let new = b"a\nB\nc\nd\nf\nX\n";
        let h = hunks(old, new);
        assert_eq!(h, vec![(2, 2, 2), (5, 5, 1), (6, 6, 1)]);
        let funcs = vec![f("outer", 1, 6), f("outer.inner", 4, 5)];
        let mut acc = HashMap::new();
        attribute(&funcs, &h, &mut acc);
        assert_eq!(acc["outer"], (1, 3));
        assert_eq!(acc["outer.inner"], (1, 1));
        let h = hunks(b"", b"x\ny\n");
        assert_eq!(h, vec![(1, 2, 2)]);
    }

    fn sample() -> Report {
        let mut r = crate::rules::tests::sample();
        r.files.push(crate::rules::tests::file(
            "b.py",
            vec![crate::rules::tests::func("g", 1, 3)],
        ));
        r.history = Some(HistoryReport {
            commits_scanned: 20,
            files: vec![
                FileHistory {
                    path: "a.py".into(),
                    commits: 10,
                    authors: 2,
                    ..Default::default()
                },
                FileHistory {
                    path: "b.py".into(),
                    commits: 5,
                    authors: 1,
                    ..Default::default()
                },
            ],
            coupling: vec![Coupling {
                a: "a.py".into(),
                b: "b.py".into(),
                shared: 5,
                degree: 66.7,
            }],
            ..Default::default()
        });
        r
    }

    #[test]
    fn file_targets_formula() {
        let mut r = sample();
        let t = crate::rules::Thresholds::default();
        r.findings = crate::rules::evaluate(&r, &t);
        let h = crate::health::report(&r, &t);
        let tg = file_targets(&r, &h);
        assert_eq!(tg.len(), 1);
        let a = &tg[0];
        assert_eq!(a.health, 5.25);
        let want = (10.0 - 5.25) / 9.0 * 1.0 * (1.0 + 3.0 / 3.0);
        assert!((a.score - want).abs() < 1e-4, "{} vs {want}", a.score);
        assert_eq!((a.commits, a.authors, a.coupled, a.findings), (10, 2, 1, 2));
    }

    #[test]
    fn live_clones_need_coupling() {
        let mut r = sample();
        let span = |p: &str, s: u32| CloneSpan {
            path: p.into(),
            start_line: s,
            end_line: s + 10,
        };
        r.dup = Some(DupReport {
            pairs: vec![
                ClonePair {
                    a: span("a.py", 1),
                    b: span("b.py", 5),
                    tokens: 80,
                },
                ClonePair {
                    a: span("a.py", 40),
                    b: span("c.py", 1),
                    tokens: 200,
                },
            ],
            ..Default::default()
        });
        let lc = live_clones(&r);
        assert_eq!(lc.len(), 1);
        assert_eq!((lc[0].shared, lc[0].degree, lc[0].tokens), (5, 66.7, 80));
    }

    #[test]
    fn untested_risk() {
        let r = sample();
        let cov = crate::coverage::CoverageReport {
            functions: vec![
                crate::coverage::FunctionCoverage {
                    path: "a.py".into(),
                    name: "big".into(),
                    start_line: 10,
                    covered: 1,
                    coverable: 4,
                    ratio: 0.25,
                },
                crate::coverage::FunctionCoverage {
                    path: "a.py".into(),
                    name: "ok".into(),
                    start_line: 90,
                    covered: 4,
                    coverable: 4,
                    ratio: 1.0,
                },
            ],
            ..Default::default()
        };
        let u = untested(&r, &cov, 10);
        assert_eq!(u.len(), 1);
        assert_eq!(u[0].risk, 53.953);
    }
}
