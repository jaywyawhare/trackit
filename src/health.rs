use crate::model::*;
use crate::policy::is_test_path;
use crate::rules::{Level, Thresholds, fingerprint, nth_key};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt::Write as _;

pub const FORMULA: &str = "h1: health = 1 + 9*exp(-P/4); P = sum over functions of max(ccn,cognitive) pts (1 warn, 2 error) + nloc 1 + params 0.5 + nesting 1 + bumpy road 1 (+0.5 per extra bump, max 2) + complex conditional 0.5 (1 at error) + brain method 2; +1 for a large file";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SmellThresholds {
    pub bumps: Level,
    pub cond_ops: Level,
    pub brain_nloc: u32,
    pub brain_ccn: u32,
    pub brain_nesting: u32,
    pub brain_names: u32,
    pub brain_severity: Severity,
    pub real_clock: bool,
}

impl Default for SmellThresholds {
    fn default() -> Self {
        SmellThresholds {
            bumps: Level::new(Some(3), None),
            cond_ops: Level::new(Some(3), None),
            brain_nloc: 70,
            brain_ccn: 15,
            brain_nesting: 3,
            brain_names: 40,
            brain_severity: Severity::Warning,
            real_clock: true,
        }
    }
}

impl SmellThresholds {
    /// True when `f` is a Brain Method: long, complex, deeply nested and central.
    pub fn is_brain(&self, f: &FunctionMetrics) -> bool {
        f.nloc >= self.brain_nloc
            && f.ccn >= self.brain_ccn
            && f.max_nesting >= self.brain_nesting
            && f.distinct_names >= self.brain_names
    }
}

/// True for benchmark code, whose clock reads measure its own work.
fn is_bench(path: &str, func: &str) -> bool {
    let name = func.rsplit('.').next().unwrap_or("").as_bytes();
    path.split('/').any(|d| {
        ["bench", "benches", "benchmarks", "jmh"]
            .iter()
            .any(|b| d.eq_ignore_ascii_case(b))
            || d.ends_with(".Benchmarks")
    }) || name
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"bench"))
}

/// Smell findings of one file in function order; the n-th flagged function of a name is fingerprinted `name#n`.
pub fn smell_findings<'a>(f: &'a FileMetrics, t: &SmellThresholds) -> Vec<Finding> {
    let mut out = Vec::new();
    let mut seen = HashMap::new();
    let test = t.real_clock && is_test_path(&f.path);
    let mut push =
        |rule: &'static str, sev: Severity, func: &'a FunctionMetrics, value: u32, msg: String| {
            let key = nth_key(&mut seen, rule, &func.name);
            out.push(Finding {
                rule: rule.into(),
                severity: sev,
                path: f.path.clone(),
                line: func.start_line,
                symbol: Some(func.name.clone()),
                message: msg,
                value: f64::from(value),
                fingerprint: fingerprint(rule, &f.path, &key),
                related: vec![],
            });
        };
    let holders = if test {
        clock_holders(&f.functions)
    } else {
        Vec::new()
    };
    for (i, func) in f.functions.iter().enumerate() {
        let holder = holders.binary_search(&i).is_ok();
        if let Some(sev) = t.bumps.classify(func.bumps) {
            push(
                "smell/bumpy-road",
                sev,
                func,
                func.bumps,
                format!(
                    "`{}` has {} separate nested conditional chunks (bumpy road, limit {})",
                    func.name,
                    func.bumps,
                    t.bumps.limit(sev)
                ),
            );
        }
        if let Some(sev) = t.cond_ops.classify(func.cond_ops) {
            push(
                "smell/complex-conditional",
                sev,
                func,
                func.cond_ops,
                format!(
                    "`{}` has a condition with {} logical operators (limit {})",
                    func.name,
                    func.cond_ops,
                    t.cond_ops.limit(sev)
                ),
            );
        }
        if t.is_brain(func) {
            push(
                "smell/brain-method",
                t.brain_severity,
                func,
                func.nloc,
                format!(
                    "`{}` is a brain method: nloc {}, ccn {}, nesting {}, {} distinct names",
                    func.name, func.nloc, func.ccn, func.max_nesting, func.distinct_names
                ),
            );
        }
        if holder && (func.sleeps > 0 || func.clock_reads > 0) && !is_bench(&f.path, &func.name) {
            let (sev, value, what) = if func.sleeps > 0 {
                (Severity::Warning, func.sleeps, "sleeps on the real clock")
            } else {
                (Severity::Note, func.clock_reads, "reads the real clock")
            };
            let mut msg = format!("test `{}` {what}", func.name);
            if func.sleeps > 0 {
                let _ = write!(msg, " ({} sleeps", func.sleeps);
                if func.clock_reads > 0 {
                    let _ = write!(msg, ", {} clock reads", func.clock_reads);
                }
                msg.push(')');
            } else {
                let _ = write!(msg, " ({} reads)", func.clock_reads);
            }
            push("test/real-clock", sev, func, value, msg);
        }
    }
    out
}

