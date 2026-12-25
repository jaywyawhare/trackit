use crate::model::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use xxhash_rust::xxh3::xxh3_64;

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Level {
    pub warn: Option<u32>,
    pub error: Option<u32>,
}

impl Level {
    /// Level from its warn and error thresholds.
    pub(crate) const fn new(warn: Option<u32>, error: Option<u32>) -> Self {
        Level { warn, error }
    }

    /// Severity for a measured value, or None when under every threshold.
    pub fn classify(&self, v: u32) -> Option<Severity> {
        if self.error.is_some_and(|e| v >= e) {
            Some(Severity::Error)
        } else if self.warn.is_some_and(|w| v >= w) {
            Some(Severity::Warning)
        } else {
            None
        }
    }

    /// Threshold that produced severity `s`.
    pub(crate) fn limit(&self, s: Severity) -> u32 {
        match s {
            Severity::Error => self.error.unwrap_or(0),
            _ => self.warn.unwrap_or(0),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotspotRule {
    pub top: usize,
    pub min_commits: u32,
    pub severity: Severity,
}

impl Default for HotspotRule {
    fn default() -> Self {
        HotspotRule {
            top: 10,
            min_commits: 5,
            severity: Severity::Note,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Thresholds {
    pub ccn: Level,
    pub cognitive: Level,
    pub function_nloc: Level,
    pub params: Level,
    pub nesting: Level,
    pub file_nloc: Level,
    pub clone_tokens: Level,
    pub hotspot: HotspotRule,
    #[serde(skip_serializing_if = "crate::policy::Policy::is_empty")]
    pub policy: crate::policy::Policy,
    pub smells: crate::health::SmellThresholds,
}

impl Default for Thresholds {
    fn default() -> Self {
        Thresholds {
            ccn: Level::new(Some(15), Some(25)),
            cognitive: Level::new(Some(15), Some(25)),
            function_nloc: Level::new(Some(80), None),
            params: Level::new(Some(6), None),
            nesting: Level::new(Some(4), None),
            file_nloc: Level::new(Some(1000), None),
            clone_tokens: Level::new(Some(100), None),
            hotspot: HotspotRule::default(),
            policy: Default::default(),
            smells: Default::default(),
        }
    }
}

pub const CONFIG_FILE: &str = "trackit.toml";

impl Thresholds {
    /// Load `trackit.toml` from `root`, falling back to defaults when absent.
    pub fn load(root: &Path) -> anyhow::Result<Self> {
        let p = root.join(CONFIG_FILE);
        if !p.is_file() {
            return Ok(Self::default());
        }
        let s = std::fs::read_to_string(&p)?;
        Self::from_toml(&s).map_err(|e| anyhow::anyhow!("{}: {e}", p.display()))
    }

    /// Parse TOML, merging each given key over the defaults.
    pub fn from_toml(s: &str) -> anyhow::Result<Self> {
        let mut base = toml::Table::try_from(Self::default())?;
        merge_toml(&mut base, toml::from_str(s)?);
        let t: Self = base.try_into()?;
        crate::policy::Compiled::new(&t)?;
        Ok(t)
    }
}

/// Merge `over` into `base`, recursing into tables; other values are replaced.
pub(crate) fn merge_toml(base: &mut toml::Table, over: toml::Table) {
    for (k, v) in over {
        match (base.get_mut(&k), v) {
            (Some(toml::Value::Table(b)), toml::Value::Table(o)) => merge_toml(b, o),
            (_, v) => {
                base.insert(k, v);
            }
        }
    }
}

/// How to fix a finding of `rule` at the root, for agents and PR output.
pub fn hint(rule: &str) -> &'static str {
    match rule {
        "complexity/ccn" => {
            "Too many paths through one function. Ask which decisions belong elsewhere: split by responsibility, replace flag-driven branches with separate functions or a lookup, return early on guard cases. Do not just move branches into a helper with the same tangle."
        }
        "complexity/cognitive" => {
            "Hard to follow. Ask what a reader must hold in their head: flatten nesting with early returns, name intermediate conditions, extract a well-named step for each nested block."
        }
        "size/function-nloc" => {
            "Long function. Ask what separate jobs it does and give each a name; keep one level of abstraction per function. Splitting into numbered parts that share state is not a fix."
        }
        "size/params" => {
            "Too many parameters. Ask which ones always travel together and group them into a type, or whether the function does several things. Do not hide them in an untyped dict or kwargs."
        }
        "size/nesting" => {
            "Deep nesting. Invert conditions and return early, extract the inner loop body, or use iterator pipelines."
        }
        "size/file-nloc" => {
            "Large file. Ask which cohesive groups of functions and types could be their own module; split along those seams, not alphabetically."
        }
        "duplication/clone" => {
            "Duplicated code. Ask whether both copies change for the same reason; if so extract one shared function, if not leave them and suppress with a reason."
        }
        "smell/bumpy-road" => {
            "Several separate nested blocks in one function. Ask whether each bump is its own step; extract each into a named function so the caller reads as a sequence."
        }
        "smell/complex-conditional" => {
            "A condition mixes many operators. Ask what it means and give it a name: a well-named boolean or predicate function, or split it into guard clauses."
        }
        "smell/brain-method" => {
            "One function holds too much of the logic. Ask which responsibilities it has collected and move each to the object or module that owns that data."
        }
        "test/real-clock" => {
            "Test depends on the real clock. Inject a clock or use a fake timer instead of sleeping or reading the current time."
        }
        "history/hotspot" => {
            "Complex code that changes often. Prioritize simplifying it and adding tests before further changes."
        }
        _ => "Ask what makes this code hard to change and fix the cause, not the measurement.",
    }
}

pub struct RuleMeta {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
}

pub const RULES: &[RuleMeta] = &[
    RuleMeta {
        id: "complexity/ccn",
        name: "CyclomaticComplexity",
        description: "Function cyclomatic complexity exceeds the threshold.",
    },
    RuleMeta {
        id: "complexity/cognitive",
        name: "CognitiveComplexity",
        description: "Function cognitive complexity exceeds the threshold.",
    },
    RuleMeta {
        id: "size/function-nloc",
        name: "LongFunction",
        description: "Function has too many lines of code.",
    },
    RuleMeta {
        id: "size/params",
        name: "TooManyParameters",
        description: "Function takes too many parameters.",
    },
    RuleMeta {
        id: "size/nesting",
        name: "DeepNesting",
        description: "Function nests control flow too deeply.",
    },
    RuleMeta {
        id: "size/file-nloc",
        name: "LargeFile",
        description: "File has too many lines of code.",
    },
    RuleMeta {
        id: "duplication/clone",
        name: "DuplicatedCode",
        description: "Code block is duplicated elsewhere.",
    },
    RuleMeta {
        id: "history/hotspot",
        name: "Hotspot",
        description: "File is both complex and frequently changed.",
    },
    RuleMeta {
        id: "smell/bumpy-road",
        name: "BumpyRoad",
        description: "Function has several separate chunks of nested conditional logic.",
    },
    RuleMeta {
        id: "smell/complex-conditional",
        name: "ComplexConditional",
        description: "A branch condition combines many logical operators.",
    },
    RuleMeta {
        id: "smell/brain-method",
        name: "BrainMethod",
        description: "Function is long, complex, deeply nested and references many names.",
    },
    RuleMeta {
        id: "test/real-clock",
        name: "RealClockInTest",
        description: "Test sleeps on (warning) or reads (note) the real clock.",
    },
];

type FunctionRule = (
    &'static str,
    &'static str,
    fn(&Thresholds) -> Level,
    fn(&FunctionMetrics) -> u32,
);

pub(crate) const FUNCTION_RULES: [FunctionRule; 5] = [
    (
        "complexity/ccn",
        "cyclomatic complexity",
        |t| t.ccn,
        |f| f.ccn,
    ),
    (
        "complexity/cognitive",
        "cognitive complexity",
        |t| t.cognitive,
        |f| f.cognitive,
    ),
    (
        "size/function-nloc",
        "nloc",
        |t| t.function_nloc,
        |f| f.nloc,
    ),
    ("size/params", "parameter count", |t| t.params, |f| f.params),
    (
        "size/nesting",
        "nesting depth",
        |t| t.nesting,
        |f| f.max_nesting,
    ),
];

/// Fingerprint key of the n-th flagged function of a name for a rule: `name`, then `name#n`.
pub(crate) fn nth_key<'a>(
    seen: &mut HashMap<(&'a str, &'a str), u32>,
    rule: &'a str,
    name: &'a str,
) -> String {
    let n = seen.entry((rule, name)).or_insert(0);
    let key = if *n == 0 {
        name.to_string()
    } else {
        format!("{name}#{n}")
    };
    *n += 1;
    key
}

/// Stable fingerprint: xxh3 of rule, path and a line-independent key.
pub fn fingerprint(rule: &str, path: &str, key: &str) -> String {
    let mut buf = Vec::with_capacity(rule.len() + path.len() + key.len() + 2);
    buf.extend_from_slice(rule.as_bytes());
    buf.push(0);
    buf.extend_from_slice(path.as_bytes());
    buf.push(0);
    buf.extend_from_slice(key.as_bytes());
    format!("{:016x}", xxh3_64(&buf))
}

fn clone_key(files: &HashMap<&str, &FileMetrics>, s: &CloneSpan, tokens: u32) -> String {
    let Some(f) = files.get(s.path.as_str()) else {
        return format!("t{tokens}");
    };
    let mut buf = Vec::new();
    for &(hash, line) in &f.tokens {
        if line >= s.start_line && line <= s.end_line {
            buf.extend_from_slice(&hash.to_le_bytes());
        }
    }
    if buf.is_empty() {
        return format!("t{tokens}");
    }
    format!("{:016x}", xxh3_64(&buf))
}

/// Apply thresholds to a report and return findings sorted by severity then value.
pub fn evaluate(report: &Report, t: &Thresholds) -> Vec<Finding> {
    let clones = match &report.dup {
        Some(d) => clone_findings(d, t, &clone_fingerprints(&report.files, d, t)),
        None => Vec::new(),
    };
    evaluate_with(report, t, clones)
}

fn flagged_pairs<'a>(
    dup: &'a DupReport,
    t: &'a Thresholds,
) -> impl Iterator<Item = (Severity, &'a CloneSpan, &'a CloneSpan, u32)> {
    dup.pairs.iter().filter_map(|p| {
        let sev = t.clone_tokens.classify(p.tokens)?;
        let (a, b) = if (&p.a.path, p.a.start_line) <= (&p.b.path, p.b.start_line) {
            (&p.a, &p.b)
        } else {
            (&p.b, &p.a)
        };
        Some((sev, a, b, p.tokens))
    })
}

/// Content fingerprints of flagged clone pairs, in pair order; needs file tokens.
pub fn clone_fingerprints(files: &[FileMetrics], dup: &DupReport, t: &Thresholds) -> Vec<String> {
    let files = by_path(files);
    flagged_pairs(dup, t)
        .map(|(_, a, b, tokens)| {
            let key = format!(
                "{}\0{}\0{}",
                clone_key(&files, a, tokens),
                b.path,
                clone_key(&files, b, tokens)
            );
            fingerprint("duplication/clone", &a.path, &key)
        })
        .collect()
}

/// Duplication findings for `dup`, given its `clone_fingerprints`.
pub fn clone_findings(dup: &DupReport, t: &Thresholds, fps: &[String]) -> Vec<Finding> {
    flagged_pairs(dup, t)
        .zip(fps)
        .map(|((sev, a, b, tokens), fp)| Finding {
            rule: "duplication/clone".into(),
            severity: sev,
            path: a.path.clone(),
            line: a.start_line,
            symbol: None,
            message: format!(
                "{} tokens duplicated: lines {}-{} also at {}:{}-{}",
                tokens, a.start_line, a.end_line, b.path, b.start_line, b.end_line
            ),
            value: tokens as f64,
            fingerprint: fp.clone(),
            related: vec![b.clone()],
        })
        .collect()
}

/// Like `evaluate`, with duplication findings already computed by `clone_findings`.
pub fn evaluate_with(report: &Report, t: &Thresholds, clones: Vec<Finding>) -> Vec<Finding> {
    evaluate_by(report, t, clones, |f| file_findings(f, t))
}

/// `evaluate_with`, taking each file's metric findings from `per_file`.
pub(crate) fn evaluate_by(
    report: &Report,
    t: &Thresholds,
    clones: Vec<Finding>,
    per_file: impl Fn(&FileMetrics) -> Vec<Finding> + Sync,
) -> Vec<Finding> {
    use rayon::prelude::*;
    let per_file: Vec<Vec<Finding>> = report
        .files
        .par_iter()
        .with_min_len(16)
        .map(&per_file)
        .collect();
    let mut out = Vec::with_capacity(per_file.iter().map(Vec::len).sum::<usize>() + clones.len());
    for v in per_file {
        out.extend(v);
    }
    out.extend(clones);
    for (i, h) in top_hotspots(&report.hotspots, &t.hotspot).enumerate() {
        out.push(Finding {
            rule: "history/hotspot".into(),
            severity: t.hotspot.severity,
            path: h.path.clone(),
            line: 1,
            symbol: None,
            message: format!(
                "hotspot #{}: {} commits, complexity {}, nloc {} (score {:.2})",
                i + 1,
                h.commits,
                h.complexity,
                h.nloc,
                h.score
            ),
            value: h.score,
            fingerprint: fingerprint("history/hotspot", &h.path, ""),
            related: vec![],
        });
    }
    sort_findings(&mut out);
    out
}

/// Hotspots the rule flags, highest score first.
pub(crate) fn top_hotspots<'a>(
    hotspots: &'a [Hotspot],
    rule: &HotspotRule,
) -> impl Iterator<Item = &'a Hotspot> {
    let mut hs: Vec<&Hotspot> = hotspots
        .iter()
        .filter(|h| h.commits >= rule.min_commits && h.score > 0.0)
        .collect();
    hs.sort_by(|a, b| b.score.total_cmp(&a.score));
    hs.into_iter().take(rule.top)
}

/// Report order: severity, then value, both descending; then location.
pub(crate) fn sort_findings(out: &mut [Finding]) {
    out.sort_by(|a, b| {
        b.severity
            .cmp(&a.severity)
            .then(b.value.total_cmp(&a.value))
            .then_with(|| (&a.path, a.line, &a.rule).cmp(&(&b.path, b.line, &b.rule)))
    });
}

/// Metric findings of one file, in function order then the file-size check.
pub(crate) fn file_findings(f: &FileMetrics, t: &Thresholds) -> Vec<Finding> {
    let mut out = Vec::new();
    let mut seen = HashMap::new();
    for func in &f.functions {
        for (rule, what, level, value) in FUNCTION_RULES {
            let (level, v) = (level(t), value(func));
            if level.classify(v).is_some() {
                let key = nth_key(&mut seen, rule, &func.name);
                out.extend(metric_finding(f, Some(func), (rule, what, level, v), &key));
            }
        }
    }
    let size = ("size/file-nloc", "nloc", t.file_nloc, f.lines.code);
    out.extend(metric_finding(f, None, size, ""));
    out.extend(crate::health::smell_findings(f, &t.smells));
    out
}

/// Finding for a measured value of a function, or of the whole file, when over its level.
fn metric_finding(
    f: &FileMetrics,
    func: Option<&FunctionMetrics>,
    (rule, what, level, v): (&str, &str, Level, u32),
    key: &str,
) -> Option<Finding> {
    let sev = level.classify(v)?;
    let subject = func.map_or_else(|| f.path.clone(), |x| format!("`{}`", x.name));
    Some(Finding {
        rule: rule.to_string(),
        severity: sev,
        path: f.path.clone(),
        line: func.map_or(1, |x| x.start_line),
        symbol: func.map(|x| x.name.clone()),
        message: format!("{subject} has {what} {v} (limit {})", level.limit(sev)),
        value: v as f64,
        fingerprint: fingerprint(rule, &f.path, key),
        related: vec![],
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Warning finding fingerprinted by rule, path and symbol.
    pub fn finding(rule: &str, path: &str, symbol: Option<&str>, line: u32, value: f64) -> Finding {
        Finding {
            rule: rule.into(),
            severity: Severity::Warning,
            path: path.into(),
            line,
            symbol: symbol.map(str::to_string),
            message: String::new(),
            value,
            fingerprint: fingerprint(rule, path, symbol.unwrap_or("")),
            related: vec![],
        }
    }

    /// Clone span fixture.
    pub fn span(path: &str, start_line: u32, end_line: u32) -> CloneSpan {
        CloneSpan {
            path: path.into(),
            start_line,
            end_line,
        }
    }

    /// Run git in `dir` with a test identity, asserting success.
    pub fn git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
    }

    /// One function with the given line and complexity.
    pub fn func(name: &str, line: u32, ccn: u32) -> FunctionMetrics {
        FunctionMetrics {
            name: name.into(),
            start_line: line,
            end_line: line + 10,
            nloc: 10,
            ccn,
            cognitive: 1,
            params: 1,
            max_nesting: 1,
            ..Default::default()
        }
    }

    /// Python file of 50 code lines.
    pub fn file(path: &str, functions: Vec<FunctionMetrics>) -> FileMetrics {
        FileMetrics {
            imports: Vec::new(),
            path: path.into(),
            lang: Lang::Python,
            content_hash: 0,
            lines: LineCounts {
                code: 50,
                comment: 0,
                blank: 0,
            },
            functions,
            tokens: vec![],
        }
    }

    /// Report with one file of three functions.
    pub fn sample() -> Report {
        Report {
            tool_version: "0.1.0".into(),
            files: vec![file(
                "a.py",
                vec![func("big", 10, 30), func("mid", 50, 16), func("ok", 90, 2)],
            )],
            ..Default::default()
        }
    }

    #[test]
    fn severities_follow_thresholds() {
        let f = evaluate(&sample(), &Thresholds::default());
        let ccn: Vec<_> = f.iter().filter(|x| x.rule == "complexity/ccn").collect();
        assert_eq!(ccn.len(), 2);
        assert_eq!(ccn[0].severity, Severity::Error);
        assert_eq!(ccn[0].symbol.as_deref(), Some("big"));
        assert_eq!(ccn[1].severity, Severity::Warning);
    }

    #[test]
    fn fingerprint_survives_line_moves() {
        let a = evaluate(&sample(), &Thresholds::default());
        let mut moved = sample();
        for func in &mut moved.files[0].functions {
            func.start_line += 7;
        }
        let b = evaluate(&moved, &Thresholds::default());
        let fa: Vec<_> = a.iter().map(|x| &x.fingerprint).collect();
        let fb: Vec<_> = b.iter().map(|x| &x.fingerprint).collect();
        assert_eq!(fa, fb);
        assert_ne!(a[0].line, b[0].line);
    }

    #[test]
    fn duplicate_symbol_names_get_distinct_fingerprints() {
        let mut r = sample();
        r.files[0].functions = vec![func("__init__", 1, 30), func("__init__", 40, 30)];
        let f = evaluate(&r, &Thresholds::default());
        let ccn: Vec<_> = f.iter().filter(|x| x.rule == "complexity/ccn").collect();
        assert_ne!(ccn[0].fingerprint, ccn[1].fingerprint);
    }

    #[test]
    fn unflagged_same_name_function_does_not_shift_keys() {
        let mut r = sample();
        r.files[0].functions = vec![func("(anonymous)", 1, 30)];
        let before = evaluate(&r, &Thresholds::default());
        r.files[0].functions.insert(0, func("(anonymous)", 1, 1));
        r.files[0].functions[1].start_line = 2;
        let after = evaluate(&r, &Thresholds::default());
        let fa: Vec<_> = before.iter().map(|x| &x.fingerprint).collect();
        let fb: Vec<_> = after.iter().map(|x| &x.fingerprint).collect();
        assert_eq!(fa, fb);
        let cmp = crate::baseline::Baseline::from_findings(&before).compare(&after);
        assert!(cmp.new.is_empty() && cmp.absent.is_empty());
    }

    #[test]
    fn clone_fingerprint_uses_content() {
        let mut r = sample();
        r.files.push(file("b.py", vec![]));
        r.files[0].tokens = (0..200).map(|i| (i, 100 + i / 10)).collect();
        r.files[1].tokens = (0..200).map(|i| (i, 5 + i / 10)).collect();
        r.dup = Some(DupReport {
            pairs: vec![ClonePair {
                a: span("a.py", 100, 119),
                b: span("b.py", 5, 24),
                tokens: 200,
            }],
            ..Default::default()
        });
        let f1 = evaluate(&r, &Thresholds::default());
        let c1 = f1
            .iter()
            .find(|x| x.rule == "duplication/clone")
            .unwrap()
            .clone();
        for t in &mut r.files[0].tokens {
            t.1 += 3;
        }
        let p = &mut r.dup.as_mut().unwrap().pairs[0];
        p.a.start_line += 3;
        p.a.end_line += 3;
        std::mem::swap(&mut p.a, &mut p.b);
        let f2 = evaluate(&r, &Thresholds::default());
        let c2 = f2.iter().find(|x| x.rule == "duplication/clone").unwrap();
        assert_eq!(c1.fingerprint, c2.fingerprint);
        assert_eq!(c2.path, "a.py");
    }

    #[test]
    fn hotspots_top_n() {
        let mut r = sample();
        r.hotspots = (0..20)
            .map(|i| Hotspot {
                path: format!("f{i}.py"),
                score: i as f64,
                commits: 10,
                complexity: 5,
                nloc: 100,
            })
            .collect();
        let f = evaluate(&r, &Thresholds::default());
        let h: Vec<_> = f.iter().filter(|x| x.rule == "history/hotspot").collect();
        assert_eq!(h.len(), 10);
        assert_eq!(h[0].path, "f19.py");
    }

    #[test]
    fn toml_overrides_partial() {
        let t = Thresholds::from_toml("[ccn]\nwarn = 5\n[hotspot]\ntop = 3\n").unwrap();
        assert_eq!(t.ccn.warn, Some(5));
        assert_eq!(t.ccn.error, Some(25));
        assert_eq!(t.cognitive, Thresholds::default().cognitive);
        assert_eq!(t.hotspot.top, 3);
        assert_eq!(t.hotspot.min_commits, 5);
    }
}
