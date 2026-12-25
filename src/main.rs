#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use std::collections::HashSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;
use trackit::baseline::{self, Baseline};
use trackit::cache::{Cache, Key};
use trackit::model::*;
use trackit::rules::{self, Thresholds};
use trackit::{arch, dup, gate, history, output, scan, trend};

#[derive(Parser)]
#[command(
    name = "trackit",
    version,
    about = "Fast local code-quality tracker for any repository and language"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Scan the worktree: metrics, duplication and findings.
    Scan(ScanArgs),
    /// Mine git history and rank hotspots.
    History(HistoryArgs),
    /// Metric snapshots over commits.
    Trend(TrendArgs),
    /// Gate on new findings against a baseline.
    Check(CheckArgs),
    /// Scan, duplication, history, hotspots and daily trend in one report.
    All(AllArgs),
    /// Print the import graph (modules, edges, cycle groups) as JSON or DOT.
    Graph(GraphArgs),
    /// Install or remove the git pre-commit hook.
    Hook(HookArgs),
    /// Serve check and scan as MCP tools over stdio.
    Mcp,
    /// Refactoring targets: health, file and function hotspots, live clones, untested code.
    Targets(TargetsArgs),
}

#[derive(Clone, Copy, ValueEnum)]
enum GraphFormat {
    Json,
    Dot,
}

#[derive(Args)]
struct GraphArgs {
    /// Repository or directory to analyze.
    #[arg(default_value = ".")]
    path: PathBuf,
    /// Output format.
    #[arg(long, value_enum, default_value = "json")]
    format: GraphFormat,
    /// Write to FILE instead of stdout.
    #[arg(long, short, value_name = "FILE")]
    out: Option<PathBuf>,
    /// Count type-only and deferred imports in cycles and metrics too.
    #[arg(long)]
    all_edges: bool,
    /// Compact instead of pretty JSON.
    #[arg(long)]
    compact: bool,
    /// Do not read or write the on-disk cache.
    #[arg(long)]
    no_cache: bool,
}

#[derive(Subcommand)]
enum HookCmd {
    /// Write a pre-commit hook running `trackit check --staged`.
    Install,
    /// Remove the hook if trackit installed it.
    Uninstall,
}

#[derive(Args)]
struct HookArgs {
    #[command(subcommand)]
    action: HookCmd,
    /// Repository or directory the hook checks.
    #[arg(default_value = ".", global = true)]
    path: PathBuf,
    /// Move a hook not written by trackit aside instead of refusing.
    #[arg(long, global = true)]
    force: bool,
}

#[derive(Args)]
struct CovArgs {
    /// LCOV or Cobertura XML coverage report to import.
    #[arg(long, value_name = "FILE")]
    coverage: Option<PathBuf>,
    /// Rewrite a report path prefix before matching (repeatable).
    #[arg(long, value_name = "FROM=TO")]
    coverage_map: Vec<String>,
}

#[derive(Args)]
struct TargetsArgs {
    #[command(flatten)]
    c: Common,
    #[command(flatten)]
    d: DupArgs,
    #[command(flatten)]
    h: HistArgs,
    #[command(flatten)]
    cov: CovArgs,
    /// Hotspot files to analyze function by function (0 disables X-Ray).
    #[arg(long, value_name = "N", default_value_t = 10)]
    xray: usize,
}

#[derive(Args)]
struct Common {
    /// Repository or directory to analyze.
    #[arg(default_value = ".")]
    path: PathBuf,
    /// Write the full report as JSON ("-" for stdout).
    #[arg(long, value_name = "FILE")]
    json: Option<PathBuf>,
    /// Compact instead of pretty JSON.
    #[arg(long)]
    compact: bool,
    /// Rows per section in the human table.
    #[arg(long, default_value_t = 15)]
    top: usize,
    /// Do not read or write the on-disk cache.
    #[arg(long)]
    no_cache: bool,
}

#[derive(Args)]
struct DupArgs {
    /// Skip clone detection.
    #[arg(long)]
    no_dup: bool,
    /// Minimum clone length in tokens for duplication metrics.
    #[arg(long, default_value_t = 50)]
    min_tokens: u32,
}

#[derive(Args)]
struct HistArgs {
    /// Limit the number of commits mined.
    #[arg(long, value_name = "N")]
    max_commits: Option<u32>,
    /// Only commits after DATE (YYYY-MM-DD, RFC 3339, or 30d / 12w / 6m / 1y).
    #[arg(long, value_name = "DATE")]
    since: Option<String>,
    /// Rework window: changed lines younger than N days are rework (default 21).
    #[arg(long, value_name = "N", default_value_t = 21)]
    rework_days: u32,
    /// Main-author share of a file's added lines that makes it a knowledge island.
    #[arg(long, value_name = "F", default_value_t = 0.95)]
    island_threshold: f64,
    /// Simulate knowledge loss for these authors (names or emails, comma separated).
    #[arg(long, value_name = "A,B", value_delimiter = ',')]
    former: Vec<String>,
    /// Track every line (rework, survivorship, moved / copied, AI split). Opt-in: it roughly
    /// doubles a cold run; warm runs reuse the cached line data.
    #[arg(long)]
    lines: bool,
}

#[derive(Args)]
struct ScanArgs {
    #[command(flatten)]
    c: Common,
    #[command(flatten)]
    d: DupArgs,
    /// Write SARIF 2.1.0.
    #[arg(long, value_name = "FILE")]
    sarif: Option<PathBuf>,
}

#[derive(Args)]
struct HistoryArgs {
    #[command(flatten)]
    c: Common,
    #[command(flatten)]
    h: HistArgs,
}