/// Outermost functions reporting real-clock use; an anonymous wrapper with no own calls defers to nested functions.
pub fn clock_holders(funcs: &[FunctionMetrics]) -> Vec<usize> {
    let n = funcs.len();
    let mut kids: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut roots = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    for (i, f) in funcs.iter().enumerate() {
        while let Some(&top) = stack.last() {
            let t = &funcs[top];
            if t.start_line <= f.start_line && f.end_line <= t.end_line {
                break;
            }
            stack.pop();
        }
        match stack.last() {
            Some(&p) => kids[p].push(i),
            None => roots.push(i),
        }
        stack.push(i);
    }
    let total = |i: usize| funcs[i].sleeps + funcs[i].clock_reads;
    let mut out = Vec::new();
    let mut todo: Vec<usize> = roots.into_iter().rev().collect();
    while let Some(i) = todo.pop() {
        if total(i) == 0 {
            continue;
        }
        let busy: Vec<usize> = kids[i].iter().copied().filter(|&c| total(c) > 0).collect();
        let own = total(i).saturating_sub(busy.iter().map(|&c| total(c)).sum::<u32>());
        if funcs[i].name.ends_with("(anonymous)") && own == 0 && busy.len() >= 2 {
            todo.extend(busy.into_iter().rev());
        } else {
            out.push(i);
        }
    }
    out.sort_unstable();
    out
}

fn pts(l: &Level, v: u32, warn: f64, error: f64) -> f64 {
    match l.classify(v) {
        Some(Severity::Error) => error,
        Some(_) => warn,
        None => 0.0,
    }
}

/// Penalty points of one function under formula `h1`.
pub fn function_penalty(f: &FunctionMetrics, t: &Thresholds) -> f64 {
    let s = &t.smells;
    let complex = pts(&t.ccn, f.ccn, 1.0, 2.0).max(pts(&t.cognitive, f.cognitive, 1.0, 2.0));
    let bumpy = match s.bumps.warn {
        Some(w) if f.bumps >= w => (1.0 + 0.5 * f64::from(f.bumps - w)).min(2.0),
        _ => 0.0,
    };
    complex
        + pts(&t.function_nloc, f.nloc, 1.0, 1.0)
        + pts(&t.params, f.params, 0.5, 0.5)
        + pts(&t.nesting, f.max_nesting, 1.0, 1.0)
        + bumpy
        + pts(&s.cond_ops, f.cond_ops, 0.5, 1.0)
        + if s.is_brain(f) { 2.0 } else { 0.0 }
}

