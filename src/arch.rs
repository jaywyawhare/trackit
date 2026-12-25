pub mod extract;
pub mod graph;
pub mod resolve;

use crate::model::{CloneSpan, FileMetrics, Finding, HistoryReport, Lang, Severity};
use crate::rules::{RuleMeta, fingerprint};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

pub const RULE_CYCLE: &str = "architecture/cycle";
pub const RULE_FORBIDDEN: &str = "architecture/forbidden-dependency";
pub const RULE_WIDE_DIR: &str = "architecture/wide-directory";

pub const RULES: &[RuleMeta] = &[
    RuleMeta {
        id: RULE_CYCLE,
        name: "ImportCycle",
        description: "Modules import each other in a cycle.",
    },
    RuleMeta {
        id: RULE_FORBIDDEN,
        name: "ForbiddenDependency",
        description: "Import breaks a layer or forbidden-dependency rule in trackit.toml.",
    },
    RuleMeta {
        id: RULE_WIDE_DIR,
        name: "WideDirectory",
        description: "Directory holds too many source files and subdirectories.",
    },
];

/// Directory part of a `/`-separated path, empty at the top level.
fn parent(p: &str) -> &str {
    p.rsplit_once('/').map_or("", |(d, _)| d)
}

/// `dir` and each directory above it, ending at the empty repo root.
fn ancestors(dir: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(dir), |d| (!d.is_empty()).then(|| parent(d)))
}