#[derive(Args)]
struct TrendSel {
    /// One snapshot per day (default).
    #[arg(long)]
    daily: bool,
    /// Every Nth first-parent commit.
    #[arg(long, value_name = "N")]
    every: Option<usize>,
    /// Every first-parent commit.
    #[arg(long)]
    all: bool,
    /// Keep at most N most recent snapshots.
    #[arg(long, value_name = "N")]
    max: Option<usize>,
    /// Also compute duplication per snapshot (slower).
    #[arg(long)]
    dup: bool,
}

#[derive(Args)]
struct TrendArgs {
    #[command(flatten)]
    c: Common,
    #[command(flatten)]
    s: TrendSel,
    /// Write snapshots as CSV.
    #[arg(long, value_name = "FILE")]
    csv: Option<PathBuf>,
}

#[derive(Args)]
struct CheckArgs {
    #[command(flatten)]
    c: Common,
    #[command(flatten)]
    d: DupArgs,
    /// Baseline file (default: PATH/.trackit-baseline.json).
    #[arg(long, value_name = "FILE")]
    baseline: Option<PathBuf>,
    /// Only consider files changed since this ref (diff mode).
    #[arg(long, value_name = "REF")]
    base: Option<String>,
    /// Accept all current findings into the baseline.
    #[arg(long)]
    update_baseline: bool,
    /// Lowest severity of a new finding that fails the check.
    #[arg(long, value_enum, default_value = "error")]
    fail_on: Severity,
    /// Write SARIF 2.1.0 with baselineState.
    #[arg(long, value_name = "FILE")]
    sarif: Option<PathBuf>,
    /// Diff mode: minimum coupling degree for a missing co-change warning.
    #[arg(long, value_name = "F", default_value_t = 0.6)]
    cochange_degree: f64,
    /// Diff mode: minimum shared commits for a missing co-change warning.
    #[arg(long, value_name = "N", default_value_t = 5)]
    cochange_min_shared: u32,
    /// Diff mode: skip the missing co-change warnings (and the history mining they need).
    #[arg(long)]
    no_cochange: bool,
    #[command(flatten)]
    pr: PrArgs,
    #[command(flatten)]
    g: GateArgs,
}

#[derive(Args)]
struct PrArgs {
    /// Analyze the staged git index instead of the working tree.
    #[arg(long)]
    staged: bool,
    /// Write a short markdown summary (for a PR comment or job summary).
    #[arg(long, value_name = "FILE")]
    markdown: Option<PathBuf>,
    /// Print GitHub workflow annotations for new findings.
    #[arg(long)]
    github_annotations: bool,
    /// Write a shields.io endpoint badge JSON.
    #[arg(long, value_name = "FILE")]
    badge: Option<PathBuf>,
    /// Print only new findings with fix hints as compact JSON on stdout.
    #[arg(long)]
    for_agent: bool,
}

#[derive(Args)]
struct GateArgs {
    /// Read trackit.toml and the baseline from this git ref instead of the checkout
    /// (`origin/main...` means the merge base with HEAD), so a change cannot weaken its own gate.
    #[arg(long, value_name = "REF")]
    policy_from: Option<String>,
    /// Also fail when a baselined finding gets worse (any worsening in a hotspot).
    #[arg(long)]
    no_decline: bool,
    /// With --base, only findings touching changed lines count as new code.
    #[arg(long, requires = "base")]
    changed_lines: bool,
}

#[derive(Args)]
struct AllArgs {
    #[command(flatten)]
    c: Common,
    #[command(flatten)]
    d: DupArgs,
    #[command(flatten)]
    h: HistArgs,
    #[command(flatten)]
    s: TrendSel,
    /// Write SARIF 2.1.0.
    #[arg(long, value_name = "FILE")]
    sarif: Option<PathBuf>,
    /// Skip the trend phase.
    #[arg(long)]
    no_trend: bool,
    #[command(flatten)]
    cov: CovArgs,
}

struct Run {
    start: Instant,
    root: PathBuf,
    report: Report,
    errors: Vec<String>,
    cache: Cache,
    thresholds: Thresholds,
    prefix: String,
    head: Option<std::thread::JoinHandle<(Option<String>, String)>>,
    skipped: HashSet<String>,
    clones: Vec<Finding>,
    arch_findings: Vec<Finding>,
    parked: Vec<Vec<Import>>,
    staged: Option<trackit::staged::Index>,
    suppress: trackit::suppress::Suppressions,
    today: chrono::NaiveDate,
    quiet: bool,
}

/// HEAD commit id and the path of `root` inside its repository.
fn repo_head(root: &Path) -> (Option<String>, String) {
    match history::discover(root) {
        Ok((repo, prefix)) => (
            repo.to_thread_local()
                .rev_parse_single("HEAD")
                .ok()
                .map(|id| id.detach().to_string()),
            prefix,
        ),
        Err(_) => (None, String::new()),
    }
}

impl Run {
    /// Open the run for the common arguments.
    fn new(path: &Path, no_cache: bool) -> Result<Self> {
        let start = Instant::now();
        let root = canonical(path)?;
        let cache = if no_cache {
            Cache::in_memory()
        } else {
            Cache::for_repo(&root)
        };
        let thresholds = Thresholds::load(&root)?;
        let today = chrono::Utc::now().date_naive();
        let suppress = trackit::suppress::Suppressions::load(&root, today)?;
        let head = {
            let root = root.clone();
            std::thread::spawn(move || repo_head(&root))
        };
        let report = Report {
            tool_version: env!("CARGO_PKG_VERSION").into(),
            ..Default::default()
        };
        Ok(Run {
            start,
            root,
            report,
            errors: Vec::new(),
            cache,
            thresholds,
            prefix: String::new(),
            head: Some(head),
            skipped: HashSet::new(),
            clones: Vec::new(),
            arch_findings: Vec::new(),
            parked: Vec::new(),
            staged: None,
            suppress,
            today,
            quiet: false,
        })
    }

