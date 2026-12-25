use crate::baseline::{BaselineState, Entry};
use crate::model::*;
use crate::rules::RULES;
use anyhow::Context as _;
use serde::Serialize;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;

pub const SARIF_SCHEMA: &str = "https://json.schemastore.org/sarif-2.1.0.json";

/// Writer for `path`; "-" is stdout.
pub fn sink(path: &Path) -> std::io::Result<Box<dyn std::io::Write>> {
    Ok(if path.as_os_str() == "-" {
        Box::new(std::io::stdout().lock())
    } else {
        Box::new(std::fs::File::create(path)?)
    })
}

/// Write any serializable value as JSON, pretty or compact; "-" writes to stdout.
pub fn write_json<T: serde::Serialize>(v: &T, path: &Path, pretty: bool) -> anyhow::Result<()> {
    let mut w = std::io::BufWriter::with_capacity(1 << 16, sink(path)?);
    serialize_into(&mut w, v, pretty.then_some(0))?;
    w.write_all(b"\n")?;
    w.flush()?;
    Ok(())
}

const PAD: [u8; 129] = {
    let mut p = [b' '; 129];
    p[0] = b'\n';
    p
};

struct Pretty {
    level: usize,
    has_value: bool,
}

impl Pretty {
    fn at(level: usize) -> Self {
        Pretty {
            level,
            has_value: false,
        }
    }

    fn newline<W: ?Sized + std::io::Write>(&self, w: &mut W, comma: bool) -> std::io::Result<()> {
        if comma {
            w.write_all(b",")?;
        }
        let n = 2 * self.level;
        if n < PAD.len() {
            return w.write_all(&PAD[..n + 1]);
        }
        w.write_all(b"\n")?;
        for _ in 0..self.level {
            w.write_all(b"  ")?;
        }
        Ok(())
    }
}

impl serde_json::ser::Formatter for Pretty {
    #[inline]
    fn begin_array<W: ?Sized + std::io::Write>(&mut self, w: &mut W) -> std::io::Result<()> {
        self.level += 1;
        self.has_value = false;
        w.write_all(b"[")
    }

    #[inline]
    fn end_array<W: ?Sized + std::io::Write>(&mut self, w: &mut W) -> std::io::Result<()> {
        self.level -= 1;
        if self.has_value {
            self.newline(w, false)?;
        }
        w.write_all(b"]")
    }

    #[inline]
    fn begin_array_value<W: ?Sized + std::io::Write>(
        &mut self,
        w: &mut W,
        first: bool,
    ) -> std::io::Result<()> {
        self.newline(w, !first)
    }

    #[inline]
    fn end_array_value<W: ?Sized + std::io::Write>(&mut self, _w: &mut W) -> std::io::Result<()> {
        self.has_value = true;
        Ok(())
    }

    #[inline]
    fn begin_object<W: ?Sized + std::io::Write>(&mut self, w: &mut W) -> std::io::Result<()> {
        self.level += 1;
        self.has_value = false;
        w.write_all(b"{")
    }

    #[inline]
    fn end_object<W: ?Sized + std::io::Write>(&mut self, w: &mut W) -> std::io::Result<()> {
        self.level -= 1;
        if self.has_value {
            self.newline(w, false)?;
        }
        w.write_all(b"}")
    }

    #[inline]
    fn begin_object_key<W: ?Sized + std::io::Write>(
        &mut self,
        w: &mut W,
        first: bool,
    ) -> std::io::Result<()> {
        self.newline(w, !first)
    }

    #[inline]
    fn begin_object_value<W: ?Sized + std::io::Write>(&mut self, w: &mut W) -> std::io::Result<()> {
        w.write_all(b": ")
    }

    #[inline]
    fn end_object_value<W: ?Sized + std::io::Write>(&mut self, _w: &mut W) -> std::io::Result<()> {
        self.has_value = true;
        Ok(())
    }
}