/// Health 1..10 from penalty points.
pub fn score(p: f64) -> f64 {
    round2(1.0 + 9.0 * (-p / 4.0).exp())
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileHealth {
    pub path: String,
    pub score: f64,
    pub penalty: f64,
    pub nloc: u32,
    pub bumpy: u32,
    pub complex_conditional: u32,
    pub brain: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthReport {
    pub formula: String,
    pub average: Option<f64>,
    pub hotspot: Option<f64>,
    pub worst: Option<FileHealth>,
    pub healthy: u32,
    pub warning: u32,
    pub alert: u32,
    pub files: Vec<FileHealth>,
}

/// Health of one file, or None when it has no functions.
pub fn file_health(f: &FileMetrics, t: &Thresholds) -> Option<FileHealth> {
    if f.functions.is_empty() {
        return None;
    }
    let s = &t.smells;
    let mut p = pts(&t.file_nloc, f.lines.code, 1.0, 1.0);
    let (mut bumpy, mut complex_conditional, mut brain) = (0, 0, 0);
    for g in &f.functions {
        p += function_penalty(g, t);
        bumpy += u32::from(s.bumps.classify(g.bumps).is_some());
        complex_conditional += u32::from(s.cond_ops.classify(g.cond_ops).is_some());
        brain += u32::from(s.is_brain(g));
    }
    Some(FileHealth {
        path: f.path.clone(),
        score: score(p),
        penalty: p,
        nloc: f.lines.code,
        bumpy,
        complex_conditional,
        brain,
    })
}

/// Per-file health and repo KPIs for a scanned report (history optional).
pub fn report(r: &Report, t: &Thresholds) -> HealthReport {
    let mut files: Vec<FileHealth> = r.files.iter().filter_map(|f| file_health(f, t)).collect();
    files.sort_by(|a, b| {
        a.score
            .total_cmp(&b.score)
            .then_with(|| a.path.cmp(&b.path))
    });
    let wmean = |w: &dyn Fn(&FileHealth) -> f64| {
        let (mut num, mut den) = (0.0, 0.0);
        for f in &files {
            let x = w(f);
            num += f.score * x;
            den += x;
        }
        (den > 0.0).then(|| round2(num / den))
    };
    let average = wmean(&|f| f64::from(f.nloc));
    let hotspot = r.history.as_ref().and_then(|h| {
        let commits: HashMap<&str, u32> = h
            .files
            .iter()
            .map(|f| (f.path.trim_start_matches("./"), f.commits))
            .collect();
        wmean(&|f| {
            f64::from(
                commits
                    .get(f.path.trim_start_matches("./"))
                    .copied()
                    .unwrap_or(0),
            )
        })
    });
    let band = |lo: f64, hi: f64| {
        files
            .iter()
            .filter(|f| f.score >= lo && f.score < hi)
            .count() as u32
    };
    HealthReport {
        formula: FORMULA.into(),
        average,
        hotspot,
        worst: files.first().cloned(),
        healthy: band(9.0, f64::INFINITY),
        warning: band(4.0, 9.0),
        alert: band(f64::NEG_INFINITY, 4.0),
        files,
    }
}

/// One-line text summary for the human report.
pub fn summary(h: &HealthReport) -> String {
    let mut o = String::new();
    let fmt = |x: Option<f64>| x.map_or("n/a".to_string(), |v| format!("{v:.2}"));
    let _ = write!(
        o,
        "health avg {}  hotspot {}  ({} healthy, {} warning, {} alert)",
        fmt(h.average),
        fmt(h.hotspot),
        h.healthy,
        h.warning,
        h.alert
    );
    if let Some(w) = &h.worst {
        let _ = write!(o, "  worst {:.2} {}", w.score, w.path);
    }
    o.push('\n');
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    fn func(name: &str, line: u32) -> FunctionMetrics {
        FunctionMetrics {
            end_line: line + 5,
            ..crate::rules::tests::func(name, line, 1)
        }
    }

    fn file(path: &str, functions: Vec<FunctionMetrics>) -> FileMetrics {
        let mut f = crate::rules::tests::file(path, functions);
        f.lines.code = 100;
        f
    }

    #[test]
    fn score_formula_by_hand() {
        let t = Thresholds::default();
        let mut f = func("f", 1);
        f.ccn = 30;
        f.bumps = 4;
        f.cond_ops = 3;
        assert_eq!(function_penalty(&f, &t), 4.0);
        assert_eq!(score(4.0), 4.31);
        assert_eq!(score(0.0), 10.0);
        let mut b = func("b", 10);
        (b.nloc, b.ccn, b.max_nesting, b.distinct_names) = (80, 16, 3, 40);
        assert_eq!(function_penalty(&b, &t), 4.0);
        b.distinct_names = 39;
        assert_eq!(function_penalty(&b, &t), 2.0);
    }

    #[test]
    fn kpis_weight_by_nloc_and_commits() {
        let t = Thresholds::default();
        let mut bad = func("bad", 1);
        bad.ccn = 30;
        let mut r = Report {
            files: vec![
                file("a.py", vec![func("ok", 1)]),
                file("b.py", vec![bad]),
                file("c.py", vec![]),
            ],
            ..Default::default()
        };
        r.files[1].lines.code = 400;
        let h = report(&r, &t);
        assert_eq!(h.files.len(), 2);
        assert_eq!(h.worst.as_ref().unwrap().path, "b.py");
        assert_eq!(h.worst.as_ref().unwrap().score, 6.46);
        assert_eq!(h.average, Some(7.17));
        assert_eq!(h.hotspot, None);
        r.history = Some(HistoryReport {
            files: vec![
                FileHistory {
                    path: "a.py".into(),
                    commits: 1,
                    ..Default::default()
                },
                FileHistory {
                    path: "b.py".into(),
                    commits: 4,
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        assert_eq!(report(&r, &t).hotspot, Some(7.17));
        assert_eq!((h.healthy, h.warning, h.alert), (1, 1, 0));
    }

    #[test]
    fn real_clock_in_go_tests_only() {
        let src = b"package a\nimport \"time\"\nfunc TestA() {\n\ttime.Sleep(time.Second)\n}\nfunc BenchmarkB() {\n\ttime.Now()\n}\n";
        let t = SmellThresholds::default();
        let found = |path: &str| {
            let fm = crate::lang::analyze(path, Lang::Go, src, false).unwrap();
            smell_findings(&fm, &t)
                .into_iter()
                .filter(|f| f.rule == "test/real-clock")
                .map(|f| f.symbol.unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(found("pkg/a_test.go"), ["TestA"]);
        assert!(found("pkg/a.go").is_empty());
    }

    #[test]
    fn findings_and_outermost_clock() {
        let t = SmellThresholds::default();
        let mut outer = func("test_a", 1);
        outer.end_line = 20;
        (outer.sleeps, outer.clock_reads) = (1, 2);
        let mut inner = func("test_a.go", 3);
        inner.sleeps = 1;
        let mut reads = func("test_b", 30);
        reads.clock_reads = 1;
        let mut bumpy = func("b", 40);
        bumpy.bumps = 3;
        let f = file("tests/test_x.py", vec![outer, inner, reads, bumpy.clone()]);
        let out = smell_findings(&f, &t);
        let rules: Vec<(&str, Severity, Option<&str>)> = out
            .iter()
            .map(|x| (x.rule.as_str(), x.severity, x.symbol.as_deref()))
            .collect();
        assert_eq!(
            rules,
            vec![
                ("test/real-clock", Severity::Warning, Some("test_a")),
                ("test/real-clock", Severity::Note, Some("test_b")),
                ("smell/bumpy-road", Severity::Warning, Some("b")),
            ]
        );
        let mut d = func("(anonymous)", 1);
        d.end_line = 30;
        (d.sleeps, d.clock_reads) = (2, 1);
        let mut it1 = func("(anonymous).(anonymous)", 2);
        it1.sleeps = 2;
        let mut p = func("(anonymous).(anonymous).(anonymous)", 3);
        p.end_line = 4;
        p.sleeps = 1;
        let mut it2 = func("(anonymous).(anonymous)", 10);
        it2.clock_reads = 1;
        let fs = vec![d, it1, p, it2];
        assert_eq!(clock_holders(&fs), vec![1, 3]);
        let f = file("src/x.py", vec![bumpy]);
        assert_eq!(smell_findings(&f, &t).len(), 1);
    }
}