    fn resolve_head(&mut self) {
        if let Some(h) = self.head.take() {
            (self.report.commit, self.prefix) = h.join().unwrap_or_default();
        }
    }

    fn phase<T>(&mut self, name: &str, f: impl FnOnce(&Self) -> Result<T>) -> Option<T> {
        let t = Instant::now();
        let r = catch_unwind(AssertUnwindSafe(|| f(self)));
        self.record(name, t.elapsed(), r, None)
    }

    /// Books a phase's timing and outcome; errors go at `err_at` (default: the end).
    fn record<T>(
        &mut self,
        name: &str,
        took: std::time::Duration,
        r: std::thread::Result<Result<T>>,
        err_at: Option<usize>,
    ) -> Option<T> {
        self.report
            .timings_ms
            .push((name.into(), took.as_millis() as u64));
        let err = match r {
            Ok(Ok(v)) => return Some(v),
            Ok(Err(e)) => format!("{name}: {e:#}"),
            Err(p) => {
                let msg = p
                    .downcast_ref::<&str>()
                    .map(|s| s.to_string())
                    .or_else(|| p.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "panic".into());
                format!("{name}: panicked: {msg}")
            }
        };
        let at = err_at.unwrap_or(self.errors.len()).min(self.errors.len());
        self.errors.insert(at, err);
        None
    }

    fn scan(&mut self, want_tokens: bool) {
        self.scan_files(want_tokens, false);
        self.scan_done();
    }

    fn scan_files(&mut self, want_tokens: bool, defer: bool) {
        self.cache.defer_tokens(defer);
        if let Some(files) = self.phase("scan", |r| {
            Ok(match &r.staged {
                Some(idx) => idx.scan(&r.cache, want_tokens),
                None => scan::scan_worktree(&r.root, &r.cache, want_tokens),
            })
        }) {
            self.report.files = files;
        }
        self.cache.defer_tokens(false);
    }

    fn scan_done(&mut self) {
        self.skipped = self.cache.take_skipped().into_iter().collect();
        self.failures("scan");
    }

    fn failures(&mut self, phase: &str) {
        let failed = self.cache.take_failures();
        if failed > 0 {
            self.errors
                .push(format!("{phase}: {failed} files failed to analyze"));
        }
    }

    /// Copies cached tokens into files scanned with deferred tokens; false if any is missing.
    fn fill_tokens(&mut self) -> bool {
        for f in &mut self.report.files {
            if !f.tokens.is_empty() {
                continue;
            }
            match self.cache.peek(Key::content(f.content_hash, f.lang), true) {
                Some(fm) => f.tokens.clone_from(&fm.tokens),
                None => return false,
            }
        }
        true
    }

    /// Scan plus duplication, with clone results memoized by file contents.
    fn scan_dup(&mut self, d: &DupArgs) {
        if d.no_dup {
            self.scan(false);
            return;
        }
        let persistent = self.cache.is_persistent();
        self.scan_files(true, persistent);
        let mut key = dup_key(&self.report.files, d.min_tokens, &self.thresholds);
        let memo: Option<(DupReport, Vec<String>)> =
            persistent.then(|| self.cache.get_memo(key)).flatten();
        if memo.is_none() && persistent && !self.fill_tokens() {
            self.cache.take_failures();
            self.cache.take_skipped();
            self.scan_files(true, false);
            key = dup_key(&self.report.files, d.min_tokens, &self.thresholds);
        }
        self.scan_done();
        if self.report.files.is_empty() {
            return;
        }
        let min = d.min_tokens;
        let hit = memo.is_some();
        let Some((dup, fps)) = self.phase("dup", |r| {
            Ok(memo.unwrap_or_else(|| {
                let dup = dup::detect(&r.report.files, min);
                let fps = rules::clone_fingerprints(&r.report.files, &dup, &r.thresholds);
                (dup, fps)
            }))
        }) else {
            return;
        };
        if !hit {
            self.cache.put_memo(key, &(&dup, &fps));
        }
        for f in &mut self.report.files {
            f.tokens = Vec::new();
        }
        self.clones = rules::clone_findings(&dup, &self.thresholds, &fps);
        self.report.dup = Some(dup);
    }

    fn history_opts(&mut self, h: &HistArgs) -> Result<history::HistoryOpts, String> {
        let since = h
            .since
            .as_deref()
            .map(parse_since)
            .transpose()
            .map_err(|e| format!("history: {e:#}"))?;
        self.resolve_head();
        Ok(history::HistoryOpts {
            max_commits: h.max_commits,
            since,
            prefix: self.prefix.clone(),
            rework_days: h.rework_days,
            island_threshold: h.island_threshold,
            former: h.former.clone(),
            line_metrics: h.lines,
            ..Default::default()
        })
    }

    fn history(&mut self, h: &HistArgs) {
        let opts = match self.history_opts(h) {
            Ok(o) => o,
            Err(e) => {
                self.errors.push(e);
                return;
            }
        };
        self.report.history = self.phase("history", |r| {
            history::mine_cached(&r.root, "HEAD", &opts, r.cache.dir())
        });
        self.hotspots();
    }

    fn hotspots(&mut self) {
        if let Some(hist) = &self.report.history {
            let t = Instant::now();
            self.report.hotspots = history::hotspots(hist, &self.report.files);
            self.report
                .timings_ms
                .push(("hotspots".into(), t.elapsed().as_millis() as u64));
        }
    }