fn serialize_into<T: serde::Serialize + ?Sized, W: std::io::Write>(
    w: W,
    v: &T,
    pretty: Option<usize>,
) -> serde_json::Result<()> {
    match pretty {
        Some(level) => v.serialize(&mut serde_json::Serializer::with_formatter(
            w,
            Pretty::at(level),
        )),
        None => v.serialize(&mut serde_json::Serializer::new(w)),
    }
}

/// Like `write_json`, byte for byte, but render the large `files` and `findings` arrays in parallel.
pub fn write_report(report: &mut Report, path: &Path, pretty: bool) -> anyhow::Result<()> {
    let files = std::mem::take(&mut report.files);
    let findings = std::mem::take(&mut report.findings);
    let (head, (f, g)) = rayon::join(
        || to_vec(report, pretty),
        || {
            rayon::join(
                || render_array(&files, pretty),
                || render_array(&findings, pretty),
            )
        },
    );
    report.files = files;
    report.findings = findings;
    let mut head = head?;
    head.push(b'\n');
    let mut parts: Vec<&[u8]> = Vec::with_capacity(5);
    let mut at = 0;
    let mut spans = [
        (top_value(&head, b"files"), f?),
        (top_value(&head, b"findings"), g?),
    ];
    spans.sort_by_key(|s| s.0);
    for (pos, arr) in &spans {
        let pos = pos.context("report layout changed")?;
        parts.push(&head[at..pos]);
        parts.push(arr);
        at = pos + 2;
    }
    parts.push(&head[at..]);
    let mut w = sink(path)?;
    for p in &parts {
        w.write_all(p)?;
    }
    w.flush()?;
    Ok(())
}

fn to_vec<T: serde::Serialize>(v: &T, pretty: bool) -> serde_json::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(1 << 16);
    serialize_into(&mut out, v, pretty.then_some(0))?;
    Ok(out)
}

/// JSON array of `items` as it appears as a top-level field value of a pretty or compact document.
fn render_array<T: serde::Serialize + Sync>(
    items: &[T],
    pretty: bool,
) -> serde_json::Result<Vec<u8>> {
    use rayon::prelude::*;
    if items.is_empty() {
        return Ok(b"[]".to_vec());
    }
    let chunks: Vec<Vec<u8>> = items
        .par_chunks(64)
        .map(|chunk| {
            let mut out = Vec::with_capacity(chunk.len() * 512);
            for item in chunk {
                out.extend_from_slice(if pretty { b",\n    " } else { b"," });
                serialize_into(&mut out, item, pretty.then_some(2))?;
            }
            Ok(out)
        })
        .collect::<serde_json::Result<_>>()?;
    let mut out = Vec::with_capacity(chunks.iter().map(Vec::len).sum::<usize>() + 8);
    out.push(b'[');
    for (i, c) in chunks.iter().enumerate() {
        out.extend_from_slice(if i == 0 { &c[1..] } else { c });
    }
    out.extend_from_slice(if pretty { b"\n  ]" } else { b"]" });
    Ok(out)
}

