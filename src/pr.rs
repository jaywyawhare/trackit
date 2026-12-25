use crate::baseline::{BaselineState, Entry};
use crate::gate::{git_stdout, nul_names};
use crate::model::*;
use anyhow::Result;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::Path;

pub type ChangedLines = HashMap<String, Vec<(u32, u32)>>;

pub struct Gate<'a> {
    pub report: &'a Report,
    pub states: &'a [BaselineState],
    pub absent: &'a [Entry],
    pub failing: usize,
    pub fail_on: Severity,
    pub complete: bool,
    pub counts: Option<Vec<(&'static str, usize)>>,
    pub changes: Option<Vec<(usize, &'static str, bool)>>,
}

pub struct Item<'a> {
    pub finding: &'a Finding,
    pub state: &'static str,
    pub blocking: bool,
}

impl Gate<'_> {
    /// New and worse findings, in report order (most severe first).
    pub fn actionable(&self) -> Vec<Item<'_>> {
        let f = &self.report.findings;
        match &self.changes {
            Some(ch) => {
                let mut v: Vec<(usize, &'static str, bool)> = ch
                    .iter()
                    .copied()
                    .filter(|(i, st, _)| *i < f.len() && matches!(*st, "new" | "worse"))
                    .collect();
                v.sort_by_key(|c| c.0);
                v.into_iter()
                    .map(|(i, state, blocking)| Item {
                        finding: &f[i],
                        state,
                        blocking,
                    })
                    .collect()
            }
            None => f
                .iter()
                .enumerate()
                .filter(|(i, _)| self.states.get(*i).is_none_or(|s| *s == BaselineState::New))
                .map(|(_, x)| Item {
                    finding: x,
                    state: "new",
                    blocking: x.severity >= self.fail_on,
                })
                .collect(),
        }
    }

    /// Count of findings per state name, absent entries included.
    pub fn counts(&self) -> BTreeMap<&'static str, usize> {
        if let Some(c) = &self.counts {
            return c.iter().copied().collect();
        }
        let mut m = BTreeMap::new();
        for s in self.states {
            *m.entry(s.as_str()).or_default() += 1;
        }
        if !self.absent.is_empty() {
            *m.entry(BaselineState::Absent.as_str()).or_default() += self.absent.len();
        }
        m
    }
}

