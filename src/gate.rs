use crate::baseline::{
    Baseline, BaselineState, Carry, Comparison, Entry, How, Matched, rule_version,
};
use crate::history;
use crate::model::*;
use crate::rules::{self, Level, RULES, Thresholds};
use gix::bstr::ByteSlice;
use gix::hash::ObjectId;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use xxhash_rust::xxh3::xxh3_64;

pub const SMALL_CHANGE_LINES: u32 = 20;

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct GateConfig {
    pub no_decline: bool,
    pub changed_lines: bool,
}

/// Stdout of `git -C root args`, failing with its stderr.
pub(crate) fn git_stdout(root: &Path, args: &[&str]) -> anyhow::Result<Vec<u8>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "core.quotePath=false"])
        .args(args)
        .output()?;
    if !out.status.success() {
        anyhow::bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(out.stdout)
}

/// Names in NUL-separated git output.
pub(crate) fn nul_names(out: &[u8]) -> impl Iterator<Item = String> + '_ {
    out.split(|&b| b == 0)
        .filter(|l| !l.is_empty())
        .map(|l| String::from_utf8_lossy(l).into_owned())
}

impl GateConfig {
    /// Read the `[gate]` table, ignoring every other key.
    pub fn from_toml(s: &str) -> anyhow::Result<Self> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct File {
            gate: GateConfig,
        }
        Ok(toml::from_str::<File>(s)?.gate)
    }
}

pub struct Git {
    repo: gix::Repository,
    prefix: String,
    workdir: PathBuf,
}

impl Git {
    /// Open the repository containing `root`.
    pub fn open(root: &Path) -> anyhow::Result<Self> {
        let (sync, prefix) = history::discover(root)?;
        let repo = sync.to_thread_local();
        let workdir = repo
            .workdir()
            .ok_or_else(|| anyhow::anyhow!("{}: no worktree", root.display()))?
            .canonicalize()?;
        Ok(Git {
            repo,
            prefix,
            workdir,
        })
    }

    fn peel(&self, spec: &str) -> anyhow::Result<ObjectId> {
        let spec = if spec.is_empty() { "HEAD" } else { spec };
        Ok(self
            .repo
            .rev_parse_single(spec)
            .map_err(|e| anyhow::anyhow!("{spec}: {e}"))?
            .object()?
            .peel_to_commit()?
            .id)
    }

    /// Commit for `spec`; `A...B` (either side may be empty, meaning HEAD) is their merge base.
    pub fn resolve(&self, spec: &str) -> anyhow::Result<ObjectId> {
        let Some((a, b)) = spec.split_once("...") else {
            return self.peel(spec);
        };
        self.merge_base(self.peel(a)?, self.peel(b)?)
            .ok_or_else(|| anyhow::anyhow!("{spec}: no merge base"))
    }

    fn merge_base(&self, a: ObjectId, b: ObjectId) -> Option<ObjectId> {
        self.repo
            .merge_base(a, b)
            .ok()
            .flatten()
            .map(|id| id.detach())
    }

    /// HEAD commit.
    pub fn head(&self) -> anyhow::Result<ObjectId> {
        self.peel("HEAD")
    }

    /// Contents of `path` (relative to the analyzed root) at `commit`, None when absent.
    pub fn blob(&self, commit: ObjectId, path: &str) -> anyhow::Result<Option<Vec<u8>>> {
        let tree = self.repo.find_commit(commit)?.tree()?;
        let full = format!("{}{path}", self.prefix);
        match tree.lookup_entry_by_path(full.as_str())? {
            Some(e) if e.mode().is_blob() => Ok(Some(e.object()?.detach().data)),
            _ => Ok(None),
        }
    }

    /// Path of `p` relative to the analyzed root, for reading it from a commit.
    pub fn relative(&self, p: &Path) -> anyhow::Result<String> {
        let abs = std::path::absolute(p)?;
        let abs = match (abs.parent().map(Path::canonicalize), abs.file_name()) {
            (Some(Ok(dir)), Some(name)) => dir.join(name),
            _ => abs,
        };
        let rel = abs
            .strip_prefix(&self.workdir)
            .map_err(|_| anyhow::anyhow!("{} is outside the repository", p.display()))?;
        let rel = rel.to_string_lossy().replace('\\', "/");
        rel.strip_prefix(&self.prefix)
            .map(str::to_string)
            .ok_or_else(|| anyhow::anyhow!("{} is outside the analyzed directory", p.display()))
    }

    /// Files git sees renamed between commits `from` and `to`, old to new path, relative to the analyzed root.
    pub fn renames(&self, from: ObjectId, to: ObjectId) -> anyhow::Result<HashMap<String, String>> {
        let mut out = HashMap::new();
        if from == to {
            return Ok(out);
        }
        let old = self.repo.find_commit(from)?.tree()?;
        let new = self.repo.find_commit(to)?.tree()?;
        let opts = gix::diff::Options::default().with_rewrites(Some(gix::diff::Rewrites {
            copies: None,
            percentage: Some(0.5),
            limit: 1000,
            track_empty: false,
        }));
        for c in self.repo.diff_tree_to_tree(&old, &new, opts)? {
            if let gix::diff::tree_with_rewrites::Change::Rewrite {
                source_location,
                location,
                copy: false,
                entry_mode,
                ..
            } = c
            {
                if !entry_mode.is_blob() {
                    continue;
                }
                let (s, d) = (source_location.to_str_lossy(), location.to_str_lossy());
                if let (Some(s), Some(d)) = (
                    s.strip_prefix(self.prefix.as_str()),
                    d.strip_prefix(self.prefix.as_str()),
                ) {
                    out.insert(s.to_string(), d.to_string());
                }
            }
        }
        Ok(out)
    }