    fn trend(&mut self, s: &TrendSel, min_tokens: u32) {
        self.resolve_head();
        let selection = match (s.every, s.all) {
            (Some(n), _) => trend::Selection::EveryN(n),
            (_, true) => trend::Selection::EveryCommit,
            _ => trend::Selection::Daily,
        };
        let opts = trend::TrendOptions {
            selection,
            max: s.max,
            dup_min_tokens: s.dup.then_some(min_tokens),
            prefix: self.prefix.clone(),
        };
        if let Some(t) = self.phase("trend", |r| trend::trend(&r.root, "HEAD", &opts, &r.cache)) {
            self.report.trend = t;
        }
        self.failures("trend");
    }

    /// Import graph, cycles and architecture rules.
    fn arch(&mut self) {
        let cfg = match arch::ArchConfig::load(&self.root) {
            Ok(c) if !c.enabled => return,
            Ok(c) => c,
            Err(e) => {
                self.errors.push(format!("arch: {e:#}"));
                return;
            }
        };
        if let Some((summary, findings)) = self.phase("arch", |r| {
            arch::analyze_cached(
                &r.root,
                &r.report.files,
                &cfg,
                r.report.history.as_ref(),
                &r.cache,
            )
        }) {
            self.report.architecture = Some(summary);
            self.arch_findings = findings;
        }
    }

    fn rules(&mut self) {
        let t = Instant::now();
        let mut clones = std::mem::take(&mut self.clones);
        clones.append(&mut self.arch_findings);
        let src = source_of(&self.staged, &self.root);
        let findings = trackit::policy::evaluate(&self.report, &self.thresholds, clones, &*src);
        drop(src);
        self.report.findings = findings;
        for f in &mut self.report.files {
            f.tokens = Vec::new();
            self.parked.push(std::mem::take(&mut f.imports));
        }
        let persistent = self.cache.is_persistent().then_some(&self.cache);
        let src = source_of(&self.staged, &self.root);
        let res = trackit::suppress::apply(
            &mut self.report,
            &self.suppress,
            &*src,
            persistent,
            self.today,
        );
        drop(src);
        match res {
            Ok(w) => w.iter().for_each(|w| eprintln!("trackit: warning: {w}")),
            Err(e) => self.errors.push(format!("suppress: {e:#}")),
        }
        trackit::targets::enrich(&mut self.report, &self.thresholds);
        self.report
            .timings_ms
            .push(("rules".into(), t.elapsed().as_millis() as u64));
    }

    fn coverage(&mut self, c: &CovArgs) {
        let Some(p) = c.coverage.clone() else { return };
        self.report.coverage = self.phase("coverage", |r| {
            trackit::coverage::load(&p, &r.root, &r.report.files, &c.coverage_map)
        });
    }

    fn xray(&mut self, h: &HistArgs, files: usize) {
        if files == 0 || self.report.hotspots.is_empty() {
            return;
        }
        let since = match h.since.as_deref().map(parse_since).transpose() {
            Ok(s) => s,
            Err(e) => {
                self.errors.push(format!("xray: {e:#}"));
                return;
            }
        };
        let opts = trackit::targets::XrayOpts {
            files,
            max_commits: h.max_commits,
            since,
        };
        if let Some((xray_files, functions)) = self.phase("xray", |r| {
            trackit::targets::xray(&r.root, &r.report, &r.cache, &opts)
        }) {
            self.report.targets = Some(trackit::targets::TargetsReport {
                xray_files,
                functions,
                ..Default::default()
            });
        }
    }

    /// Persist the cache, recording a failure as a run error.
    fn save_cache(&mut self) {
        if let Err(e) = self.cache.save() {
            self.errors.push(format!("cache: {e:#}"));
        }
    }

    /// Print the run errors to stderr.
    fn print_errors(&self) {
        for e in &self.errors {
            eprintln!("trackit: error: {e}");
        }
    }

    /// Write the requested outputs and end the run; true when no phase failed.
    fn finish(
        mut self,
        c: &Common,
        states: Option<&[baseline::BaselineState]>,
        sarif: Option<&Path>,
        absent: &[baseline::Entry],
    ) -> Result<bool> {
        self.resolve_head();
        self.save_cache();
        self.report
            .timings_ms
            .push(("total".into(), self.start.elapsed().as_millis() as u64));
        let complete = self.errors.is_empty();
        if let Some(p) = sarif {
            output::write_sarif(&self.report, states, absent, complete, p, !c.compact)?;
        }
        if let Some(p) = &c.json {
            output::write_report(&mut self.report, p, !c.compact)?;
        }
        let to_stdout = c.json.as_deref().is_some_and(|p| p.as_os_str() == "-");
        if !to_stdout && !self.quiet {
            print!("{}", output::human(&self.report, states, c.top));
        }
        self.print_errors();
        eprintln!(
            "trackit: done in {} ms{}",
            self.start.elapsed().as_millis(),
            if complete { "" } else { " (incomplete)" }
        );
        std::mem::forget(self);
        Ok(complete)
    }
}

/// Absolute, symlink-free form of `path`.
fn canonical(path: &Path) -> Result<PathBuf> {
    path.canonicalize()
        .with_context(|| format!("{}", path.display()))
}

/// Where file contents come from: the staged index or the worktree.
fn source_of<'a>(
    staged: &'a Option<trackit::staged::Index>,
    root: &'a Path,
) -> Box<dyn trackit::policy::Source + 'a> {
    match staged {
        Some(idx) => Box::new(idx),
        None => Box::new(trackit::policy::Worktree(root)),
    }
}

fn dup_key(files: &[FileMetrics], min_tokens: u32, t: &Thresholds) -> u64 {
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    h.update(b"dup1");
    h.update(&min_tokens.to_le_bytes());
    for lv in [t.clone_tokens.warn, t.clone_tokens.error] {
        h.update(&lv.map_or(u64::MAX, u64::from).to_le_bytes());
    }
    for f in files {
        h.update(f.path.as_bytes());
        h.update(&[0, f.lang as u8]);
        h.update(&f.content_hash.to_le_bytes());
    }
    h.digest()
}