fn label(state: &str) -> String {
    if state == "absent" {
        return "Fixed".into();
    }
    let mut c = state.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

/// Line range of a finding: the function body, clone span or whole file.
pub fn finding_range(
    files: &HashMap<&str, &FileMetrics>,
    dup: Option<&DupReport>,
    f: &Finding,
) -> (u32, u32) {
    let line = f.line.max(1);
    if f.rule == "duplication/clone" {
        let other = f.related.first();
        let same = |x: &CloneSpan, y: &CloneSpan| {
            x.path == y.path && x.start_line == y.start_line && x.end_line == y.end_line
        };
        if let Some(p) = dup.and_then(|d| {
            d.pairs.iter().find_map(|p| {
                [(&p.a, &p.b), (&p.b, &p.a)].into_iter().find_map(|(s, o)| {
                    (s.path == f.path && s.start_line == f.line && other.is_none_or(|r| same(o, r)))
                        .then_some(s)
                })
            })
        }) {
            return (line, p.end_line.max(line));
        }
        return (line, line);
    }
    let Some(fm) = files.get(f.path.as_str()) else {
        return (line, line);
    };
    if let Some(func) = fm.function_of(f) {
        return (line, func.end_line.max(line));
    }
    if f.rule == "size/file-nloc" || f.rule == "history/hotspot" {
        let total = fm.lines.code + fm.lines.comment + fm.lines.blank;
        return (line, total.max(line));
    }
    (line, line)
}

/// First changed line inside `[start, end]`.
pub fn anchor(changed: Option<&ChangedLines>, path: &str, start: u32, end: u32) -> Option<u32> {
    changed?
        .get(path)?
        .iter()
        .filter(|(a, b)| *a <= end && *b >= start)
        .map(|(a, _)| (*a).max(start))
        .min()
}

fn esc_data(s: &str) -> String {
    s.replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

fn esc_prop(s: &str) -> String {
    esc_data(s).replace(':', "%3A").replace(',', "%2C")
}

pub const MAX_ANNOTATIONS: usize = 50;

/// GitHub workflow commands for new findings, on a changed line when known; `prefix` is "" or "dir/".
pub fn annotations(g: &Gate, changed: Option<&ChangedLines>, prefix: &str) -> String {
    let files = by_path(&g.report.files);
    let mut out = String::new();
    let new = g.actionable();
    for it in new.iter().take(MAX_ANNOTATIONS) {
        let f = it.finding;
        let cmd = match f.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Note => "notice",
        };
        let (start, end) = finding_range(&files, g.report.dup.as_ref(), f);
        let (line, end_line) = match anchor(changed, &f.path, start, end) {
            Some(l) => (l, l),
            None => (start, start),
        };
        let title = match it.state {
            "new" => format!("trackit {}", f.rule),
            st => format!("trackit {} ({st})", f.rule),
        };
        let msg = format!("{} [{}-{}]", f.message, start, end);
        let _ = writeln!(
            out,
            "::{cmd} file={},line={line},endLine={end_line},title={}::{}",
            esc_prop(&format!("{prefix}{}", f.path)),
            esc_prop(&title),
            esc_data(&msg)
        );
    }
    if new.len() > MAX_ANNOTATIONS {
        let _ = writeln!(
            out,
            "::notice title=trackit::{} more new or worse findings not annotated; see the job summary",
            new.len() - MAX_ANNOTATIONS
        );
    }
    out
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Totals {
    pub files: usize,
    pub functions: usize,
    pub nloc: u64,
    pub ccn_sum: u64,
    pub max_ccn: u32,
    pub over_ccn: usize,
}

impl Totals {
    pub fn of<'a>(files: impl IntoIterator<Item = &'a FileMetrics>, ccn_warn: u32) -> Self {
        let mut t = Totals::default();
        for f in files {
            t.files += 1;
            t.nloc += f.lines.code as u64;
            for x in &f.functions {
                t.functions += 1;
                t.ccn_sum += x.ccn as u64;
                t.max_ccn = t.max_ccn.max(x.ccn);
                t.over_ccn += (x.ccn >= ccn_warn) as usize;
            }
        }
        t
    }

    fn avg(&self) -> f64 {
        if self.functions == 0 {
            0.0
        } else {
            self.ccn_sum as f64 / self.functions as f64
        }
    }
}

#[derive(Default)]
pub struct Context<'a> {
    pub base: Option<&'a str>,
    pub hotspots: Vec<Hotspot>,
    pub deltas: Option<(Totals, Totals)>,
    pub ccn_warn: u32,
    pub top: usize,
}

fn md_cell(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ")
}