    /// Commit a baseline describes: its recorded commit, else the last commit reachable from `at` that changed the file.
    pub fn baseline_commit(
        &self,
        b: &Baseline,
        file: &str,
        at: Option<ObjectId>,
    ) -> Option<ObjectId> {
        if let Some(id) = b
            .commit
            .as_deref()
            .and_then(|c| ObjectId::from_hex(c.as_bytes()).ok())
            .filter(|id| self.repo.find_commit(*id).is_ok())
        {
            return Some(id);
        }
        let rev = at.map_or_else(|| "HEAD".to_string(), |id| id.to_string());
        let path = format!("{}{file}", self.prefix);
        let args = ["log", "-1", "--format=%H", &rev, "--", &path];
        let out = git_stdout(&self.workdir, &args).ok()?;
        let s = String::from_utf8_lossy(&out);
        ObjectId::from_hex(s.trim().as_bytes()).ok()
    }
}

#[derive(Default)]
pub struct Policy {
    pub thresholds: Option<Thresholds>,
    pub gate: GateConfig,
    pub baseline: Option<Baseline>,
    pub from: Option<ObjectId>,
}

impl Policy {
    /// Read `trackit.toml` and the baseline from the checkout or commit `from`, so a change cannot weaken its own gate.
    pub fn load(root: &Path, from: Option<&str>, baseline: &Path) -> anyhow::Result<Self> {
        let Some(spec) = from else {
            let path = root.join(rules::CONFIG_FILE);
            let gate = match std::fs::read_to_string(&path) {
                Ok(s) => GateConfig::from_toml(&s)
                    .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?,
                Err(_) => GateConfig::default(),
            };
            return Ok(Policy {
                gate,
                baseline: Baseline::load(baseline)?,
                ..Default::default()
            });
        };
        let git = Git::open(root)?;
        let id = git.resolve(spec)?;
        let at = |p: &str| format!("{spec}:{p}");
        let (thresholds, gate) = match git.blob(id, rules::CONFIG_FILE)? {
            Some(b) => {
                let s = String::from_utf8(b)?;
                let err = |e: anyhow::Error| anyhow::anyhow!("{}: {e}", at(rules::CONFIG_FILE));
                (
                    Thresholds::from_toml(&s).map_err(err)?,
                    GateConfig::from_toml(&s).map_err(err)?,
                )
            }
            None => Default::default(),
        };
        let rel = git.relative(baseline)?;
        let baseline = git
            .blob(id, &rel)?
            .map(|b| Baseline::parse(&b).map_err(|e| anyhow::anyhow!("{}: {e}", at(&rel))))
            .transpose()?;
        Ok(Policy {
            thresholds: Some(thresholds),
            gate,
            baseline,
            from: Some(id),
        })
    }
}

/// The effective settings that decide which findings exist.
pub fn config_json(t: &Thresholds, min_tokens: u32) -> serde_json::Value {
    serde_json::json!({ "thresholds": t, "min_tokens": min_tokens })
}

/// Hash of `config_json`.
pub fn config_hash(t: &Thresholds, min_tokens: u32) -> String {
    let v = serde_json::to_vec(&config_json(t, min_tokens)).unwrap_or_default();
    format!("{:016x}", xxh3_64(&v))
}

fn level_of(t: &Thresholds, rule: &str) -> Option<Level> {
    match rule {
        "size/file-nloc" => Some(t.file_nloc),
        "duplication/clone" => Some(t.clone_tokens),
        _ => rules::FUNCTION_RULES
            .iter()
            .find(|r| r.0 == rule)
            .map(|r| (r.2)(t)),
    }
}

fn metric_of(rule: &str, f: &FunctionMetrics) -> Option<u32> {
    rules::FUNCTION_RULES
        .iter()
        .find(|r| r.0 == rule)
        .map(|r| (r.3)(f))
}

/// Whitespace-free hash of `lines`, None when they hold no code.
fn content_key<'a>(lines: impl Iterator<Item = &'a [u8]>) -> Option<String> {
    let mut buf = Vec::new();
    for l in lines {
        let before = buf.len();
        buf.extend(l.iter().filter(|b| !b.is_ascii_whitespace()));
        if buf.len() > before {
            buf.push(b'\n');
        }
    }
    (!buf.is_empty()).then(|| format!("{:016x}", xxh3_64(&buf)))
}