fn parse_since(s: &str) -> Result<i64> {
    if let Ok(d) = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return Ok(d.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp());
    }
    if let Ok(d) = chrono::DateTime::parse_from_rfc3339(s) {
        return Ok(d.timestamp());
    }
    let (n, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let n: i64 = n.parse().with_context(|| format!("bad --since {s:?}"))?;
    let days = match unit {
        "d" => 1,
        "w" => 7,
        "m" => 30,
        "y" => 365,
        _ => anyhow::bail!("bad --since {s:?}: use YYYY-MM-DD or Nd/Nw/Nm/Ny"),
    };
    Ok(chrono::Utc::now().timestamp() - n * days * 86_400)
}

fn exit(complete: bool) -> ExitCode {
    ExitCode::from(if complete { 0 } else { 2 })
}

fn cmd_scan(a: ScanArgs) -> Result<ExitCode> {
    let mut r = Run::new(&a.c.path, a.c.no_cache)?;
    r.scan_dup(&a.d);
    r.arch();
    r.rules();
    Ok(exit(r.finish(&a.c, None, a.sarif.as_deref(), &[])?))
}

fn cmd_graph(a: GraphArgs) -> Result<ExitCode> {
    let mut r = Run::new(&a.path, a.no_cache)?;
    r.scan(false);
    let mut cfg = arch::ArchConfig::load(&r.root)?;
    if a.all_edges {
        cfg.type_only = arch::Include::Include;
        cfg.deferred = arch::Include::Include;
    }
    let an = arch::analyze(&r.root, &r.report.files, &cfg, None)?;
    let out = a.out.as_deref().unwrap_or(Path::new("-"));
    match a.format {
        GraphFormat::Dot => {
            use std::io::Write;
            output::sink(out)?.write_all(arch::to_dot(&an, &cfg).as_bytes())?;
        }
        GraphFormat::Json => {
            output::write_json(&arch::graph_doc(&an, &cfg), out, !a.compact)?;
        }
    }
    r.save_cache();
    r.print_errors();
    Ok(exit(r.errors.is_empty()))
}

fn cmd_history(a: HistoryArgs) -> Result<ExitCode> {
    let mut r = Run::new(&a.c.path, a.c.no_cache)?;
    r.scan(false);
    r.history(&a.h);
    r.rules();
    Ok(exit(r.finish(&a.c, None, None, &[])?))
}

fn cmd_trend(a: TrendArgs) -> Result<ExitCode> {
    let mut r = Run::new(&a.c.path, a.c.no_cache)?;
    r.trend(&a.s, 50);
    if let Some(p) = &a.csv {
        output::write_trend_csv(&r.report.trend, p)?;
    }
    Ok(exit(r.finish(&a.c, None, None, &[])?))
}

fn cmd_all(a: AllArgs) -> Result<ExitCode> {
    let mut r = Run::new(&a.c.path, a.c.no_cache)?;
    let opts = r.history_opts(&a.h);
    let root = r.root.clone();
    let dir = r.cache.dir().map(Path::to_path_buf);
    let dir = dir.as_deref();
    std::thread::scope(|s| {
        let mining = opts.as_ref().ok().map(|o| {
            s.spawn(|| {
                let t = Instant::now();
                let res = catch_unwind(AssertUnwindSafe(|| {
                    history::mine_cached(&root, "HEAD", o, dir)
                }));
                (t.elapsed(), res)
            })
        });
        r.scan_dup(&a.d);
        let err_at = r.errors.len();
        if let Err(e) = &opts {
            r.errors.push(e.clone());
        }
        if !a.no_trend {
            r.trend(&a.s, a.d.min_tokens);
        }
        if let Some(h) = mining {
            let (took, res) = h.join().unwrap_or_else(|p| (Default::default(), Err(p)));
            r.report.history = r.record("history", took, res, Some(err_at));
            r.hotspots();
        }
    });
    r.arch();
    r.coverage(&a.cov);
    r.rules();
    Ok(exit(r.finish(&a.c, None, a.sarif.as_deref(), &[])?))
}

fn cmd_targets(a: TargetsArgs) -> Result<ExitCode> {
    let mut r = Run::new(&a.c.path, a.c.no_cache)?;
    r.scan_dup(&a.d);
    r.history(&a.h);
    r.coverage(&a.cov);
    r.xray(&a.h, a.xray);
    r.rules();
    Ok(exit(r.finish(&a.c, None, None, &[])?))
}