/// Short markdown summary for a PR comment or job summary.
pub fn markdown(g: &Gate, cx: &Context) -> String {
    let mut o = String::new();
    let verdict = if !g.complete {
        "incomplete run".to_string()
    } else if g.failing > 0 {
        format!("failed, {} blocking finding(s)", g.failing)
    } else {
        "passed".to_string()
    };
    let _ = write!(o, "### TRACKIT: {verdict}\n\n");
    if let Some(b) = cx.base {
        let _ = write!(o, "Compared with `{}`.\n\n", md_cell(b));
    }
    let counts = g.counts();
    let fixed = if counts.contains_key("fixed") {
        "fixed"
    } else {
        "absent"
    };
    let col = |k: &str| (label(k), counts.get(k).copied().unwrap_or(0));
    let mut cols = vec![col("new")];
    if counts.contains_key("worse") {
        cols.push(col("worse"));
    }
    cols.push(col(fixed));
    for (k, v) in &counts {
        if !["new", "worse", fixed, "unchanged"].contains(k) {
            cols.push((label(k), *v));
        }
    }
    cols.push(col("unchanged"));
    cols.push(("Suppressed".into(), g.report.suppressed.len()));
    let _ = writeln!(
        o,
        "| {} |",
        cols.iter()
            .map(|c| c.0.as_str())
            .collect::<Vec<_>>()
            .join(" | ")
    );
    let _ = writeln!(o, "|{}", "---:|".repeat(cols.len()));
    let _ = write!(
        o,
        "| {} |\n\n",
        cols.iter()
            .map(|c| c.1.to_string())
            .collect::<Vec<_>>()
            .join(" | ")
    );
    let new = g.actionable();
    if !new.is_empty() {
        let files = by_path(&g.report.files);
        let _ = write!(
            o,
            "**New and worse findings**\n\n| State | Severity | Rule | Location | Message |\n|---|---|---|---|---|\n"
        );
        for it in new.iter().take(cx.top) {
            let f = it.finding;
            let (s, e) = finding_range(&files, g.report.dup.as_ref(), f);
            let loc = if e > s {
                format!("{}:{s}-{e}", f.path)
            } else {
                format!("{}:{s}", f.path)
            };
            let _ = writeln!(
                o,
                "| {}{} | {} | `{}` | `{}` | {} |",
                it.state,
                if it.blocking { ", blocking" } else { "" },
                f.severity.as_str(),
                f.rule,
                md_cell(&loc),
                md_cell(&f.message)
            );
        }
        if new.len() > cx.top {
            let _ = writeln!(o, "\n{} more not shown.", new.len() - cx.top);
        }
        o.push('\n');
    }
    if !cx.hotspots.is_empty() {
        let _ = write!(
            o,
            "**Hotspots touched**\n\n| File | Score | Commits | Complexity |\n|---|---:|---:|---:|\n"
        );
        for h in cx.hotspots.iter().take(cx.top) {
            let _ = writeln!(
                o,
                "| `{}` | {:.2} | {} | {} |",
                md_cell(&h.path),
                h.score,
                h.commits,
                h.complexity
            );
        }
        o.push('\n');
    }
    if let Some((b, h)) = &cx.deltas {
        let _ = write!(
            o,
            "**Changed files** ({} at base, {} now)\n\n| Metric | Base | Now | Delta |\n|---|---:|---:|---:|\n",
            b.files, h.files
        );
        let rows: [(&str, f64, f64, bool); 5] = [
            ("Functions", b.functions as f64, h.functions as f64, false),
            ("NLOC", b.nloc as f64, h.nloc as f64, false),
            ("Avg CCN", b.avg(), h.avg(), true),
            ("Max CCN", b.max_ccn as f64, h.max_ccn as f64, false),
            (
                "Functions at CCN warn or above",
                b.over_ccn as f64,
                h.over_ccn as f64,
                false,
            ),
        ];
        for (name, x, y, frac) in rows {
            let _ = if frac {
                writeln!(o, "| {name} | {x:.2} | {y:.2} | {:+.2} |", y - x)
            } else {
                writeln!(o, "| {name} | {x} | {y} | {:+} |", y - x)
            };
        }
        o.push('\n');
    }
    if !g.report.suppressions.is_empty() {
        let used: Vec<&Suppression> = g
            .report
            .suppressions
            .iter()
            .filter(|s| s.hides > 0 || s.expired)
            .collect();
        if !used.is_empty() {
            let _ = write!(
                o,
                "<details><summary>Suppressions</summary>\n\n| Source | Rule | Hides | Reason |\n|---|---|---:|---|\n"
            );
            for s in used {
                let _ = writeln!(
                    o,
                    "| `{}` | `{}` | {} | {}{} |",
                    md_cell(&s.source),
                    md_cell(&s.rule),
                    s.hides,
                    md_cell(&s.reason),
                    if s.expired { " (expired)" } else { "" }
                );
            }
            o.push_str("\n</details>\n");
        }
    }
    o
}