/// Offset of the value of top-level object key `key`, when that value is `[]`.
fn top_value(doc: &[u8], key: &[u8]) -> Option<usize> {
    let (mut depth, mut in_str, mut esc) = (0usize, false, false);
    let mut i = 0;
    while i < doc.len() {
        let b = doc[i];
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
        } else {
            match b {
                b'{' | b'[' => depth += 1,
                b'}' | b']' => depth = depth.saturating_sub(1),
                b'"' => {
                    let end = i + 1 + key.len();
                    if depth == 1 && doc.get(i + 1..end) == Some(key) && doc.get(end) == Some(&b'"')
                    {
                        let mut j = end + 1;
                        while matches!(doc.get(j), Some(b' ' | b':')) {
                            j += 1;
                        }
                        return (doc.get(j..j + 2) == Some(b"[]")).then_some(j);
                    }
                    in_str = true;
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

fn uri(path: &str) -> String {
    let mut o = String::with_capacity(path.len());
    for &b in path.as_bytes() {
        match b {
            b'\\' | b'/' => o.push('/'),
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                o.push(b as char)
            }
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

#[derive(Serialize)]
struct Text<'a> {
    text: &'a str,
}

#[derive(Serialize)]
struct ArtifactLocation {
    uri: String,
    #[serde(rename = "uriBaseId")]
    uri_base_id: &'static str,
}

#[derive(Serialize)]
struct Region {
    #[serde(rename = "endLine", skip_serializing_if = "Option::is_none")]
    end_line: Option<u32>,
    #[serde(rename = "startLine")]
    start_line: u32,
}

#[derive(Serialize)]
struct PhysicalLocation {
    #[serde(rename = "artifactLocation")]
    artifact_location: ArtifactLocation,
    region: Region,
}

#[derive(Serialize)]
struct Location {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<Text<'static>>,
    #[serde(rename = "physicalLocation")]
    physical_location: PhysicalLocation,
}

#[derive(Serialize)]
struct Fingerprints<'a> {
    #[serde(rename = "primaryLocationLineHash")]
    primary: String,
    #[serde(rename = "trackit/v1")]
    v1: &'a str,
}

#[derive(Serialize)]
struct ResultProps<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    symbol: Option<&'a str>,
    value: f64,
}

#[derive(Serialize)]
struct SarifResult<'a> {
    #[serde(rename = "baselineState", skip_serializing_if = "Option::is_none")]
    baseline_state: Option<&'static str>,
    level: &'static str,
    locations: [Location; 1],
    message: Text<'a>,
    #[serde(rename = "partialFingerprints")]
    partial_fingerprints: Fingerprints<'a>,
    properties: ResultProps<'a>,
    #[serde(rename = "relatedLocations", skip_serializing_if = "Vec::is_empty")]
    related_locations: Vec<Location>,
    #[serde(rename = "ruleId")]
    rule_id: &'a str,
    #[serde(rename = "ruleIndex", skip_serializing_if = "Option::is_none")]
    rule_index: Option<usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    suppressions: Vec<SarifSuppression<'a>>,
}

#[derive(Serialize)]
struct SuppressionProps<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    author: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expires: Option<&'a str>,
    source: &'a str,
}

#[derive(Serialize)]
struct SarifSuppression<'a> {
    justification: &'a str,
    kind: &'static str,
    properties: SuppressionProps<'a>,
    status: &'static str,
}

#[derive(Serialize)]
struct RuleProps {
    precision: &'static str,
    #[serde(rename = "problem.severity")]
    problem_severity: &'static str,
    tags: [&'static str; 2],
}

#[derive(Serialize)]
struct AutomationDetails {
    id: &'static str,
}

#[derive(Serialize)]
struct LevelConf {
    level: &'static str,
}

#[derive(Serialize)]
struct Rule {
    #[serde(rename = "defaultConfiguration")]
    default_configuration: LevelConf,
    #[serde(rename = "fullDescription")]
    full_description: Text<'static>,
    id: &'static str,
    name: &'static str,
    properties: RuleProps,
    #[serde(rename = "shortDescription")]
    short_description: Text<'static>,
}

#[derive(Serialize)]
struct Driver<'a> {
    #[serde(rename = "informationUri")]
    information_uri: &'static str,
    name: &'static str,
    rules: Vec<Rule>,
    #[serde(rename = "semanticVersion")]
    semantic_version: &'static str,
    version: &'a str,
}

#[derive(Serialize)]
struct Tool<'a> {
    driver: Driver<'a>,
}

#[derive(Serialize)]
struct Invocation {
    #[serde(rename = "executionSuccessful")]
    execution_successful: bool,
}

#[derive(Serialize)]
struct Uri {
    uri: &'static str,
}

#[derive(Serialize)]
struct BaseIds {
    #[serde(rename = "%SRCROOT%")]
    srcroot: Uri,
}

#[derive(Serialize)]
struct RunProps<'a> {
    commit: &'a str,
}