fn cmd_check(a: CheckArgs) -> Result<ExitCode> {
    let mut r = Run::new(&a.c.path, a.c.no_cache)?;
    if a.pr.staged {
        r.staged = Some(trackit::staged::Index::open(&r.root)?);
    }
    r.quiet = a.pr.for_agent;
    if a.update_baseline && a.g.policy_from.is_some() {
        anyhow::bail!("--update-baseline writes the checkout's baseline; drop --policy-from");
    }
    let path = a
        .baseline
        .clone()
        .unwrap_or_else(|| r.root.join(baseline::DEFAULT_FILE));
    let policy = gate::Policy::load(&r.root, a.g.policy_from.as_deref(), &path)?;
    if let Some(t) = &policy.thresholds {
        r.thresholds = t.clone();
    }
    if let Some(id) = policy.from {
        let git = gate::Git::open(&r.root)?;
        let rel = git.relative(&r.root.join(trackit::suppress::FILE))?;
        r.suppress = match git.blob(id, &rel)? {
            Some(b) => trackit::suppress::Suppressions::parse(&String::from_utf8(b)?, r.today)
                .with_context(|| format!("{}:{rel}", a.g.policy_from.as_deref().unwrap_or("")))?,
            None => Default::default(),
        };
    }
    let no_decline = a.g.no_decline || policy.gate.no_decline;
    let changed_lines = a.base.is_some() && (a.g.changed_lines || policy.gate.changed_lines);
    let cochange = (a.base.is_some() && !a.no_cochange).then(|| {
        r.resolve_head();
        let opts = history::HistoryOpts {
            prefix: r.prefix.clone(),
            line_metrics: false,
            ..Default::default()
        };
        let (root, dir) = (r.root.clone(), r.cache.dir().map(Path::to_path_buf));
        std::thread::spawn(move || history::mine_cached(&root, "HEAD", &opts, dir.as_deref()))
    });
    r.scan_dup(&a.d);
    r.arch();
    r.rules();
    let cochange = cochange.and_then(|h| match h.join() {
        Ok(Ok(hist)) => Some(hist),
        Ok(Err(e)) => {
            r.errors.push(format!("history: {e:#}"));
            None
        }
        Err(_) => {
            r.errors.push("history: panicked".into());
            None
        }
    });
    let staged_diff = a.pr.staged;
    let changed = a.base.as_deref().and_then(|base| {
        r.phase("diff", |r| match staged_diff {
            true => trackit::staged::changed_files(&r.root, Some(base)),
            false => baseline::changed_files(&r.root, base),
        })
    });
    if let Some(set) = &changed {
        baseline::restrict_findings(&mut r.report.findings, set);
        if let Some(hist) = cochange.as_ref().filter(|_| !staged_diff) {
            let root = r.root.clone();
            let warn = history::missing_cochange(
                hist,
                set,
                a.cochange_degree,
                a.cochange_min_shared,
                &|p| root.join(p).is_file(),
            );
            r.report.findings.extend(warn);
        }
    }
    let stored = policy.baseline.clone();
    let mut active: HashSet<&str> = rules::RULES.iter().map(|m| m.id).collect();
    active.remove("history/hotspot");
    active.extend(arch::RULES.iter().map(|m| m.id));
    if r.report.dup.is_none() {
        active.remove("duplication/clone");
    }
    let pol = trackit::policy::Compiled::new(&r.thresholds)?;
    let (staged, root) = (r.staged.take(), r.root.clone());
    let src = source_of(&staged, &root);
    let off = |e: &baseline::Entry| pol.is_off(&e.rule, &e.path, &*src);
    let suppressed: HashSet<String> = r
        .report
        .suppressed
        .iter()
        .map(|s| s.finding.fingerprint.clone())
        .collect();
    let mut cmp_base = stored.clone().unwrap_or_default();
    cmp_base
        .entries
        .retain(|e| active.contains(e.rule.as_str()) && !off(e));
    if let Some(set) = &changed {
        cmp_base.restrict(set, &r.report.findings);
    }
    let (mut cmp, renames) = gate::compare(&cmp_base, &r.report, &r.root, &path, policy.from);
    let min = a.fail_on;
    let lines = match (&a.base, &changed) {
        (Some(base), Some(set)) if changed_lines => r.phase("lines", |r| {
            gate::changed_lines(&gate::Git::open(&r.root)?, &r.root, base, set)
        }),
        _ => None,
    };
    r.resolve_head();
    let hot = if no_decline && gate::needs_hotspots(&cmp, &r.report.findings, min) {
        let dir = r.cache.dir().map(Path::to_path_buf);
        r.phase("hotspots", |r| {
            let (t, files) = (&r.thresholds, &r.report.files);
            gate::hotspot_paths(&r.root, files, t, &r.prefix, dir.as_deref())
        })
    } else {
        None
    };
    let scanned: HashSet<&str> = r.report.files.iter().map(|f| f.path.as_str()).collect();
    let still_there = |e: &baseline::Entry| {
        r.skipped.contains(&e.path)
            || (!scanned.contains(e.path.as_str()) && r.root.join(&e.path).is_file())
    };
    cmp.keep_absent(|e| still_there(e) || suppressed.contains(&e.fingerprint));
    let mut verdict = gate::verdict(&gate::Judge {
        cmp: &cmp,
        report: &r.report,
        stored: stored.as_ref(),
        min,
        no_decline,
        hotspots: hot.as_ref(),
        lines: lines.as_ref(),
    });
    let resolved = gate::classify(
        &cmp.absent,
        &cmp_base,
        &r.report,
        &r.root,
        &r.thresholds,
        a.d.min_tokens,
        &renames,
    );
    gate::add_resolved(&mut verdict, resolved);
    verdict.policy_from = policy.from.map(|id| id.to_string());
    let failing = if a.update_baseline {
        0
    } else {
        verdict.failing
    };
    let complete = r.errors.is_empty();
    if a.update_baseline && !complete {
        eprintln!("trackit: run incomplete, baseline not updated");
    } else if a.update_baseline {
        let keep: Vec<Finding> = r
            .report
            .findings
            .iter()
            .filter(|f| f.rule != history::MISSING_COCHANGE)
            .cloned()
            .collect();
        let mut next = Baseline::from_findings(&keep);
        gate::stamp(
            &mut next,
            &r.report,
            &r.root,
            &r.thresholds,
            a.d.min_tokens,
            r.report.commit.as_deref(),
        );
        if let Some(old) = &stored {
            let have: HashSet<String> =
                next.entries.iter().map(|e| e.fingerprint.clone()).collect();
            next.entries.extend(
                old.entries
                    .iter()
                    .filter(|e| {
                        !have.contains(&e.fingerprint)
                            && (!active.contains(e.rule.as_str())
                                || changed.as_ref().is_some_and(|s| !s.contains(&e.path))
                                || still_there(e)
                                || off(e)
                                || suppressed.contains(&e.fingerprint))
                    })
                    .cloned(),
            );
            next.entries.sort_by(|x, y| {
                (&x.path, &x.rule, &x.fingerprint).cmp(&(&y.path, &y.rule, &y.fingerprint))
            });
        }
        next.save(&path)?;
        eprintln!(
            "trackit: baseline updated: {} entries -> {}",
            next.entries.len(),
            path.display()
        );
    } else if let Some(b) = stored
        .clone()
        .filter(|_| complete && failing == 0 && policy.from.is_none())
        .and_then(|mut b| b.ratchet(&cmp).then_some(b))
    {
        b.save(&path)?;
        eprintln!(
            "trackit: baseline ratcheted: {} resolved -> {}",
            cmp.absent.len(),
            path.display()
        );
    }
    let states = cmp.states.clone();
    drop(src);
    let agent = pr_outputs(
        &mut r,
        &a,
        &states,
        &cmp.absent,
        &verdict,
        (failing, min),
        changed.as_ref(),
    );
    let details = gate::describe(&verdict, a.c.top);
    r.report.check = serde_json::to_value(&verdict).ok();
    let complete = r.finish(&a.c, Some(&states), a.sarif.as_deref(), &cmp.absent)?;
    if let Some(out) = agent {
        println!("{out}");
    }
    eprintln!(
        "trackit: check: {} new, {} unchanged, {} resolved; {} failing",
        cmp.new.len(),
        cmp.unchanged.len(),
        cmp.absent.len(),
        failing
    );
    eprint!("{details}");
    Ok(ExitCode::from(if !complete {
        2
    } else if failing > 0 {
        1
    } else {
        0
    }))
}