/// shields.io endpoint JSON for the gate result.
pub fn badge(g: &Gate) -> Value {
    let new = g.actionable().iter().filter(|i| i.state == "new").count();
    let total = g.report.findings.len();
    let (message, color) = if !g.complete {
        ("incomplete".to_string(), "lightgrey")
    } else if g.failing > 0 {
        (format!("{} failing, {total} total", g.failing), "red")
    } else if new > 0 {
        (format!("{new} new, {total} total"), "yellow")
    } else {
        (format!("0 new, {total} total"), "brightgreen")
    };
    json!({"schemaVersion": 1, "label": "trackit", "message": message, "color": color})
}

/// Compact JSON for coding agents: only new and worse findings, each with a fix hint.
pub fn for_agent(g: &Gate, errors: &[String]) -> Value {
    let files = by_path(&g.report.files);
    let new: Vec<Value> = g
        .actionable()
        .into_iter()
        .map(|it| {
            let f = it.finding;
            let (start, end) = finding_range(&files, g.report.dup.as_ref(), f);
            let mut v = json!({
                "file": f.path,
                "line": start,
                "end_line": end,
                "rule": f.rule,
                "state": it.state,
                "severity": f.severity.as_str(),
                "blocking": it.blocking,
                "message": f.message,
                "hint": crate::rules::hint(&f.rule),
            });
            if let Some(s) = &f.symbol {
                v["symbol"] = json!(s);
            }
            if let Some(r) = f.related.first() {
                v["related"] = json!(format!("{}:{}-{}", r.path, r.start_line, r.end_line));
            }
            v
        })
        .collect();
    let mut v = json!({
        "ok": g.complete && g.failing == 0,
        "failing": g.failing,
        "new": new,
        "suppressed": g.report.suppressed.len(),
    });
    if !errors.is_empty() {
        v["errors"] = json!(errors);
    }
    v
}

fn unquote(p: &str) -> String {
    let Some(inner) = p.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return p.to_string();
    };
    let b = inner.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            let c = b[i + 1];
            if i + 3 < b.len() && b[i + 1..i + 4].iter().all(u8::is_ascii_digit) {
                let s = std::str::from_utf8(&b[i + 1..i + 4]).unwrap_or("0");
                out.push(u8::from_str_radix(s, 8).unwrap_or(b'?'));
                i += 4;
                continue;
            }
            out.push(match c {
                b'n' => b'\n',
                b't' => b'\t',
                other => other,
            });
            i += 2;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parse `git diff -U0` output into new-side changed line ranges.
pub fn parse_diff(out: &str, into: &mut ChangedLines) {
    let mut cur: Option<String> = None;
    for l in out.lines() {
        if let Some(p) = l.strip_prefix("+++ ") {
            let p = unquote(p);
            cur = p.strip_prefix("b/").map(str::to_string);
            continue;
        }
        let (Some(path), Some(h)) = (&cur, l.strip_prefix("@@ ")) else {
            continue;
        };
        let Some(plus) = h.split_whitespace().find(|w| w.starts_with('+')) else {
            continue;
        };
        let mut it = plus[1..].splitn(2, ',');
        let start: u32 = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        let n: u32 = it.next().map_or(Some(1), |s| s.parse().ok()).unwrap_or(1);
        if n > 0 && start > 0 {
            into.entry(path.clone())
                .or_default()
                .push((start, start + n - 1));
        }
    }
}

/// Lines changed since `base`'s merge base plus staged or worktree changes; untracked files count in worktree mode.
pub fn changed_lines(root: &Path, base: Option<&str>, staged: bool) -> Result<ChangedLines> {
    let flags = [
        "diff",
        "-U0",
        "--no-color",
        "--no-ext-diff",
        "--relative",
        "--no-renames",
    ];
    let diff = |extra: &[&str], m: &mut ChangedLines| -> Result<()> {
        let out = git_stdout(root, &[&flags[..], extra].concat())?;
        parse_diff(&String::from_utf8_lossy(&out), m);
        Ok(())
    };
    let mut m = ChangedLines::new();
    if let Some(b) = base {
        diff(&[&format!("{b}...HEAD")], &mut m)?;
    }
    if staged {
        diff(&["--cached", "HEAD"], &mut m)?;
    } else {
        diff(&["HEAD"], &mut m)?;
        let others = ["ls-files", "-z", "--others", "--exclude-standard"];
        for p in nul_names(&git_stdout(root, &others)?) {
            m.insert(p, vec![(1, u32::MAX)]);
        }
    }
    Ok(m)
}