/// Whether `path` is `dir` or lies under it.
fn within(path: &str, dir: &str) -> bool {
    path.strip_prefix(dir)
        .is_some_and(|r| r.is_empty() || r.starts_with('/'))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EdgeKind {
    Mod,
    Type,
    Deferred,
    Runtime,
}

impl EdgeKind {
    pub fn of(flags: u8) -> EdgeKind {
        use extract::*;
        if flags & RUST_MOD != 0 {
            EdgeKind::Mod
        } else if flags & (TYPE_ONLY | TYPE_CHECKING) != 0 {
            EdgeKind::Type
        } else if flags & (LAZY | DYNAMIC) != 0 {
            EdgeKind::Deferred
        } else {
            EdgeKind::Runtime
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            EdgeKind::Mod => "mod",
            EdgeKind::Type => "type",
            EdgeKind::Deferred => "deferred",
            EdgeKind::Runtime => "runtime",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Include {
    Include,
    Exclude,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Globs {
    One(String),
    Many(Vec<String>),
}

impl Globs {
    fn list(&self) -> &[String] {
        match self {
            Globs::One(s) => std::slice::from_ref(s),
            Globs::Many(v) => v,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Layer {
    pub name: String,
    pub paths: Globs,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Forbid {
    pub from: Globs,
    pub to: Globs,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ArchConfig {
    pub enabled: bool,
    pub type_only: Include,
    pub deferred: Include,
    pub rust_mod: Include,
    pub exclude: Vec<String>,
    pub cycle_severity: Severity,
    pub forbidden_severity: Severity,
    pub layers: Vec<Layer>,
    pub forbid: Vec<Forbid>,
    pub wide_directory: u32,
    pub wide_directory_severity: Severity,
    pub max_cycles: u32,
}

impl Default for ArchConfig {
    fn default() -> Self {
        ArchConfig {
            enabled: true,
            type_only: Include::Exclude,
            deferred: Include::Exclude,
            rust_mod: Include::Exclude,
            exclude: Vec::new(),
            cycle_severity: Severity::Warning,
            forbidden_severity: Severity::Error,
            layers: Vec::new(),
            forbid: Vec::new(),
            wide_directory: 15,
            wide_directory_severity: Severity::Warning,
            max_cycles: 20_000,
        }
    }
}

impl ArchConfig {
    /// The `[architecture]` table of `root/trackit.toml`, or defaults.
    pub fn load(root: &Path) -> anyhow::Result<Self> {
        let p = root.join("trackit.toml");
        match std::fs::read_to_string(&p) {
            Ok(s) => Self::from_toml(&s).map_err(|e| anyhow::anyhow!("{}: {e}", p.display())),
            Err(_) => Ok(Self::default()),
        }
    }

    pub fn from_toml(s: &str) -> anyhow::Result<Self> {
        #[derive(Deserialize)]
        struct File {
            #[serde(default)]
            architecture: Option<ArchConfig>,
        }
        let f: File = toml::from_str(s)?;
        Ok(f.architecture.unwrap_or_default())
    }

    /// Whether an edge kind counts for cycles, cyclicity and instability.
    pub fn counts(&self, k: EdgeKind) -> bool {
        match k {
            EdgeKind::Runtime => true,
            EdgeKind::Deferred => self.deferred == Include::Include,
            EdgeKind::Type => self.type_only == Include::Include,
            EdgeKind::Mod => self.rust_mod == Include::Include,
        }
    }

    fn counted_kinds(&self) -> Vec<String> {
        [
            EdgeKind::Runtime,
            EdgeKind::Deferred,
            EdgeKind::Type,
            EdgeKind::Mod,
        ]
        .into_iter()
        .filter(|k| self.counts(*k))
        .map(|k| k.as_str().to_string())
        .collect()
    }
}

pub struct Matcher {
    set: globset::GlobSet,
    prefixes: Vec<String>,
}

impl Matcher {
    pub fn new(pats: &[String]) -> anyhow::Result<Matcher> {
        let mut b = globset::GlobSetBuilder::new();
        let mut prefixes = Vec::new();
        for p in pats {
            let p = p.trim_start_matches("./");
            if p.contains(['*', '?', '[', '{']) {
                b.add(
                    globset::GlobBuilder::new(p)
                        .literal_separator(true)
                        .build()?,
                );
            } else {
                prefixes.push(p.trim_end_matches('/').to_string());
            }
        }
        Ok(Matcher {
            set: b.build()?,
            prefixes,
        })
    }

    pub fn is_match(&self, path: &str) -> bool {
        self.prefixes.iter().any(|p| within(path, p)) || self.set.is_match(path)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Edge {
    pub from: u32,
    pub to: u32,
    pub line: u32,
    pub count: u32,
    pub kind: EdgeKind,
    pub reexport: bool,
    pub bare: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtRef {
    pub from: u32,
    pub module: String,
    pub line: u32,
    pub kind: EdgeKind,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Graph {
    pub modules: Vec<String>,
    pub langs: Vec<Lang>,
    pub edges: Vec<Edge>,
    pub external: Vec<ExtRef>,
    pub unresolved: Vec<ExtRef>,
    #[serde(skip)]
    pub config_files: Vec<String>,
}

impl Graph {
    /// Adjacency over the edges `cfg` counts, deduplicated and sorted.
    pub fn adjacency(&self, cfg: &ArchConfig) -> Vec<Vec<u32>> {
        self.adjacency_with(|k| cfg.counts(k))
    }

    pub fn adjacency_with(&self, keep: impl Fn(EdgeKind) -> bool) -> Vec<Vec<u32>> {
        let mut adj = vec![Vec::new(); self.modules.len()];
        for e in &self.edges {
            if e.from != e.to && keep(e.kind) {
                adj[e.from as usize].push(e.to);
            }
        }
        for a in &mut adj {
            a.sort_unstable();
            a.dedup();
        }
        adj
    }

    /// Module index by path.
    fn index(&self) -> HashMap<&str, u32> {
        self.modules
            .iter()
            .enumerate()
            .map(|(i, p)| (p.as_str(), i as u32))
            .collect()
    }

    /// Earliest import line of each edge `cfg` counts.
    fn first_lines(&self, cfg: &ArchConfig) -> HashMap<(u32, u32), u32> {
        let mut lines = HashMap::new();
        for e in self.edges.iter().filter(|e| cfg.counts(e.kind)) {
            let v = lines.entry((e.from, e.to)).or_insert(e.line);
            *v = (*v).min(e.line);
        }
        lines
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CutEdge {
    pub from: String,
    pub to: String,
    pub line: u32,
    pub cycles_broken: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub churn: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CycleGroup {
    pub size: u32,
    pub modules: Vec<String>,
    pub edges: u32,
    pub cycles: u32,
    pub complete: bool,
    pub cut: Vec<CutEdge>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModularityViolation {
    pub a: String,
    pub b: String,
    pub shared: u32,
    pub degree: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ArchSummary {
    pub modules: u32,
    pub edges: u32,
    pub edges_by_kind: BTreeMap<String, u32>,
    pub counted_kinds: Vec<String>,
    pub external_imports: u32,
    pub unresolved_imports: u32,
    pub relative_cyclicity: f64,
    pub cyclic_modules: u32,
    pub cycle_groups: Vec<CycleGroup>,
    pub cycle_groups_all_edges: u32,
    pub relative_cyclicity_all_edges: f64,
    pub mean_instability: f64,
    pub forbidden_dependencies: u32,
    pub wide_directories: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modularity_violations: Vec<ModularityViolation>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModuleInfo {
    pub path: String,
    pub lang: Lang,
    pub ca: u32,
    pub ce: u32,
    pub instability: Option<f64>,
    pub external: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cycle_group: Option<u32>,
}

pub struct Analysis {
    pub graph: Graph,
    pub summary: ArchSummary,
    pub findings: Vec<Finding>,
    pub groups: Vec<Vec<u32>>,
}

/// Commits per path from a history report.
pub fn churn_of(h: &HistoryReport) -> HashMap<String, u32> {
    h.files
        .iter()
        .map(|f| (f.path.clone(), f.commits))
        .collect()
}

/// Build the graph for scanned `files` and evaluate rules.
pub fn analyze(
    root: &Path,
    files: &[FileMetrics],
    cfg: &ArchConfig,
    history: Option<&HistoryReport>,
) -> anyhow::Result<Analysis> {
    let exclude = Matcher::new(&cfg.exclude)?;
    let kept: Vec<&FileMetrics> = files
        .iter()
        .filter(|f| !exclude.is_match(&f.path))
        .collect();
    let graph = resolve::build(root, &kept);
    let churn = history.map(churn_of);
    let rules = rule_findings(&graph, cfg)?;
    let ix = graph.index();
    let violating: HashSet<(u32, u32)> = rules
        .iter()
        .filter_map(|f| Some((*ix.get(f.path.as_str())?, *ix.get(f.symbol.as_deref()?)?)))
        .collect();
    let (summary, groups) = summarize(&graph, cfg, churn.as_ref(), history, &violating);
    let mut findings = cycle_findings(&graph, &summary, &groups, cfg);
    findings.extend(rules);
    findings.extend(wide_dirs(&kept, cfg));
    let mut summary = summary;
    summary.forbidden_dependencies =
        findings.iter().filter(|f| f.rule == RULE_FORBIDDEN).count() as u32;
    summary.wide_directories = findings.iter().filter(|f| f.rule == RULE_WIDE_DIR).count() as u32;
    Ok(Analysis {
        graph,
        summary,
        findings,
        groups,
    })
}

const PROBED: &[(&str, u8)] = &[
    ("tsconfig.json", 1),
    ("jsconfig.json", 1),
    ("package.json", 1),
    ("Cargo.toml", 2),
];

fn stamp(p: &Path) -> (u64, u64) {
    match std::fs::metadata(p) {
        Ok(m) => (
            m.len(),
            m.modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos() as u64),
        ),
        Err(_) => (u64::MAX, 0),
    }
}

/// Memo key over code version, config, file contents and the stamps of config files the resolver may read.
fn memo_key(
    root: &Path,
    files: &[FileMetrics],
    cfg: &ArchConfig,
    history: Option<&HistoryReport>,
) -> u64 {
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    h.update(b"arch1");
    if let Some(hist) = history {
        h.update(b"history");
        for f in &hist.files {
            h.update(f.path.as_bytes());
            h.update(&f.commits.to_le_bytes());
        }
        for c in &hist.coupling {
            h.update(c.a.as_bytes());
            h.update(&[0]);
            h.update(c.b.as_bytes());
            h.update(&c.shared.to_le_bytes());
            h.update(&c.degree.to_bits().to_le_bytes());
        }
    }
    h.update(env!("CARGO_PKG_VERSION").as_bytes());
    for src in [
        &include_bytes!("arch.rs")[..],
        include_bytes!("arch/resolve.rs"),
        include_bytes!("arch/graph.rs"),
        include_bytes!("arch/extract.rs"),
        include_bytes!("rules.rs"),
    ] {
        h.update(&xxhash_rust::xxh3::xxh3_64(src).to_le_bytes());
    }
    h.update(&serde_json::to_vec(cfg).unwrap_or_default());
    let mut dirs: BTreeMap<&str, u8> = BTreeMap::new();
    for f in files {
        h.update(f.path.as_bytes());
        h.update(&[0, f.lang as u8]);
        h.update(&f.content_hash.to_le_bytes());
        let bit = match f.lang {
            Lang::Python => continue,
            Lang::Rust => 2u8,
            l if crate::langs::spec(l).is_some() => continue,
            _ => 1u8,
        };
        for d in ancestors(parent(&f.path)) {
            let e = dirs.entry(d).or_insert(0);
            if *e & bit != 0 {
                break;
            }
            *e |= bit;
        }
    }
    for (d, bits) in dirs {
        let base = root.join(d);
        for &(n, bit) in PROBED {
            if bits & bit == 0 {
                continue;
            }
            let (a, b) = stamp(&base.join(n));
            h.update(d.as_bytes());
            h.update(&a.to_le_bytes());
            h.update(&b.to_le_bytes());
        }
    }
    h.digest()
}

#[derive(Serialize, Deserialize)]
struct Memo {
    summary: ArchSummary,
    findings: Vec<Finding>,
    extra: Vec<(String, (u64, u64))>,
}

/// `analyze` memoized in `cache` by `memo_key`.
pub fn analyze_cached(
    root: &Path,
    files: &[FileMetrics],
    cfg: &ArchConfig,
    history: Option<&HistoryReport>,
    cache: &crate::cache::Cache,
) -> anyhow::Result<(ArchSummary, Vec<Finding>)> {
    if !cache.is_persistent() {
        let a = analyze(root, files, cfg, history)?;
        return Ok((a.summary, a.findings));
    }
    let key = memo_key(root, files, cfg, history);
    if let Some(bytes) = cache.get_memo::<Vec<u8>>(key)
        && let Ok(m) = serde_json::from_slice::<Memo>(&bytes)
        && m.extra.iter().all(|(p, s)| stamp(&root.join(p)) == *s)
    {
        return Ok((m.summary, m.findings));
    }
    let a = analyze(root, files, cfg, history)?;
    let m = Memo {
        extra: a
            .graph
            .config_files
            .iter()
            .map(|p| (p.clone(), stamp(&root.join(p))))
            .collect(),
        summary: a.summary,
        findings: a.findings,
    };
    if let Ok(bytes) = serde_json::to_vec(&m) {
        cache.put_memo(key, &bytes);
    }
    Ok((m.summary, m.findings))
}

/// Relative cyclicity in percent: sqrt(sum of squared cycle group sizes) / modules.
pub fn relative_cyclicity(groups: &[Vec<u32>], modules: usize) -> f64 {
    if modules == 0 {
        return 0.0;
    }
    let s: f64 = groups.iter().map(|g| (g.len() as f64).powi(2)).sum();
    100.0 * s.sqrt() / modules as f64
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

/// Share of a module's coupling that is outgoing, None when it has none.
fn instability(ca: u32, ce: u32) -> Option<f64> {
    (ca + ce > 0).then(|| ce as f64 / (ca + ce) as f64)
}

fn summarize(
    g: &Graph,
    cfg: &ArchConfig,
    churn: Option<&HashMap<String, u32>>,
    history: Option<&HistoryReport>,
    violating: &HashSet<(u32, u32)>,
) -> (ArchSummary, Vec<Vec<u32>>) {
    let n = g.modules.len();
    let adj = g.adjacency(cfg);
    let groups = graph::cycle_groups(&adj);
    let all = graph::cycle_groups(&g.adjacency_with(|k| k != EdgeKind::Mod));
    let mut by_kind = BTreeMap::new();
    for e in &g.edges {
        *by_kind.entry(e.kind.as_str().to_string()).or_insert(0) += 1;
    }
    let first_line = g.first_lines(cfg);
    let weight: HashMap<(u32, u32), u32> =
        g.edges
            .iter()
            .filter(|e| cfg.counts(e.kind))
            .fold(HashMap::new(), |mut m, e| {
                *m.entry((e.from, e.to)).or_insert(0) += e.count;
                m
            });
    let cycle_groups = groups
        .iter()
        .map(|members| {
            let c = graph::cut_group(&adj, members, cfg.max_cycles as usize, |u, v| {
                let w = if violating.contains(&(u, v)) {
                    0
                } else {
                    weight.get(&(u, v)).copied().unwrap_or(1)
                };
                let ch = churn
                    .and_then(|m| m.get(&g.modules[u as usize]))
                    .copied()
                    .unwrap_or(0);
                (w, ch)
            });
            let set: HashSet<u32> = members.iter().copied().collect();
            let inner = members
                .iter()
                .map(|&u| adj[u as usize].iter().filter(|v| set.contains(v)).count())
                .sum::<usize>();
            CycleGroup {
                size: members.len() as u32,
                modules: members
                    .iter()
                    .map(|&m| g.modules[m as usize].clone())
                    .collect(),
                edges: inner as u32,
                cycles: c.cycles as u32,
                complete: c.complete,
                cut: c
                    .cut
                    .iter()
                    .map(|&(u, v, broken)| CutEdge {
                        from: g.modules[u as usize].clone(),
                        to: g.modules[v as usize].clone(),
                        line: first_line.get(&(u, v)).copied().unwrap_or(0),
                        cycles_broken: broken as u32,
                        churn: churn.map(|m| m.get(&g.modules[u as usize]).copied().unwrap_or(0)),
                    })
                    .collect(),
            }
        })
        .collect();
    let (ca, ce) = coupling(&adj);
    let inst: Vec<f64> = (0..n).filter_map(|i| instability(ca[i], ce[i])).collect();
    let mean_instability = if inst.is_empty() {
        0.0
    } else {
        round2(inst.iter().sum::<f64>() / inst.len() as f64)
    };
    let summary = ArchSummary {
        modules: n as u32,
        edges: g.edges.len() as u32,
        edges_by_kind: by_kind,
        counted_kinds: cfg.counted_kinds(),
        external_imports: g.external.len() as u32,
        unresolved_imports: g.unresolved.len() as u32,
        relative_cyclicity: round2(relative_cyclicity(&groups, n)),
        cyclic_modules: groups.iter().map(Vec::len).sum::<usize>() as u32,
        cycle_groups,
        cycle_groups_all_edges: all.len() as u32,
        relative_cyclicity_all_edges: round2(relative_cyclicity(&all, n)),
        mean_instability,
        forbidden_dependencies: 0,
        wide_directories: 0,
        modularity_violations: history.map(|h| modularity(g, h)).unwrap_or_default(),
    };
    (summary, groups)
}

/// Afferent and efferent coupling per module over `adj`.
pub fn coupling(adj: &[Vec<u32>]) -> (Vec<u32>, Vec<u32>) {
    let mut ca = vec![0u32; adj.len()];
    let ce: Vec<u32> = adj.iter().map(|a| a.len() as u32).collect();
    for a in adj {
        for &v in a {
            ca[v as usize] += 1;
        }
    }
    (ca, ce)
}

/// Per-module numbers for the graph output.
pub fn module_info(a: &Analysis, cfg: &ArchConfig) -> Vec<ModuleInfo> {
    let g = &a.graph;
    let adj = g.adjacency(cfg);
    let (ca, ce) = coupling(&adj);
    let mut ext = vec![0u32; g.modules.len()];
    for e in &g.external {
        ext[e.from as usize] += 1;
    }
    let mut grp = vec![None; g.modules.len()];
    for (i, m) in a.groups.iter().enumerate() {
        for &u in m {
            grp[u as usize] = Some(i as u32);
        }
    }
    (0..g.modules.len())
        .map(|i| ModuleInfo {
            path: g.modules[i].clone(),
            lang: g.langs[i],
            ca: ca[i],
            ce: ce[i],
            instability: instability(ca[i], ce[i]).map(round2),
            external: ext[i],
            cycle_group: grp[i],
        })
        .collect()
}

fn cycle_findings(
    g: &Graph,
    s: &ArchSummary,
    groups: &[Vec<u32>],
    cfg: &ArchConfig,
) -> Vec<Finding> {
    let adj = g.adjacency(cfg);
    let line = g.first_lines(cfg);
    groups
        .iter()
        .zip(&s.cycle_groups)
        .map(|(members, cg)| {
            let set: HashSet<u32> = members.iter().copied().collect();
            let at = |u: u32| {
                adj[u as usize]
                    .iter()
                    .filter(|v| set.contains(v))
                    .filter_map(|&v| line.get(&(u, v)).copied())
                    .min()
                    .unwrap_or(1)
            };
            let head = members[0];
            let path = g.modules[head as usize].clone();
            let key = cg.modules.join("\0");
            let cut = cg
                .cut
                .iter()
                .take(3)
                .map(|c| format!("{} -> {}", c.from, c.to))
                .collect::<Vec<_>>()
                .join(", ");
            let more = if cg.cut.len() > 3 {
                format!(" and {} more", cg.cut.len() - 3)
            } else {
                String::new()
            };
            let example = graph::shortest_cycle(&adj, members)
                .iter()
                .map(|&u| g.modules[u as usize].as_str())
                .collect::<Vec<_>>()
                .join(" -> ");
            Finding {
                rule: RULE_CYCLE.into(),
                severity: cfg.cycle_severity,
                path: path.clone(),
                line: at(head),
                symbol: None,
                message: format!(
                    "import cycle of {} modules, e.g. {example}; cut {} edge{}: {cut}{more}",
                    cg.size,
                    cg.cut.len(),
                    if cg.cut.len() == 1 { "" } else { "s" },
                ),
                value: cg.size as f64,
                fingerprint: fingerprint(RULE_CYCLE, &path, &key),
                related: members[1..]
                    .iter()
                    .map(|&u| {
                        let l = at(u);
                        CloneSpan {
                            path: g.modules[u as usize].clone(),
                            start_line: l,
                            end_line: l,
                        }
                    })
                    .collect(),
            }
        })
        .collect()
}

fn rule_findings(g: &Graph, cfg: &ArchConfig) -> anyhow::Result<Vec<Finding>> {
    if cfg.layers.is_empty() && cfg.forbid.is_empty() {
        return Ok(Vec::new());
    }
    let layers: Vec<(String, Matcher)> = cfg
        .layers
        .iter()
        .map(|l| Ok((l.name.clone(), Matcher::new(l.paths.list())?)))
        .collect::<anyhow::Result<_>>()?;
    let forbid: Vec<(Matcher, Matcher, String)> = cfg
        .forbid
        .iter()
        .map(|f| {
            let reason = f.reason.clone().unwrap_or_else(|| {
                format!(
                    "forbidden: {} -> {}",
                    f.from.list().join(","),
                    f.to.list().join(",")
                )
            });
            Ok((
                Matcher::new(f.from.list())?,
                Matcher::new(f.to.list())?,
                reason,
            ))
        })
        .collect::<anyhow::Result<_>>()?;
    let layer_of: Vec<Option<usize>> = g
        .modules
        .iter()
        .map(|p| layers.iter().position(|(_, m)| m.is_match(p)))
        .collect();
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut emit = |from: &str, line: u32, to: &str, reason: &str| {
        if !seen.insert((from.to_string(), to.to_string(), reason.to_string())) {
            return;
        }
        out.push(Finding {
            rule: RULE_FORBIDDEN.into(),
            severity: cfg.forbidden_severity,
            path: from.to_string(),
            line,
            symbol: Some(to.to_string()),
            message: format!("imports {to}: {reason}"),
            value: 1.0,
            fingerprint: fingerprint(RULE_FORBIDDEN, from, &format!("{to}\0{reason}")),
            related: Vec::new(),
        });
    };
    for e in g.edges.iter().filter(|e| e.kind != EdgeKind::Mod) {
        let (a, b) = (&g.modules[e.from as usize], &g.modules[e.to as usize]);
        if let (Some(i), Some(j)) = (layer_of[e.from as usize], layer_of[e.to as usize])
            && j < i
        {
            let reason = format!(
                "layer `{}` must not depend on higher layer `{}`",
                layers[i].0, layers[j].0
            );
            emit(a, e.line, b, &reason);
        }
        for (f, t, reason) in &forbid {
            if f.is_match(a) && t.is_match(b) {
                emit(a, e.line, b, reason);
            }
        }
    }
    for x in &g.external {
        let a = &g.modules[x.from as usize];
        for (f, t, reason) in &forbid {
            if f.is_match(a) && t.is_match(&x.module) {
                emit(a, x.line, &x.module, reason);
            }
        }
    }
    out.sort_by(|p, q| (&p.path, p.line, &p.symbol).cmp(&(&q.path, q.line, &q.symbol)));
    Ok(out)
}

/// Directories holding more source files plus subdirectories than `cfg.wide_directory`.
fn wide_dirs(files: &[&FileMetrics], cfg: &ArchConfig) -> Vec<Finding> {
    if cfg.wide_directory == 0 {
        return Vec::new();
    }
    let mut kids: BTreeMap<&str, (u32, HashSet<&str>)> = BTreeMap::new();
    for f in files {
        let mut d = parent(&f.path);
        kids.entry(d).or_default().0 += 1;
        while !d.is_empty() {
            let up = parent(d);
            if !kids.entry(up).or_default().1.insert(d) {
                break;
            }
            d = up;
        }
    }
    kids.into_iter()
        .filter_map(|(dir, (nfiles, subs))| {
            let n = nfiles + subs.len() as u32;
            if n <= cfg.wide_directory {
                return None;
            }
            let shown = if dir.is_empty() { "." } else { dir };
            Some(Finding {
                rule: RULE_WIDE_DIR.into(),
                severity: cfg.wide_directory_severity,
                path: shown.to_string(),
                line: 1,
                symbol: None,
                message: format!(
                    "directory has {nfiles} source files and {} subdirectories ({n}, limit {})",
                    subs.len(),
                    cfg.wide_directory
                ),
                value: n as f64,
                fingerprint: fingerprint(RULE_WIDE_DIR, shown, ""),
                related: Vec::new(),
            })
        })
        .collect()
}

/// File pairs that change together in history with no import path either way (modularity violations), strongest first.
fn modularity(g: &Graph, h: &HistoryReport) -> Vec<ModularityViolation> {
    let ix = g.index();
    let adj = g.adjacency_with(|k| k != EdgeKind::Mod);
    let mut reach: HashMap<u32, Vec<bool>> = HashMap::new();
    let mut reaches = |a: u32, b: u32| -> bool {
        reach.entry(a).or_insert_with(|| graph::reachable(&adj, a))[b as usize]
    };
    let mut out: Vec<ModularityViolation> = h
        .coupling
        .iter()
        .filter_map(|c| {
            let (&a, &b) = (ix.get(c.a.as_str())?, ix.get(c.b.as_str())?);
            if reaches(a, b) || reaches(b, a) {
                return None;
            }
            Some(ModularityViolation {
                a: c.a.clone(),
                b: c.b.clone(),
                shared: c.shared,
                degree: c.degree,
            })
        })
        .collect();
    out.sort_by(|p, q| {
        q.degree
            .total_cmp(&p.degree)
            .then(q.shared.cmp(&p.shared))
            .then_with(|| (&p.a, &p.b).cmp(&(&q.a, &q.b)))
    });
    out.truncate(50);
    out
}

#[derive(Serialize)]
pub struct GraphDoc<'a> {
    pub summary: &'a ArchSummary,
    pub modules: Vec<ModuleInfo>,
    pub edges: Vec<EdgeDoc<'a>>,
    pub external: Vec<ExtDoc<'a>>,
    pub unresolved: Vec<ExtDoc<'a>>,
}

#[derive(Serialize)]
pub struct EdgeDoc<'a> {
    pub from: &'a str,
    pub to: &'a str,
    pub line: u32,
    pub count: u32,
    pub kind: EdgeKind,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reexport: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub bare: bool,
}

#[derive(Serialize)]
pub struct ExtDoc<'a> {
    pub from: &'a str,
    pub module: &'a str,
    pub line: u32,
    pub kind: EdgeKind,
}

pub fn graph_doc<'a>(a: &'a Analysis, cfg: &ArchConfig) -> GraphDoc<'a> {
    let g = &a.graph;
    let m = |i: u32| g.modules[i as usize].as_str();
    let ext = |v: &'a [ExtRef]| {
        v.iter()
            .map(|x| ExtDoc {
                from: m(x.from),
                module: &x.module,
                line: x.line,
                kind: x.kind,
            })
            .collect()
    };
    GraphDoc {
        summary: &a.summary,
        modules: module_info(a, cfg),
        edges: g
            .edges
            .iter()
            .map(|e| EdgeDoc {
                from: m(e.from),
                to: m(e.to),
                line: e.line,
                count: e.count,
                kind: e.kind,
                reexport: e.reexport,
                bare: e.bare,
            })
            .collect(),
        external: ext(&g.external),
        unresolved: ext(&g.unresolved),
    }
}

fn dot_id(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Graphviz DOT: one node per module, cycle groups as red clusters, non-counted edges dashed.
pub fn to_dot(a: &Analysis, cfg: &ArchConfig) -> String {
    let g = &a.graph;
    let mut s =
        String::from("digraph imports {\n  rankdir=LR;\n  node [shape=box, fontsize=10];\n");
    let mut in_group = vec![false; g.modules.len()];
    for (i, m) in a.groups.iter().enumerate() {
        s += &format!(
            "  subgraph cluster_cycle_{i} {{\n    label=\"cycle group {i} ({} modules)\";\n    color=red;\n",
            m.len()
        );
        for &u in m {
            in_group[u as usize] = true;
            s += &format!("    {} [color=red];\n", dot_id(&g.modules[u as usize]));
        }
        s += "  }\n";
    }
    for (i, p) in g.modules.iter().enumerate() {
        if !in_group[i] {
            s += &format!("  {};\n", dot_id(p));
        }
    }
    let cut: HashSet<(&str, &str)> = a
        .summary
        .cycle_groups
        .iter()
        .flat_map(|c| c.cut.iter().map(|e| (e.from.as_str(), e.to.as_str())))
        .collect();
    for e in &g.edges {
        let (f, t) = (&g.modules[e.from as usize], &g.modules[e.to as usize]);
        let mut attrs = Vec::new();
        if !cfg.counts(e.kind) {
            attrs.push("style=dashed".to_string());
        }
        if e.kind != EdgeKind::Runtime {
            attrs.push(format!("label=\"{}\"", e.kind.as_str()));
        }
        if cut.contains(&(f.as_str(), t.as_str())) {
            attrs.push("color=red, penwidth=2".to_string());
        }
        let a = if attrs.is_empty() {
            String::new()
        } else {
            format!(" [{}]", attrs.join(", "))
        };
        s += &format!("  {} -> {}{a};\n", dot_id(f), dot_id(t));
    }
    s += "}\n";
    s
}

#[cfg(test)]
mod tests;