/// Write markdown, annotations and badge for `check`; returns the agent JSON to print after the run.
fn pr_outputs(
    r: &mut Run,
    a: &CheckArgs,
    states: &[baseline::BaselineState],
    absent: &[baseline::Entry],
    verdict: &gate::Verdict,
    (failing, fail_on): (usize, Severity),
    changed: Option<&HashSet<String>>,
) -> Option<String> {
    use trackit::pr;
    let p = &a.pr;
    if p.markdown.is_none() && !p.github_annotations && p.badge.is_none() && !p.for_agent {
        return None;
    }
    r.resolve_head();
    let lines = if a.base.is_some() || p.staged {
        r.phase("diff-lines", |r| {
            pr::changed_lines(&r.root, a.base.as_deref(), p.staged)
        })
    } else {
        None
    };
    let g = pr::Gate {
        report: &r.report,
        states,
        absent,
        failing,
        fail_on,
        complete: r.errors.is_empty(),
        counts: Some(vec![
            ("new", verdict.new),
            ("worse", verdict.worse),
            ("better", verdict.better),
            ("fixed", verdict.fixed),
            ("removed", verdict.removed),
            ("unchanged", verdict.unchanged),
        ]),
        changes: Some(
            verdict
                .changes
                .iter()
                .map(|c| (c.index, c.state, c.blocking))
                .collect(),
        ),
    };
    let mut errs = Vec::new();
    if p.github_annotations {
        print!("{}", pr::annotations(&g, lines.as_ref(), &r.prefix));
    }
    if let Some(path) = &p.badge
        && let Err(e) = output::write_json(&pr::badge(&g), path, false)
    {
        errs.push(format!("badge: {e:#}"));
    }
    let agent = p
        .for_agent
        .then(|| pr::for_agent(&g, &r.errors).to_string());
    if let Some(path) = &p.markdown {
        let mut cx = pr::Context {
            base: a.base.as_deref(),
            ccn_warn: r.thresholds.ccn.warn.unwrap_or(u32::MAX),
            top: a.c.top,
            ..Default::default()
        };
        if let (Some(base), Some(set)) = (&a.base, changed) {
            let at = pr::merge_base(&r.root, base)
                .and_then(|mb| pr::files_at(&r.root, &mb, set, &r.cache));
            match at {
                Ok(old) => {
                    let now = r.report.files.iter().filter(|f| set.contains(&f.path));
                    cx.deltas = Some((
                        pr::Totals::of(&old, cx.ccn_warn),
                        pr::Totals::of(now, cx.ccn_warn),
                    ));
                }
                Err(e) => errs.push(format!("markdown deltas: {e:#}")),
            }
            let opts = history::HistoryOpts {
                prefix: r.prefix.clone(),
                ..Default::default()
            };
            match history::mine_cached(&r.root, "HEAD", &opts, r.cache.dir()) {
                Ok(h) => {
                    cx.hotspots = history::hotspots(&h, &r.report.files)
                        .into_iter()
                        .filter(|x| set.contains(&x.path))
                        .collect();
                }
                Err(e) => errs.push(format!("markdown hotspots: {e:#}")),
            }
        }
        if let Err(e) = std::fs::write(path, pr::markdown(&g, &cx)) {
            errs.push(format!("markdown: {e:#}"));
        }
    }
    r.errors.extend(errs);
    agent
}