/// Path-independent content key per finding in `want`: function body minus signature, or whole file for file rules.
pub fn signatures(root: &Path, report: &Report, want: &[usize]) -> Vec<Option<String>> {
    use rayon::prelude::*;
    let mut out = vec![None; report.findings.len()];
    let files = by_path(&report.files);
    let mut wanted: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for &i in want {
        if let Some(f) = report.findings.get(i) {
            wanted.entry(f.path.as_str()).or_default().push(i);
        }
    }
    let keys: Vec<(usize, Option<String>)> = wanted
        .into_par_iter()
        .flat_map_iter(|(path, idx)| {
            let text = std::fs::read(root.join(path)).unwrap_or_default();
            let lines: Vec<&[u8]> = text.lines_with_terminator().collect();
            let file = files.get(path).copied();
            idx.into_iter()
                .map(|i| {
                    let f = &report.findings[i];
                    let key = match (file, f.rule.as_str()) {
                        (Some(_), "size/file-nloc") => content_key(lines.iter().copied()),
                        (Some(file), _) => file.function_of(f).and_then(|func| {
                            let (s, e) = (func.start_line as usize, func.end_line as usize);
                            content_key(lines.get(s..e.min(lines.len()))?.iter().copied())
                        }),
                        _ => None,
                    };
                    (i, key)
                })
                .collect::<Vec<_>>()
        })
        .collect();
    for (i, k) in keys {
        out[i] = k;
    }
    out
}

/// Compare findings to the baseline, carrying entries across renames and content; returns comparison and renames used.
pub fn compare(
    base: &Baseline,
    report: &Report,
    root: &Path,
    file: &Path,
    from: Option<ObjectId>,
) -> (Comparison, HashMap<String, String>) {
    let cmp = base.compare(&report.findings);
    if cmp.new.is_empty() || cmp.absent.is_empty() {
        return (cmp, HashMap::new());
    }
    let mut carry = Carry::default();
    if let Ok(g) = Git::open(root) {
        let rel = g.relative(file).ok();
        let rel = rel.as_deref().unwrap_or(crate::baseline::DEFAULT_FILE);
        if let (Some(old), Ok(head)) = (g.baseline_commit(base, rel, from), g.head()) {
            carry.renames = g.renames(old, head).unwrap_or_default();
        }
    }
    if cmp.absent.iter().any(|e| e.sig.is_some()) {
        let want: Vec<usize> = (0..report.findings.len())
            .filter(|&i| cmp.states[i] == BaselineState::New)
            .collect();
        carry.sigs = signatures(root, report, &want);
    }
    let cmp = base.compare_with(&report.findings, &carry);
    (cmp, carry.renames)
}