/// Merge base of `base` and HEAD.
pub fn merge_base(root: &Path, base: &str) -> Result<String> {
    let out = git_stdout(root, &["merge-base", base, "HEAD"])?;
    Ok(String::from_utf8_lossy(&out).trim().to_string())
}

/// Metrics of `paths` at revision `rev`, read from the object database.
pub fn files_at(
    root: &Path,
    rev: &str,
    paths: &HashSet<String>,
    cache: &crate::cache::Cache,
) -> Result<Vec<FileMetrics>> {
    let (tsr, prefix) = crate::history::discover(root)?;
    let repo = tsr.to_thread_local();
    let (_, tree) = crate::scan::resolve(&repo, rev)?;
    let entries: Vec<_> = crate::scan::list_tree(&repo, tree)?
        .into_iter()
        .filter_map(|(p, id, lang)| {
            let rel = p.strip_prefix(prefix.as_str())?.to_string();
            paths.contains(&rel).then_some((rel, id, lang))
        })
        .collect();
    let v = crate::scan::scan_blobs(&tsr, entries, cache, false);
    Ok(crate::scan::finish(v, false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::tests::{file, finding, func};

    fn report() -> Report {
        let mut r = Report {
            files: vec![file(
                "src/a.py",
                vec![func("big", 10, 30), func("mid", 50, 16)],
            )],
            ..Default::default()
        };
        r.findings = crate::rules::evaluate(&r, &crate::rules::Thresholds::default());
        r
    }

    fn gate<'a>(r: &'a Report, states: &'a [BaselineState]) -> Gate<'a> {
        Gate {
            report: r,
            states,
            absent: &[],
            failing: 1,
            fail_on: Severity::Error,
            complete: true,
            counts: None,
            changes: None,
        }
    }

    #[test]
    fn gate_changes_drive_outputs() {
        let r = report();
        let states = vec![BaselineState::Unchanged; r.findings.len()];
        let g = Gate {
            counts: Some(vec![
                ("new", 0),
                ("worse", 1),
                ("fixed", 2),
                ("removed", 1),
                ("unchanged", 3),
            ]),
            changes: Some(vec![(1, "worse", true), (0, "better", false)]),
            ..gate(&r, &states)
        };
        let items = g.actionable();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].state, "worse");
        assert!(std::ptr::eq(items[0].finding, &r.findings[1]));
        let md = markdown(
            &g,
            &Context {
                top: 5,
                ..Default::default()
            },
        );
        assert!(
            md.contains("| New | Worse | Fixed | Removed | Unchanged | Suppressed |"),
            "{md}"
        );
        assert!(md.contains("| 0 | 1 | 2 | 1 | 3 | 0 |"), "{md}");
        assert!(md.contains("| worse, blocking |"), "{md}");
        let a = annotations(&g, None, "");
        assert_eq!(a.lines().count(), 1);
        assert!(a.contains("(worse)"));
        assert_eq!(for_agent(&g, &[])["new"][0]["state"], "worse");
        assert_eq!(
            badge(&g)["message"],
            format!("1 failing, {} total", r.findings.len())
        );
    }

    #[test]
    fn diff_parsing() {
        let d = "diff --git a/x.py b/x.py\n--- a/x.py\n+++ b/x.py\n@@ -3,0 +4,2 @@ def f\n+a\n+b\n@@ -10 +12 @@\n-x\n+y\n@@ -20,3 +23,0 @@\n\
                 diff --git a/caf.py b/caf.py\n--- /dev/null\n+++ \"b/caf\\303\\251 x.py\"\n@@ -0,0 +1 @@\n+z\n\
                 --- a/gone.py\n+++ /dev/null\n@@ -1 +0,0 @@\n";
        let mut m = ChangedLines::new();
        parse_diff(d, &mut m);
        assert_eq!(m["x.py"], [(4, 5), (12, 12)]);
        assert_eq!(m["caf\u{e9} x.py"], [(1, 1)]);
        assert_eq!(m.len(), 2);
    }

    #[test]
    fn annotation_anchor_and_escaping() {
        let r = report();
        let states = vec![BaselineState::New; r.findings.len()];
        let g = gate(&r, &states);
        let mut ch = ChangedLines::new();
        ch.insert("src/a.py".into(), vec![(1, 2), (15, 16)]);
        let a = annotations(&g, Some(&ch), "pkg/");
        let first = a.lines().next().unwrap();
        assert!(
            first.starts_with(
                "::error file=pkg/src/a.py,line=15,endLine=15,title=trackit complexity/ccn::"
            ),
            "{first}"
        );
        assert!(first.ends_with("[10-20]"));
        let none = annotations(&g, None, "");
        assert!(none.lines().next().unwrap().contains("line=10,endLine=10"));
        let unchanged = vec![BaselineState::Unchanged; r.findings.len()];
        assert!(annotations(&gate(&r, &unchanged), None, "").is_empty());
        assert_eq!(esc_data("50%\nx"), "50%25%0Ax");
        assert_eq!(esc_prop("a:b,c"), "a%3Ab%2Cc");
        assert_eq!(anchor(Some(&ch), "src/a.py", 3, 14), None);
        assert_eq!(anchor(Some(&ch), "src/a.py", 2, 30), Some(2));
    }

    #[test]
    fn markdown_badge_agent() {
        let mut r = report();
        let s = r.findings.pop().unwrap();
        r.suppressed.push(SuppressedFinding {
            finding: s,
            suppression: 0,
        });
        r.suppressions.push(Suppression {
            kind: "inline".into(),
            source: "src/a.py:9".into(),
            rule: "complexity/cognitive".into(),
            reason: "table | flat".into(),
            hides: 1,
            ..Default::default()
        });
        let mut states = vec![BaselineState::Unchanged; r.findings.len()];
        states[0] = BaselineState::New;
        let absent = [Entry::from(&finding("size/params", "b.py", None, 1, 7.0))];
        let g = Gate {
            absent: &absent,
            ..gate(&r, &states)
        };
        let md = markdown(
            &g,
            &Context {
                base: Some("origin/main"),
                deltas: Some((
                    Totals {
                        files: 1,
                        functions: 2,
                        nloc: 10,
                        ccn_sum: 4,
                        max_ccn: 3,
                        over_ccn: 0,
                    },
                    Totals {
                        files: 1,
                        functions: 3,
                        nloc: 30,
                        ccn_sum: 36,
                        max_ccn: 30,
                        over_ccn: 1,
                    },
                )),
                ccn_warn: 15,
                top: 10,
                ..Default::default()
            },
        );
        assert!(md.starts_with("### TRACKIT: failed"), "{md}");
        assert!(
            md.contains("| New | Fixed | Unchanged | Suppressed |"),
            "{md}"
        );
        assert!(
            md.contains(&format!("| 1 | 1 | {} | 1 |", states.len() - 1)),
            "{md}"
        );
        assert!(md.contains("`src/a.py:10-20`"));
        assert!(md.contains("| Avg CCN | 2.00 | 12.00 | +10.00 |"), "{md}");
        assert!(md.contains("table \\| flat"));
        let b = badge(&g);
        assert_eq!(b["schemaVersion"], 1);
        assert_eq!(b["color"], "red");
        let a = for_agent(&g, &[]);
        assert_eq!(a["ok"], false);
        assert_eq!(a["new"].as_array().unwrap().len(), 1);
        assert_eq!(a["new"][0]["end_line"], 20);
        assert_eq!(a["new"][0]["blocking"], true);
        assert!(a["new"][0]["hint"].as_str().unwrap().len() > 20);
        assert_eq!(a["suppressed"], 1);
    }
}