fn cmd_hook(a: HookArgs) -> Result<ExitCode> {
    use trackit::hook;
    let root = canonical(&a.path)?;
    match a.action {
        HookCmd::Install => {
            let exe = std::env::current_exe()?;
            let (p, o) = hook::install(&root, &exe, a.force)?;
            let what = match o {
                hook::Outcome::Installed => "installed".to_string(),
                hook::Outcome::Updated => "updated".to_string(),
                hook::Outcome::Unchanged => "already installed".to_string(),
                hook::Outcome::Replaced(b) => {
                    format!("installed; previous hook moved to {}", b.display())
                }
            };
            eprintln!("trackit: pre-commit hook {what}: {}", p.display());
        }
        HookCmd::Uninstall => {
            let (p, removed) = hook::uninstall(&root)?;
            eprintln!(
                "trackit: pre-commit hook {}: {}",
                if removed { "removed" } else { "not installed" },
                p.display()
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn cmd_mcp() -> Result<ExitCode> {
    let exe = std::env::current_exe()?;
    trackit::mcp::serve(std::io::stdin().lock(), std::io::stdout().lock(), &exe)?;
    Ok(ExitCode::SUCCESS)
}

/// Turn off huge pages before mimalloc's first arena, as fault stalls in compaction cost heavy sys time.
#[cfg(target_os = "linux")]
extern "C" fn no_thp() {
    unsafe {
        libc::prctl(libc::PR_SET_THP_DISABLE, 1, 0, 0, 0);
    }
}

#[cfg(target_os = "linux")]
#[used]
#[unsafe(link_section = ".init_array.00100")]
static NO_THP: extern "C" fn() = no_thp;

fn main() -> ExitCode {
    let cli = Cli::parse();
    let r = match cli.cmd {
        Cmd::Scan(a) => cmd_scan(a),
        Cmd::History(a) => cmd_history(a),
        Cmd::Trend(a) => cmd_trend(a),
        Cmd::Check(a) => cmd_check(a),
        Cmd::All(a) => cmd_all(a),
        Cmd::Graph(a) => cmd_graph(a),
        Cmd::Hook(a) => cmd_hook(a),
        Cmd::Mcp => cmd_mcp(),
        Cmd::Targets(a) => cmd_targets(a),
    };
    r.unwrap_or_else(|e| {
        eprintln!("trackit: {e:#}");
        ExitCode::from(2)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(dir: &Path, extra: &[&str]) -> ExitCode {
        let mut args = vec!["trackit", "check", "--no-cache", "--json", "-"];
        args.extend_from_slice(extra);
        let d = dir.to_str().unwrap();
        args.push(d);
        match Cli::try_parse_from(args).unwrap().cmd {
            Cmd::Check(a) => cmd_check(a).unwrap(),
            _ => unreachable!(),
        }
    }

    #[test]
    fn prepended_anonymous_fn_keeps_baseline() {
        let dir = std::env::temp_dir().join(format!("trackit-anon-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut body = String::from("const h = items.forEach((x) => {\n");
        for i in 0..30 {
            body += &format!("  if (x === {i}) {{ return {i}; }}\n");
        }
        body += "});\n";
        std::fs::write(dir.join("app.ts"), &body).unwrap();
        assert_eq!(check(&dir, &[]), ExitCode::from(1));
        assert_eq!(check(&dir, &["--update-baseline"]), ExitCode::from(0));
        let bl = dir.join(baseline::DEFAULT_FILE);
        let saved = std::fs::read(&bl).unwrap();
        assert!(!Baseline::load(&bl).unwrap().unwrap().entries.is_empty());
        std::fs::write(
            dir.join("app.ts"),
            format!("const z = [1].map((q) => q);\n{body}"),
        )
        .unwrap();
        assert_eq!(check(&dir, &[]), ExitCode::from(0));
        assert_eq!(std::fs::read(&bl).unwrap(), saved);
        std::fs::remove_file(dir.join("app.ts")).unwrap();
        std::fs::remove_file(&bl).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }

    fn scan_json(dir: &Path, out: &Path, extra: &[&str]) -> serde_json::Value {
        let mut args = vec!["trackit", "scan", "--json", out.to_str().unwrap()];
        args.extend_from_slice(extra);
        args.push(dir.to_str().unwrap());
        match Cli::try_parse_from(args).unwrap().cmd {
            Cmd::Scan(a) => assert_eq!(cmd_scan(a).unwrap(), ExitCode::from(0)),
            _ => unreachable!(),
        }
        let mut v: serde_json::Value =
            serde_json::from_slice(&std::fs::read(out).unwrap()).unwrap();
        v.as_object_mut().unwrap().remove("timings_ms");
        v
    }

    #[test]
    fn warm_cache_matches_cold() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("bench/out/main-warm-test");
        std::fs::create_dir_all(&dir).unwrap();
        let mut body = String::from("def f(items):\n    total = 0\n");
        for i in 0..40 {
            body += &format!("    if items[{i}] > {i}:\n        total += items[{i}] * {i}\n");
        }
        body += "    return total\n";
        std::fs::write(dir.join("a.py"), &body).unwrap();
        std::fs::write(dir.join("b.py"), format!("x = 1\n{body}")).unwrap();
        let out = dir.join("out.json");
        let cold = scan_json(&dir, &out, &["--no-cache"]);
        assert!(!cold["dup"]["pairs"].as_array().unwrap().is_empty());
        assert!(
            cold["findings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["rule"] == "duplication/clone")
        );
        for _ in 0..3 {
            assert_eq!(scan_json(&dir, &out, &[]), cold);
        }
        std::fs::write(dir.join("b.py"), format!("y = 2\n{body}")).unwrap();
        let cold2 = scan_json(&dir, &out, &["--no-cache"]);
        assert_eq!(
            scan_json(&dir, &out, &["--no-dup"]),
            scan_json(&dir, &out, &["--no-dup", "--no-cache"])
        );
        assert_eq!(scan_json(&dir, &out, &[]), cold2);
        assert_eq!(scan_json(&dir, &out, &[]), cold2);
        let cache = dir.join(".trackit-cache");
        for name in ["a.py", "b.py", "out.json"] {
            std::fs::remove_file(dir.join(name)).unwrap();
        }
        for name in ["cache.bin", "memo.bin", "stamps.bin", ".gitignore"] {
            let _ = std::fs::remove_file(cache.join(name));
        }
        let _ = std::fs::remove_dir(&cache);
        let _ = std::fs::remove_dir(&dir);
    }
}