/// Record the commit, effective config, rule set and content keys in a baseline being written.
pub fn stamp(
    next: &mut Baseline,
    report: &Report,
    root: &Path,
    t: &Thresholds,
    min_tokens: u32,
    head: Option<&str>,
) {
    next.commit = head.map(str::to_string);
    next.config = Some(config_json(t, min_tokens));
    next.config_hash = Some(config_hash(t, min_tokens));
    let mut rules: BTreeMap<String, u32> = RULES
        .iter()
        .chain(crate::arch::RULES)
        .map(|r| (r.id.to_string(), rule_version(r.id)))
        .collect();
    for e in &next.entries {
        rules
            .entry(e.rule.clone())
            .or_insert_with(|| rule_version(&e.rule));
    }
    next.rules = Some(rules);
    let all: Vec<usize> = (0..report.findings.len()).collect();
    let sigs = signatures(root, report, &all);
    let by_fp: HashMap<&str, &str> = report
        .findings
        .iter()
        .zip(&sigs)
        .filter_map(|(f, s)| Some((f.fingerprint.as_str(), s.as_deref()?)))
        .collect();
    for e in &mut next.entries {
        if e.sig.is_none() {
            e.sig = by_fp.get(e.fingerprint.as_str()).map(|s| s.to_string());
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Fate {
    Fixed,
    Removed,
}

#[derive(Debug, Clone, Serialize)]
pub struct Resolved {
    pub fingerprint: String,
    pub rule: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    pub state: Fate,
    pub reason: &'static str,
}

/// Split resolved entries into fixed (code exists and no longer triggers) and removed (code, rule or config changed).
pub fn classify(
    absent: &[Entry],
    stored: &Baseline,
    report: &Report,
    root: &Path,
    t: &Thresholds,
    min_tokens: u32,
    renames: &HashMap<String, String>,
) -> Vec<Resolved> {
    let files = by_path(&report.files);
    let cfg = stored.config.as_ref();
    let old_t: Option<Thresholds> = cfg
        .and_then(|c| c.get("thresholds"))
        .and_then(|v| serde_json::from_value(v.clone()).ok());
    let old_min = cfg
        .and_then(|c| c.get("min_tokens"))
        .and_then(|v| v.as_u64());
    let config_changed = stored
        .config_hash
        .as_ref()
        .is_some_and(|h| *h != config_hash(t, min_tokens));
    let exists = |p: &str| files.contains_key(p) || root.join(p).is_file();
    let triggers = |rule: &str, v: u32| {
        let now = level_of(t, rule).and_then(|l| l.classify(v)).is_some();
        let then = old_t.as_ref().map_or(now, |o| {
            level_of(o, rule).and_then(|l| l.classify(v)).is_some()
        });
        (then, now)
    };
    let by_value = |rule: &str, v: u32| match triggers(rule, v) {
        (false, _) => (Fate::Fixed, "below threshold"),
        (true, false) if config_changed => (Fate::Removed, "config changed"),
        _ => (Fate::Removed, "identity changed"),
    };
    let fate = |e: &Entry, path: &str| -> (Fate, &'static str) {
        if stored.rule_changed(&e.rule) {
            return (Fate::Removed, "rule changed");
        }
        let Some(file) = files.get(path) else {
            return if exists(path) {
                (Fate::Removed, "file excluded")
            } else {
                (Fate::Removed, "file deleted")
            };
        };
        match e.rule.as_str() {
            "size/file-nloc" => by_value(&e.rule, file.lines.code),
            "duplication/clone" => {
                let peer = e
                    .peer
                    .as_deref()
                    .map(|p| renames.get(p).map_or(p, String::as_str));
                if peer.is_some_and(|p| !exists(p)) {
                    (Fate::Removed, "file deleted")
                } else if config_changed
                    && (old_t
                        .as_ref()
                        .is_some_and(|o| o.clone_tokens != t.clone_tokens)
                        || old_min.is_some_and(|m| m != u64::from(min_tokens)))
                {
                    (Fate::Removed, "config changed")
                } else {
                    (Fate::Fixed, "clone gone")
                }
            }
            rule => {
                let Some(name) = e.symbol.as_deref() else {
                    return if config_changed {
                        (Fate::Removed, "config changed")
                    } else {
                        (Fate::Fixed, "no longer reported")
                    };
                };
                let vals: Vec<u32> = file
                    .functions
                    .iter()
                    .filter(|f| f.name == name)
                    .filter_map(|f| metric_of(rule, f))
                    .collect();
                match vals.iter().max() {
                    None if file.functions.iter().any(|f| f.name == name) => {
                        if config_changed {
                            (Fate::Removed, "config changed")
                        } else {
                            (Fate::Fixed, "no longer reported")
                        }
                    }
                    None => (Fate::Removed, "function deleted"),
                    Some(&v) => by_value(rule, v),
                }
            }
        }
    };
    absent
        .iter()
        .map(|e| {
            let path = renames.get(&e.path).unwrap_or(&e.path);
            let (state, reason) = fate(e, path);
            Resolved {
                fingerprint: e.fingerprint.clone(),
                rule: e.rule.clone(),
                path: e.path.clone(),
                symbol: e.symbol.clone(),
                state,
                reason,
            }
        })
        .collect()
}

#[derive(Debug, Clone, Default)]
pub struct ChangedLines {
    pub files: HashMap<String, Vec<(u32, u32)>>,
    pub lines: u32,
}

impl ChangedLines {
    /// True if any change in `path` touches lines `start..=end`.
    pub fn touches(&self, path: &str, start: u32, end: u32) -> bool {
        self.files
            .get(path)
            .is_some_and(|v| v.iter().any(|&(a, b)| a <= end && b >= start))
    }

    /// False for small changes, where percentage-of-new-code conditions are too noisy to gate on.
    pub fn ratio_conditions_apply(&self) -> bool {
        self.lines >= SMALL_CHANGE_LINES
    }
}

/// Line ranges of `new` that differ from `old`; None for `old` means every line is new.
pub fn changed_ranges(old: Option<&[u8]>, new: &[u8]) -> (Vec<(u32, u32)>, u32) {
    use gix_imara_diff::{Algorithm, Diff, InternedInput, sources::byte_lines};
    let Some(old) = old else {
        let n = byte_lines(new).count() as u32;
        return (if n > 0 { vec![(1, n)] } else { vec![] }, n);
    };
    let input = InternedInput::new(byte_lines(old), byte_lines(new));
    let diff = Diff::compute(Algorithm::Histogram, &input);
    let mut out = Vec::new();
    let mut lines = 0;
    for h in diff.hunks() {
        let (s, e) = (h.after.start, h.after.end);
        lines += e - s;
        out.push((s + 1, e));
    }
    (out, lines)
}

/// Lines of `paths` changed from the merge base of `base` to the worktree; renamed files diff against their old path.
pub fn changed_lines(
    git: &Git,
    root: &Path,
    base: &str,
    paths: &HashSet<String>,
) -> anyhow::Result<ChangedLines> {
    let head = git.head()?;
    let tip = git.resolve(base)?;
    let mb = git
        .merge_base(tip, head)
        .ok_or_else(|| anyhow::anyhow!("{base}: no merge base with HEAD"))?;
    let back: HashMap<String, String> = git
        .renames(mb, head)?
        .into_iter()
        .map(|(o, n)| (n, o))
        .collect();
    let mut out = ChangedLines::default();
    for p in paths {
        let full = root.join(p);
        let new = match std::fs::read_link(&full) {
            Ok(target) => Ok(target.to_string_lossy().into_owned().into_bytes()),
            Err(_) => std::fs::read(&full),
        };
        let Ok(new) = new else {
            continue;
        };
        let old = git.blob(mb, back.get(p).unwrap_or(p))?;
        let (ranges, n) = changed_ranges(old.as_deref(), &new);
        out.lines += n;
        out.files.insert(p.clone(), ranges);
    }
    Ok(out)
}

/// Source spans a finding covers: its function, its clone spans, or its whole file.
pub fn finding_spans<'a>(f: &'a Finding, report: &'a Report) -> Vec<(&'a str, u32, u32)> {
    let whole = vec![(f.path.as_str(), 1, u32::MAX)];
    match f.rule.as_str() {
        "size/file-nloc" | "history/hotspot" => whole,
        "duplication/clone" => {
            let end = report
                .dup
                .iter()
                .flat_map(|d| &d.pairs)
                .flat_map(|p| [&p.a, &p.b])
                .find(|s| s.path == f.path && s.start_line == f.line)
                .map_or(f.line, |s| s.end_line);
            let mut v = vec![(f.path.as_str(), f.line, end)];
            v.extend(
                f.related
                    .iter()
                    .map(|r| (r.path.as_str(), r.start_line, r.end_line)),
            );
            v
        }
        _ => {
            let func = report
                .files
                .iter()
                .find(|x| x.path == f.path)
                .and_then(|file| file.function_of(f));
            match func {
                Some(func) => vec![(f.path.as_str(), func.start_line, func.end_line)],
                None if f.symbol.is_none() => whole,
                None => vec![(f.path.as_str(), f.line, f.line)],
            }
        }
    }
}

/// Paths of the top hotspots, chosen as the hotspot rule chooses them.
pub fn hotspot_paths(
    root: &Path,
    files: &[FileMetrics],
    t: &Thresholds,
    prefix: &str,
    cache_dir: Option<&Path>,
) -> anyhow::Result<HashSet<String>> {
    let opts = history::HistoryOpts {
        prefix: prefix.to_string(),
        ..Default::default()
    };
    let hist = history::mine_cached(root, "HEAD", &opts, cache_dir)?;
    let hs = history::hotspots(&hist, files);
    Ok(rules::top_hotspots(&hs, &t.hotspot)
        .map(|h| h.path.clone())
        .collect())
}

#[derive(Debug, Clone, Serialize)]
pub struct Change {
    pub index: usize,
    pub state: &'static str,
    pub rule: String,
    pub path: String,
    pub line: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<f64>,
    pub to: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub carried: Option<How>,
    pub blocking: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<&'static str>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Verdict {
    pub new: usize,
    pub unchanged: usize,
    pub worse: usize,
    pub better: usize,
    pub carried: usize,
    pub fixed: usize,
    pub removed: usize,
    pub failing: usize,
    pub non_blocking: usize,
    pub declined: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy_from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changed_lines: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub small_change: Option<bool>,
    pub changes: Vec<Change>,
    pub resolved: Vec<Resolved>,
}

pub struct Judge<'a> {
    pub cmp: &'a Comparison,
    pub report: &'a Report,
    pub stored: Option<&'a Baseline>,
    pub min: Severity,
    pub no_decline: bool,
    pub hotspots: Option<&'a HashSet<String>>,
    pub lines: Option<&'a ChangedLines>,
}

const EPS: f64 = 1e-9;

/// True when the no-decline gate needs hotspots: some worse finding is below `min`.
pub fn needs_hotspots(cmp: &Comparison, findings: &[Finding], min: Severity) -> bool {
    (0..findings.len()).any(|i| {
        findings[i].severity < min && cmp.delta(i, findings).is_some_and(|(a, b)| b > a + EPS)
    })
}

/// Pick failing findings: new ones at or above `min` (on changed lines if set), plus worsened ones with no-decline.
pub fn verdict(j: &Judge) -> Verdict {
    let findings = &j.report.findings;
    let mut v = Verdict {
        changed_lines: j.lines.map(|l| l.lines),
        small_change: j.lines.map(|l| !l.ratio_conditions_apply()),
        ..Default::default()
    };
    for (i, f) in findings.iter().enumerate() {
        let m = j.cmp.matched.get(i).and_then(Option::as_ref);
        let base = |state, from, blocking, note| Change {
            index: i,
            state,
            rule: f.rule.clone(),
            path: f.path.clone(),
            line: f.line,
            symbol: f.symbol.clone(),
            from,
            to: f.value,
            carried: m.map(|m| m.how).filter(|h| *h != How::Exact),
            blocking,
            note,
        };
        let Some(Matched { how, value, .. }) = m else {
            v.new += 1;
            let note = if j.stored.is_some_and(|b| !b.knows_rule(&f.rule)) {
                Some("new rule, not in baseline")
            } else if j.lines.is_some_and(|l| {
                !finding_spans(f, j.report)
                    .iter()
                    .any(|&(p, s, e)| l.touches(p, s, e))
            }) {
                Some("outside changed lines")
            } else {
                None
            };
            let blocking = note.is_none() && f.severity >= j.min;
            if note.is_some() {
                v.non_blocking += 1;
            }
            v.failing += usize::from(blocking);
            v.changes.push(base("new", None, blocking, note));
            continue;
        };
        v.unchanged += 1;
        if *how != How::Exact {
            v.carried += 1;
        }
        let Some(old) = *value else {
            if *how != How::Exact {
                v.changes.push(base("unchanged", None, false, None));
            }
            continue;
        };
        if f.value > old + EPS {
            v.worse += 1;
            let hot = j.hotspots.is_some_and(|h| h.contains(&f.path));
            let blocking = j.no_decline && (f.severity >= j.min || hot);
            v.declined += usize::from(blocking);
            v.failing += usize::from(blocking);
            let note = (j.no_decline && !blocking).then_some("below fail level, not a hotspot");
            v.changes.push(base("worse", Some(old), blocking, note));
        } else if f.value + EPS < old {
            v.better += 1;
            v.changes.push(base("better", Some(old), false, None));
        } else if *how != How::Exact {
            v.changes.push(base("unchanged", Some(old), false, None));
        }
    }
    v
}

/// Add resolved entries to a verdict.
pub fn add_resolved(v: &mut Verdict, resolved: Vec<Resolved>) {
    v.fixed = resolved.iter().filter(|r| r.state == Fate::Fixed).count();
    v.removed = resolved.len() - v.fixed;
    v.resolved = resolved;
}

/// Human lines for a verdict, at most `top` details.
pub fn describe(v: &Verdict, top: usize) -> String {
    use std::fmt::Write as _;
    let mut o = String::new();
    let mut parts = Vec::new();
    for (n, what) in [
        (v.worse, "worse"),
        (v.better, "better"),
        (v.carried, "carried"),
        (v.fixed, "fixed"),
        (v.removed, "removed"),
        (v.non_blocking, "new not blocking"),
        (v.declined, "declined"),
    ] {
        if n > 0 {
            parts.push(format!("{n} {what}"));
        }
    }
    if parts.is_empty() {
        return o;
    }
    let _ = writeln!(o, "trackit: check: {}", parts.join(", "));
    let shown = v
        .changes
        .iter()
        .filter(|c| c.state != "new" || !c.blocking)
        .take(top);
    for c in shown {
        let what = c
            .symbol
            .as_deref()
            .map_or_else(String::new, |s| format!(" `{s}`"));
        let delta = c
            .from
            .map_or_else(String::new, |a| format!(" {a} -> {}", c.to));
        let mut tail = String::new();
        match c.carried {
            Some(How::Renamed) => tail.push_str(" (file renamed)"),
            Some(How::Moved) => tail.push_str(" (code moved)"),
            _ => {}
        }
        if let Some(n) = c.note {
            let _ = write!(tail, " ({n})");
        }
        if c.blocking {
            tail.push_str(" FAIL");
        }
        let _ = writeln!(
            o,
            "  {:<9} {} {}:{}{what}{delta}{tail}",
            c.state, c.rule, c.path, c.line
        );
    }
    for r in v.resolved.iter().take(top) {
        let what = r
            .symbol
            .as_deref()
            .map_or_else(String::new, |s| format!(" `{s}`"));
        let state = match r.state {
            Fate::Fixed => "fixed",
            Fate::Removed => "removed",
        };
        let _ = writeln!(o, "  {state:<9} {} {}{what} ({})", r.rule, r.path, r.reason);
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::tests::{file, finding, func, span};

    #[test]
    fn gate_config_reads_only_its_table() {
        let g = GateConfig::from_toml("[ccn]\nwarn = 3\n[gate]\nno_decline = true\n").unwrap();
        assert!(g.no_decline && !g.changed_lines);
        assert_eq!(GateConfig::from_toml("").unwrap(), GateConfig::default());
        assert!(GateConfig::from_toml("[gate]\nno_decline = 3\n").is_err());
    }

    #[test]
    fn changed_ranges_hunks() {
        let old = b"a\nb\nc\nd\n";
        let (r, n) = changed_ranges(Some(old), b"a\nB\nc\nd\ne\n");
        assert_eq!(r, [(2, 2), (5, 5)]);
        assert_eq!(n, 2);
        let (r, n) = changed_ranges(Some(old), b"a\nd\n");
        assert_eq!((r, n), (vec![(2, 1)], 0));
        let (r, n) = changed_ranges(None, b"x\ny\n");
        assert_eq!((r, n), (vec![(1, 2)], 2));
        let cl = ChangedLines {
            files: [("f".to_string(), vec![(2, 1)])].into(),
            lines: 0,
        };
        assert!(cl.touches("f", 1, 3), "deletion inside a span touches it");
        assert!(
            !cl.touches("f", 2, 3),
            "deletion just before a span does not"
        );
        assert!(!cl.touches("g", 1, 3));
        assert!(!cl.ratio_conditions_apply());
    }

    #[test]
    fn content_key_ignores_whitespace_and_signature() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("bench/out/gate-sig-test");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("a.py"),
            "def f(x):\n    if x:\n        return 1\n",
        )
        .unwrap();
        std::fs::write(
            root.join("b.py"),
            "\n\ndef g(y):\n  if x:\n      return 1\n",
        )
        .unwrap();
        let mut r = Report {
            files: vec![
                file("a.py", vec![func("f", 1, 20)]),
                file("b.py", vec![func("g", 3, 20)]),
            ],
            ..Default::default()
        };
        r.files[0].functions[0].end_line = 3;
        r.files[1].functions[0].end_line = 5;
        r.findings = vec![
            finding("complexity/ccn", "a.py", Some("f"), 1, 20.0),
            finding("complexity/ccn", "b.py", Some("g"), 3, 20.0),
            finding("size/file-nloc", "a.py", None, 1, 3.0),
        ];
        let s = signatures(&root, &r, &[0, 1, 2]);
        assert!(s[0].is_some());
        assert_eq!(s[0], s[1]);
        assert!(s[2].is_some() && s[2] != s[0]);
        for f in ["a.py", "b.py"] {
            std::fs::remove_file(root.join(f)).unwrap();
        }
        std::fs::remove_dir(&root).unwrap();
    }

    fn judged(
        stored: &Baseline,
        r: &Report,
        no_decline: bool,
        hot: Option<&HashSet<String>>,
    ) -> Verdict {
        let cmp = stored.compare(&r.findings);
        verdict(&Judge {
            cmp: &cmp,
            report: r,
            stored: Some(stored),
            min: Severity::Error,
            no_decline,
            hotspots: hot,
            lines: None,
        })
    }

    #[test]
    fn verdict_worse_better_and_no_decline() {
        let mut r = Report {
            findings: vec![
                finding("complexity/ccn", "a.py", Some("f"), 1, 16.0),
                finding("complexity/ccn", "a.py", Some("g"), 9, 30.0),
            ],
            ..Default::default()
        };
        let stored = Baseline::from_findings(&r.findings);
        r.findings[0].value = 17.0;
        r.findings[1].value = 28.0;
        let v = judged(&stored, &r, false, None);
        assert_eq!(
            (v.new, v.unchanged, v.worse, v.better, v.failing),
            (0, 2, 1, 1, 0)
        );
        let w = v.changes.iter().find(|c| c.state == "worse").unwrap();
        assert_eq!((w.from, w.to), (Some(16.0), 17.0));
        let cmp = stored.compare(&r.findings);
        assert!(needs_hotspots(&cmp, &r.findings, Severity::Error));
        assert_eq!(
            judged(&stored, &r, true, None).failing,
            0,
            "warning below fail level"
        );
        let hot: HashSet<String> = ["a.py".to_string()].into();
        let v = judged(&stored, &r, true, Some(&hot));
        assert_eq!(
            (v.failing, v.declined),
            (1, 1),
            "any decline in a hotspot fails"
        );
        let mut stored = stored.clone();
        for e in &mut stored.entries {
            e.severity = Severity::Error;
        }
        r.findings[0].severity = Severity::Error;
        let v = judged(&stored, &r, true, None);
        assert_eq!((v.new, v.declined, v.failing), (0, 1, 1));
    }

    #[test]
    fn verdict_new_rule_grace_and_changed_lines() {
        let mut r = Report {
            files: vec![file("a.py", vec![func("f", 10, 30)])],
            ..Default::default()
        };
        let mut f = finding("smell/new", "a.py", Some("f"), 10, 1.0);
        f.severity = Severity::Error;
        r.findings = vec![f];
        let stored = Baseline::from_findings(&[]);
        let v = judged(&stored, &r, false, None);
        assert_eq!((v.new, v.failing, v.non_blocking), (1, 0, 1));
        r.findings[0].rule = "complexity/ccn".into();
        assert_eq!(
            judged(&stored, &r, false, None).failing,
            1,
            "legacy rule set knows ccn"
        );
        let cmp = stored.compare(&r.findings);
        let mut lines = ChangedLines {
            files: [("a.py".to_string(), vec![(30, 31)])].into(),
            lines: 2,
        };
        let judge = |lines: &ChangedLines| {
            verdict(&Judge {
                cmp: &cmp,
                report: &r,
                stored: None,
                min: Severity::Error,
                no_decline: false,
                hotspots: None,
                lines: Some(lines),
            })
        };
        let v = judge(&lines);
        assert_eq!((v.failing, v.non_blocking), (0, 1));
        assert_eq!(v.changes[0].note, Some("outside changed lines"));
        assert_eq!(v.small_change, Some(true));
        lines.files.insert("a.py".into(), vec![(20, 20)]);
        assert_eq!(judge(&lines).failing, 1, "function spans lines 10-20");
    }

    #[test]
    fn classify_fixed_vs_removed() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("bench/out/gate-classify-test");
        std::fs::create_dir_all(&root).unwrap();
        let t = Thresholds::default();
        let findings = vec![
            finding("complexity/ccn", "a.py", Some("f"), 1, 20.0),
            finding("complexity/ccn", "a.py", Some("gone"), 30, 20.0),
            finding("complexity/ccn", "deleted.py", Some("h"), 1, 20.0),
            finding("size/file-nloc", "a.py", None, 1, 1200.0),
        ];
        let mut stored = Baseline::from_findings(&findings);
        stored.config = Some(config_json(&t, 50));
        stored.config_hash = Some(config_hash(&t, 50));
        let mut r = Report {
            files: vec![file("a.py", vec![func("f", 1, 3)])],
            ..Default::default()
        };
        let res = |r: &Report, t: &Thresholds| {
            classify(&stored.entries, &stored, r, &root, t, 50, &HashMap::new())
                .into_iter()
                .map(|x| (x.path, x.symbol, x.state, x.reason))
                .collect::<Vec<_>>()
        };
        let got = res(&r, &t);
        let by = |sym: Option<&str>, path: &str| {
            got.iter()
                .find(|x| x.1.as_deref() == sym && x.0 == path)
                .map(|x| (x.2, x.3))
                .unwrap()
        };
        assert_eq!(by(Some("f"), "a.py"), (Fate::Fixed, "below threshold"));
        assert_eq!(
            by(Some("gone"), "a.py"),
            (Fate::Removed, "function deleted")
        );
        assert_eq!(by(Some("h"), "deleted.py"), (Fate::Removed, "file deleted"));
        assert_eq!(by(None, "a.py"), (Fate::Fixed, "below threshold"));
        r.files[0].functions[0].ccn = 20;
        let mut raised = t.clone();
        raised.ccn.warn = Some(40);
        raised.ccn.error = Some(50);
        let got = res(&r, &raised);
        let f = got.iter().find(|x| x.1.as_deref() == Some("f")).unwrap();
        assert_eq!((f.2, f.3), (Fate::Removed, "config changed"));
        let mut changed = stored.clone();
        changed.rules = Some([("complexity/ccn".to_string(), 9)].into());
        let got = classify(
            &changed.entries[..1],
            &changed,
            &r,
            &root,
            &t,
            50,
            &HashMap::new(),
        );
        assert_eq!(
            (got[0].state, got[0].reason),
            (Fate::Removed, "rule changed")
        );
        std::fs::remove_dir(&root).unwrap();
    }

    #[test]
    fn finding_spans_cover_function_clone_and_file() {
        let mut r = Report {
            files: vec![file("a.py", vec![func("f", 5, 20)])],
            ..Default::default()
        };
        let f = finding("complexity/ccn", "a.py", Some("f"), 5, 20.0);
        assert_eq!(finding_spans(&f, &r), [("a.py", 5, 15)]);
        let f = finding("size/file-nloc", "a.py", None, 1, 2000.0);
        assert_eq!(finding_spans(&f, &r), [("a.py", 1, u32::MAX)]);
        let mut c = finding("duplication/clone", "a.py", None, 3, 120.0);
        c.related = vec![span("b.py", 40, 60)];
        r.dup = Some(DupReport {
            pairs: vec![ClonePair {
                a: span("a.py", 3, 25),
                b: span("b.py", 40, 60),
                tokens: 120,
            }],
            ..Default::default()
        });
        assert_eq!(finding_spans(&c, &r), [("a.py", 3, 25), ("b.py", 40, 60)]);
    }

    /// Check renames and changed lines of TRACKIT_GATE_REPO against `git diff -M50% --histogram` from TRACKIT_GATE_BASE.
    #[test]
    #[ignore]
    fn agrees_with_git() {
        let (Ok(repo), Ok(base)) = (
            std::env::var("TRACKIT_GATE_REPO"),
            std::env::var("TRACKIT_GATE_BASE"),
        ) else {
            return;
        };
        let root = Path::new(&repo);
        let git = |args: &[&str]| {
            let o = Command::new("git")
                .arg("-C")
                .arg(root)
                .args(args)
                .output()
                .unwrap();
            String::from_utf8(o.stdout).unwrap()
        };
        let g = Git::open(root).unwrap();
        let (b, head) = (g.resolve(&base).unwrap(), g.head().unwrap());
        let ours = g.renames(b, head).unwrap();
        let theirs: HashMap<String, String> = git(&[
            "diff",
            "-M50%",
            "--diff-filter=R",
            "--name-status",
            &b.to_string(),
            "HEAD",
        ])
        .lines()
        .filter_map(|l| {
            let mut p = l.split('\t').skip(1);
            Some((p.next()?.to_string(), p.next()?.to_string()))
        })
        .collect();
        let same = ours
            .iter()
            .filter(|(k, v)| theirs.get(*k) == Some(v))
            .count();
        println!(
            "renames: ours {} git {} agree {same}",
            ours.len(),
            theirs.len()
        );
        let paths: HashSet<String> = git(&["diff", "--name-only", "--no-renames", &b.to_string()])
            .lines()
            .map(str::to_string)
            .collect();
        let cl = changed_lines(&g, root, &b.to_string(), &paths).unwrap();
        let mut agree = 0;
        let mut total = 0;
        for line in git(&["diff", "--histogram", "-M50%", "--numstat", &b.to_string()]).lines() {
            let f: Vec<&str> = line.split('\t').collect();
            let (Ok(added), Some(path)) = (f[0].parse::<u32>(), f.last()) else {
                continue;
            };
            let path = match path.split_once(" => ") {
                Some(_) if path.contains('{') => continue,
                Some((_, new)) => new,
                None => path,
            };
            let ours: u32 = cl.files.get(path).map_or(0, |v| {
                v.iter().map(|&(a, b)| (b + 1).saturating_sub(a)).sum()
            });
            total += 1;
            agree += usize::from(ours == added);
            if ours != added {
                println!("  {path}: ours {ours} git {added}");
            }
        }
        println!(
            "changed lines: {agree}/{total} files agree, total ours {}",
            cl.lines
        );
    }
}