#[derive(Serialize)]
struct SarifRun<'a> {
    #[serde(rename = "automationDetails")]
    automation_details: AutomationDetails,
    #[serde(rename = "columnKind")]
    column_kind: &'static str,
    invocations: [Invocation; 1],
    #[serde(rename = "originalUriBaseIds")]
    original_uri_base_ids: BaseIds,
    #[serde(skip_serializing_if = "Option::is_none")]
    properties: Option<RunProps<'a>>,
    results: Vec<SarifResult<'a>>,
    tool: Tool<'a>,
}

#[derive(Serialize)]
struct SarifLog<'a> {
    #[serde(rename = "$schema")]
    schema: &'static str,
    runs: [SarifRun<'a>; 1],
    version: &'static str,
}

fn location(path: &str, start: u32, end: Option<u32>, id: Option<usize>) -> Location {
    let start = start.max(1);
    Location {
        id,
        message: None,
        physical_location: PhysicalLocation {
            artifact_location: ArtifactLocation {
                uri: uri(path),
                uri_base_id: "%SRCROOT%",
            },
            region: Region {
                end_line: end.map(|e| e.max(start)),
                start_line: start,
            },
        },
    }
}

fn rule_index(id: &str) -> Option<usize> {
    RULES.iter().position(|r| r.id == id)
}

fn result<'a>(
    f: &'a Finding,
    state: Option<BaselineState>,
    seen: &mut HashMap<&'a str, usize>,
) -> SarifResult<'a> {
    let n = seen.entry(f.fingerprint.as_str()).or_insert(0);
    *n += 1;
    let primary = format!("{}:{}", f.fingerprint, n);
    SarifResult {
        baseline_state: state.map(BaselineState::as_str),
        level: f.severity.as_str(),
        locations: [location(&f.path, f.line, None, None)],
        message: Text { text: &f.message },
        partial_fingerprints: Fingerprints {
            primary,
            v1: &f.fingerprint,
        },
        properties: ResultProps {
            symbol: f.symbol.as_deref(),
            value: f.value,
        },
        related_locations: f
            .related
            .iter()
            .enumerate()
            .map(|(i, s)| Location {
                message: (f.rule == "duplication/clone").then_some(Text {
                    text: "duplicate copy",
                }),
                ..location(&s.path, s.start_line, Some(s.end_line), Some(i))
            })
            .collect(),
        rule_id: &f.rule,
        rule_index: rule_index(&f.rule),
        suppressions: Vec::new(),
    }
}

/// GitHub code scanning rule metadata: `problem.severity`, `precision`, `tags`.
fn rule_props(id: &'static str) -> RuleProps {
    let (problem_severity, precision) = match id {
        "history/hotspot" => ("recommendation", "medium"),
        "duplication/clone" => ("warning", "high"),
        id if id.starts_with("smell/") || id.starts_with("test/") => ("warning", "high"),
        _ => ("warning", "very-high"),
    };
    RuleProps {
        precision,
        problem_severity,
        tags: ["maintainability", id.split('/').next().unwrap_or("quality")],
    }
}

fn sarif_suppression(s: &Suppression) -> SarifSuppression<'_> {
    SarifSuppression {
        justification: &s.reason,
        kind: if s.kind == "inline" {
            "inSource"
        } else {
            "external"
        },
        properties: SuppressionProps {
            author: s.author.as_deref(),
            expires: s.expires.as_deref(),
            source: &s.source,
        },
        status: "accepted",
    }
}

fn build_sarif<'a>(
    report: &'a Report,
    states: Option<&[BaselineState]>,
    absent: &'a [Finding],
    complete: bool,
) -> SarifLog<'a> {
    let rules: Vec<Rule> = RULES
        .iter()
        .map(|r| Rule {
            default_configuration: LevelConf {
                level: if r.id == "history/hotspot" {
                    "note"
                } else {
                    "warning"
                },
            },
            full_description: Text {
                text: r.description,
            },
            id: r.id,
            name: r.name,
            properties: rule_props(r.id),
            short_description: Text {
                text: r.description,
            },
        })
        .collect();
    let state = |i: usize| states.map(|v| v.get(i).copied().unwrap_or(BaselineState::New));
    let mut seen = HashMap::new();
    let mut results: Vec<SarifResult> = report
        .findings
        .iter()
        .enumerate()
        .map(|(i, f)| result(f, state(i), &mut seen))
        .collect();
    results.extend(
        absent
            .iter()
            .map(|f| result(f, Some(BaselineState::Absent), &mut seen)),
    );
    for s in &report.suppressed {
        let mut res = result(&s.finding, None, &mut seen);
        if let Some(sup) = report.suppressions.get(s.suppression) {
            res.suppressions.push(sarif_suppression(sup));
        }
        results.push(res);
    }
    SarifLog {
        schema: SARIF_SCHEMA,
        runs: [SarifRun {
            automation_details: AutomationDetails { id: "trackit/" },
            column_kind: "unicodeCodePoints",
            invocations: [Invocation {
                execution_successful: complete,
            }],
            original_uri_base_ids: BaseIds {
                srcroot: Uri { uri: "./" },
            },
            properties: report.commit.as_deref().map(|commit| RunProps { commit }),
            results,
            tool: Tool {
                driver: Driver {
                    information_uri: "https://github.com/jaywyawhare/trackit",
                    name: "trackit",
                    rules,
                    semantic_version: env!("CARGO_PKG_VERSION"),
                    version: &report.tool_version,
                },
            },
        }],
        version: "2.1.0",
    }
}

fn absent_findings(absent: &[Entry]) -> Vec<Finding> {
    absent
        .iter()
        .map(|e| Finding {
            rule: e.rule.clone(),
            severity: e.severity,
            path: e.path.clone(),
            line: 1,
            symbol: e.symbol.clone(),
            message: format!(
                "resolved: {} {}",
                e.rule,
                e.symbol.as_deref().unwrap_or(&e.path)
            ),
            value: 0.0,
            fingerprint: e.fingerprint.clone(),
            related: vec![],
        })
        .collect()
}

/// Write a SARIF 2.1.0 log to `path` ("-" for stdout) without building a `Value` tree.
pub fn write_sarif(
    report: &Report,
    states: Option<&[BaselineState]>,
    absent: &[Entry],
    complete: bool,
    path: &Path,
    pretty: bool,
) -> anyhow::Result<()> {
    let absent = absent_findings(absent);
    write_json(
        &build_sarif(report, states, &absent, complete),
        path,
        pretty,
    )
}

fn trunc(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut o: String = s.chars().take(n.saturating_sub(1)).collect();
        o.push('~');
        o
    }
}

/// Render a compact human summary: metrics, top findings, hotspots, trend, timings.
pub fn human(report: &Report, states: Option<&[BaselineState]>, top: usize) -> String {
    let mut o = String::new();
    let funcs: Vec<&FunctionMetrics> = report.files.iter().flat_map(|f| &f.functions).collect();
    let nloc: u64 = report.files.iter().map(|f| f.lines.code as u64).sum();
    let avg_ccn = if funcs.is_empty() {
        0.0
    } else {
        funcs.iter().map(|f| f.ccn as f64).sum::<f64>() / funcs.len() as f64
    };
    let max_ccn = funcs.iter().map(|f| f.ccn).max().unwrap_or(0);
    let _ = write!(o, "trackit {}", report.tool_version);
    if let Some(c) = &report.commit {
        let _ = write!(o, " @ {}", &c[..c.len().min(12)]);
    }
    let _ = writeln!(o);
    if !report.files.is_empty() {
        let _ = writeln!(
            o,
            "files {}  functions {}  nloc {}  avg ccn {:.2}  max ccn {}",
            report.files.len(),
            funcs.len(),
            nloc,
            avg_ccn,
            max_ccn
        );
    }
    if let Some(d) = &report.dup {
        let _ = writeln!(
            o,
            "duplication {:.2}% ({} of {} lines, {} clone pairs)",
            d.percent,
            d.duplicated_lines,
            d.total_lines,
            d.pairs.len()
        );
    }
    if let Some(h) = &report.history {
        let _ = writeln!(
            o,
            "history {} commits, {} files, {} coupled pairs",
            h.commits_scanned,
            h.files.len(),
            h.coupling.len()
        );
        o.push_str(&crate::history::human(h, top));
    }
    if let Some(h) = &report.health {
        o.push_str(&crate::health::summary(h));
    }
    if !report.findings.is_empty() {
        let mut by = [0usize; 3];
        for f in &report.findings {
            by[f.severity as usize] += 1;
        }
        let _ = write!(
            o,
            "\nfindings: {} error, {} warning, {} note",
            by[2], by[1], by[0]
        );
        if let Some(m) = states {
            let new = (0..report.findings.len())
                .filter(|&i| m.get(i) != Some(&BaselineState::Unchanged))
                .count();
            let _ = write!(o, " ({new} new)");
        }
        let _ = writeln!(o);
        for (i, f) in report.findings.iter().take(top).enumerate() {
            let loc = format!("{}:{}", f.path, f.line);
            let st = match states.and_then(|m| m.get(i)) {
                Some(BaselineState::New) => "new ",
                Some(_) => "    ",
                None => "",
            };
            let _ = writeln!(
                o,
                "  {st}{:<7} {:<22} {:<40} {}",
                f.severity.as_str(),
                f.rule,
                trunc(&loc, 40),
                trunc(&f.message, 70)
            );
        }
        if report.findings.len() > top {
            let _ = writeln!(o, "  ... {} more", report.findings.len() - top);
        }
    }
    if !report.suppressions.is_empty() {
        let expired = report.suppressions.iter().filter(|s| s.expired).count();
        let _ = writeln!(
            o,
            "\nsuppressed: {} findings by {} suppressions{}",
            report.suppressed.len(),
            report.suppressions.len(),
            if expired > 0 {
                format!(" ({expired} expired)")
            } else {
                String::new()
            }
        );
        let mut by: Vec<&Suppression> = report.suppressions.iter().collect();
        by.sort_by_key(|s| std::cmp::Reverse(s.hides));
        for s in by.into_iter().take(top) {
            let _ = writeln!(
                o,
                "  {:>4}  {:<40} {:<22} {}{}",
                s.hides,
                trunc(&s.source, 40),
                trunc(&s.rule, 22),
                trunc(&s.reason, 50),
                if s.expired { " (expired)" } else { "" }
            );
        }
    }
    if !report.hotspots.is_empty() {
        let _ = writeln!(o, "\nhotspots:");
        let _ = writeln!(
            o,
            "  {:>8} {:>7} {:>6} {:>6}  path",
            "score", "commits", "cmplx", "nloc"
        );
        for h in report.hotspots.iter().take(top) {
            let _ = writeln!(
                o,
                "  {:>8.2} {:>7} {:>6} {:>6}  {}",
                h.score, h.commits, h.complexity, h.nloc, h.path
            );
        }
    }
    if let Some(t) = &report.targets {
        o.push_str(&crate::targets::summary(t, top));
    }
    if let (Some(first), Some(last)) = (report.trend.first(), report.trend.last()) {
        let _ = writeln!(o, "\ntrend: {} snapshots", report.trend.len());
        let _ = writeln!(
            o,
            "  {:<10} {:>8} {:>6} {:>8} {:>8} {:>6}",
            "commit", "nloc", "funcs", "avg_ccn", "max_ccn", "dup%"
        );
        let rows: Vec<&Snapshot> = if report.trend.len() <= 6 {
            report.trend.iter().collect()
        } else {
            let n = report.trend.len();
            (0..6).map(|i| &report.trend[i * (n - 1) / 5]).collect()
        };
        for s in rows {
            let _ = writeln!(
                o,
                "  {:<10} {:>8} {:>6} {:>8.2} {:>8} {:>6.2}",
                &s.commit[..s.commit.len().min(10)],
                s.nloc,
                s.functions,
                s.avg_ccn,
                s.max_ccn,
                s.dup_percent
            );
        }
        let _ = writeln!(
            o,
            "  delta nloc {:+}  avg_ccn {:+.2}  dup% {:+.2}",
            last.nloc as i64 - first.nloc as i64,
            last.avg_ccn - first.avg_ccn,
            last.dup_percent - first.dup_percent
        );
    }
    if !report.timings_ms.is_empty() {
        let parts: Vec<String> = report
            .timings_ms
            .iter()
            .map(|(k, v)| format!("{k} {v}ms"))
            .collect();
        let _ = writeln!(o, "\ntimings: {}", parts.join("  "));
    }
    o
}

/// Write trend snapshots as CSV.
pub fn write_trend_csv(trend: &[Snapshot], path: &Path) -> anyhow::Result<()> {
    let mut s = String::from(
        "commit,time,files,nloc,functions,avg_ccn,max_ccn,ccn_over_20,avg_cognitive,dup_percent,cache_hits,cache_misses\n",
    );
    for t in trend {
        let _ = writeln!(
            s,
            "{},{},{},{},{},{:.4},{},{},{:.4},{:.4},{},{}",
            t.commit,
            t.time,
            t.files,
            t.nloc,
            t.functions,
            t.avg_ccn,
            t.max_ccn,
            t.ccn_over_20,
            t.avg_cognitive,
            t.dup_percent,
            t.cache_hits,
            t.cache_misses
        );
    }
    std::fs::write(path, s)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::tests::{finding, span};
    use crate::rules::{Thresholds, evaluate};

    fn sarif(
        r: &Report,
        states: Option<&[BaselineState]>,
        absent: &[Entry],
        complete: bool,
    ) -> serde_json::Value {
        let absent = absent_findings(absent);
        serde_json::to_value(build_sarif(r, states, &absent, complete)).unwrap()
    }

    fn resolved(severity: Severity, symbol: Option<&str>) -> Entry {
        let mut f = finding("size/params", "gone.py", symbol, 1, 1.0);
        f.severity = severity;
        f.fingerprint = "00000000deadbeef".into();
        Entry::from(&f)
    }

    fn report() -> Report {
        let mut r = crate::rules::tests::sample();
        r.files
            .push(crate::rules::tests::file("dir with space/b.py", vec![]));
        r.dup = Some(DupReport {
            duplicated_lines: 20,
            total_lines: 100,
            percent: 20.0,
            pairs: vec![ClonePair {
                a: span("a.py", 1, 20),
                b: span("dir with space/b.py", 3, 22),
                tokens: 150,
            }],
        });
        r.hotspots = vec![Hotspot {
            path: "a.py".into(),
            score: 9.5,
            commits: 12,
            complexity: 48,
            nloc: 50,
        }];
        r.findings = evaluate(&r, &Thresholds::default());
        r.timings_ms = vec![("scan".into(), 12), ("total".into(), 20)];
        r
    }

    #[test]
    fn sarif_structure() {
        let r = report();
        let mut states = vec![BaselineState::New; r.findings.len()];
        states[0] = BaselineState::Unchanged;
        let absent = [resolved(Severity::Warning, Some("g"))];
        let v = sarif(&r, Some(&states), &absent, true);
        assert_eq!(v["version"], "2.1.0");
        assert_eq!(v["$schema"], SARIF_SCHEMA);
        let runs = v["runs"].as_array().unwrap();
        assert_eq!(runs.len(), 1);
        let driver = &runs[0]["tool"]["driver"];
        assert_eq!(driver["name"], "trackit");
        let rules = driver["rules"].as_array().unwrap();
        assert_eq!(rules.len(), RULES.len());
        for rule in rules {
            assert!(rule["id"].is_string());
            assert!(rule["shortDescription"]["text"].is_string());
        }
        let results = runs[0]["results"].as_array().unwrap();
        assert_eq!(results.len(), r.findings.len() + 1);
        for res in results {
            let id = res["ruleId"].as_str().unwrap();
            let idx = res["ruleIndex"].as_u64().unwrap() as usize;
            assert_eq!(rules[idx]["id"], id);
            assert!(["error", "warning", "note"].contains(&res["level"].as_str().unwrap()));
            assert!(res["message"]["text"].is_string());
            let pl = &res["locations"][0]["physicalLocation"];
            assert!(pl["artifactLocation"]["uri"].is_string());
            assert!(pl["region"]["startLine"].as_u64().unwrap() >= 1);
            assert_eq!(
                res["partialFingerprints"]["trackit/v1"]
                    .as_str()
                    .unwrap()
                    .len(),
                16
            );
            assert!(
                ["new", "unchanged", "absent"].contains(&res["baselineState"].as_str().unwrap())
            );
        }
        assert_eq!(results[0]["baselineState"], "unchanged");
        assert_eq!(results.last().unwrap()["baselineState"], "absent");
        let clone = results
            .iter()
            .find(|x| x["ruleId"] == "duplication/clone")
            .unwrap();
        assert_eq!(
            clone["relatedLocations"][0]["physicalLocation"]["artifactLocation"]["uri"],
            "dir%20with%20space/b.py"
        );
        assert!(
            sarif(&r, None, &[], false)["runs"][0]["results"][0]
                .get("baselineState")
                .is_none()
        );
    }

    #[test]
    fn uri_percent_encodes_reserved_and_non_ascii() {
        assert_eq!(uri("app/[id]/page.tsx"), "app/%5Bid%5D/page.tsx");
        assert_eq!(
            uri("src\\caf\u{e9} x/a~b_c-1.py"),
            "src/caf%C3%A9%20x/a~b_c-1.py"
        );
        assert_eq!(uri("a#b?c%d"), "a%23b%3Fc%25d");
    }

    #[test]
    fn human_has_sections() {
        let r = report();
        let s = human(&r, None, 5);
        for needle in [
            "findings:",
            "complexity/ccn",
            "hotspots:",
            "duplication 20.00%",
            "timings: scan 12ms",
        ] {
            assert!(s.contains(needle), "missing {needle} in\n{s}");
        }
    }

    #[test]
    fn json_roundtrip() {
        let r = report();
        let dir = std::env::temp_dir().join(format!("trackit-out-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("r.json");
        write_json(&r, &p, false).unwrap();
        let back: Report = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
        assert_eq!(back.findings.len(), r.findings.len());
        std::fs::remove_file(&p).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }

    fn out_dir() -> std::path::PathBuf {
        let d = Path::new(env!("CARGO_MANIFEST_DIR")).join("bench/out/output-test");
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn report_writer_matches_serde_json() {
        let mut full = report();
        full.files[0].tokens = vec![(1, 2)];
        full.commit = Some("abc\"files\":[]".into());
        full.history = Some(HistoryReport::default());
        let mut many = full.clone();
        many.files = (0..300)
            .map(|i| crate::rules::tests::file(&format!("d/f{i}.py"), vec![]))
            .collect();
        many.findings = evaluate(&many, &Thresholds::default());
        let p = out_dir().join("report.json");
        for mut r in [full, many, Report::default()] {
            for pretty in [true, false] {
                write_report(&mut r, &p, pretty).unwrap();
                let got = std::fs::read(&p).unwrap();
                let mut want = if pretty {
                    serde_json::to_vec_pretty(&r).unwrap()
                } else {
                    serde_json::to_vec(&r).unwrap()
                };
                want.push(b'\n');
                assert_eq!(
                    String::from_utf8(got).unwrap(),
                    String::from_utf8(want).unwrap()
                );
            }
        }
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn typed_sarif_matches_value_order() {
        let r = report();
        let absent = [resolved(Severity::Note, None)];
        let states = vec![BaselineState::Unchanged; r.findings.len()];
        let p = out_dir().join("log.sarif");
        write_sarif(&r, Some(&states), &absent, true, &p, true).unwrap();
        let got = std::fs::read_to_string(&p).unwrap();
        let v = sarif(&r, Some(&states), &absent, true);
        assert_eq!(got, serde_json::to_string_pretty(&v).unwrap() + "\n");
        std::fs::remove_file(&p).unwrap();
    }
}
