use crate::model::*;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

type Lines = BTreeMap<u32, u64>;

#[derive(Debug, Clone, Default)]
struct Parsed {
    format: &'static str,
    sources: Vec<String>,
    files: Vec<(String, Lines)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FunctionCoverage {
    pub path: String,
    pub name: String,
    pub start_line: u32,
    pub covered: u32,
    pub coverable: u32,
    pub ratio: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CoverageReport {
    pub source: String,
    pub format: String,
    pub files_in_report: u32,
    pub files_matched: u32,
    pub unmatched: Vec<String>,
    pub lines_covered: u64,
    pub lines_coverable: u64,
    pub percent: f64,
    pub functions: Vec<FunctionCoverage>,
}

/// Parse an LCOV or Cobertura XML report, chosen by content.
fn parse(text: &str) -> Result<Parsed> {
    let head = text.trim_start();
    if head.starts_with('<') {
        parse_cobertura(text)
    } else {
        parse_lcov(text)
    }
}

#[derive(Default)]
struct Table {
    files: Vec<(String, Lines)>,
    index: HashMap<String, usize>,
}

impl Table {
    /// Position of `path`, appended in first-seen order.
    fn slot(&mut self, path: String) -> usize {
        *self.index.entry(path).or_insert_with_key(|p| {
            self.files.push((p.clone(), Lines::new()));
            self.files.len() - 1
        })
    }
}

/// Record `hits` for `line`, keeping the highest count seen.
fn keep_max(lines: &mut Lines, line: u32, hits: u64) {
    let e = lines.entry(line).or_insert(0);
    *e = (*e).max(hits);
}

/// Hit count text as a whole number, negatives clamped to 0.
fn hit_count(s: &str) -> Result<u64, std::num::ParseFloatError> {
    s.trim().parse::<f64>().map(|x| x.max(0.0) as u64)
}

/// LCOV tracefile: `SF:` starts a file, `DA:line,hits` records a line, `end_of_record` ends it.
fn parse_lcov(text: &str) -> Result<Parsed> {
    let mut table = Table::default();
    let mut cur: Option<usize> = None;
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if let Some(p) = line.strip_prefix("SF:") {
            cur = Some(table.slot(p.to_string()));
        } else if let Some(d) = line.strip_prefix("DA:") {
            let f = cur.with_context(|| format!("lcov line {}: DA before SF", i + 1))?;
            let mut it = d.split(',');
            let (Some(n), Some(h)) = (it.next(), it.next()) else {
                anyhow::bail!("lcov line {}: bad DA", i + 1);
            };
            let n: u32 = n
                .trim()
                .parse()
                .with_context(|| format!("lcov line {}", i + 1))?;
            let h = hit_count(h).with_context(|| format!("lcov line {}", i + 1))?;
            keep_max(&mut table.files[f].1, n, h);
        } else if line == "end_of_record" {
            cur = None;
        }
    }
    anyhow::ensure!(!table.files.is_empty(), "no SF records: not an LCOV file");
    Ok(Parsed {
        format: "lcov",
        sources: Vec::new(),
        files: table.files,
    })
}

fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// Value of attribute `name` in the tag text `tag` (between `<` and `>`).
fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let b = tag.as_bytes();
    let mut from = 0;
    while let Some(i) = tag[from..].find(name) {
        let at = from + i;
        from = at + name.len();
        if at > 0 && !b[at - 1].is_ascii_whitespace() {
            continue;
        }
        let rest = tag[from..].trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            continue;
        };
        let rest = rest.trim_start();
        let q = rest.chars().next()?;
        if q != '"' && q != '\'' {
            continue;
        }
        let end = rest[1..].find(q)?;
        return Some(&rest[1..1 + end]);
    }
    None
}

/// Parse Cobertura XML; a line listed under both a method and its class keeps the highest hit count.
fn parse_cobertura(text: &str) -> Result<Parsed> {
    let mut sources = Vec::new();
    let mut table = Table::default();
    let mut cur: Option<usize> = None;
    let mut pos = 0;
    while let Some(i) = text[pos..].find('<') {
        let start = pos + i + 1;
        let Some(j) = text[start..].find('>') else {
            break;
        };
        let tag = &text[start..start + j];
        pos = start + j + 1;
        let name_end = tag
            .find(|c: char| c.is_ascii_whitespace() || c == '/')
            .unwrap_or(tag.len());
        match &tag[..name_end] {
            "source" => {
                if let Some(k) = text[pos..].find("</source>") {
                    let s = unescape(text[pos..pos + k].trim());
                    if !s.is_empty() {
                        sources.push(s);
                    }
                }
            }
            "class" => {
                if let Some(f) = attr(tag, "filename") {
                    cur = Some(table.slot(unescape(f)));
                }
            }
            "/class" => cur = None,
            "line" => {
                if let (Some(f), Some(n), Some(h)) = (cur, attr(tag, "number"), attr(tag, "hits")) {
                    let n: u32 = n.trim().parse().context("cobertura line number")?;
                    let h = hit_count(h).context("cobertura hits")?;
                    keep_max(&mut table.files[f].1, n, h);
                }
            }
            _ => {}
        }
    }
    anyhow::ensure!(
        text.contains("<coverage"),
        "no <coverage> element: not a Cobertura file"
    );
    Ok(Parsed {
        format: "cobertura",
        sources,
        files: table.files,
    })
}

fn norm(p: &str) -> String {
    crate::history::rel(&p.replace('\\', "/")).to_string()
}

struct PathMap<'a> {
    root: String,
    known: std::collections::HashSet<&'a str>,
    by_name: HashMap<&'a str, Vec<&'a str>>,
    maps: Vec<(String, String)>,
}

impl<'a> PathMap<'a> {
    /// `maps` are `FROM=TO` prefix rewrites applied to report paths first.
    fn new(root: &Path, scanned: impl Iterator<Item = &'a str>, maps: &[String]) -> Self {
        let mut known = std::collections::HashSet::new();
        let mut by_name: HashMap<&str, Vec<&str>> = HashMap::new();
        for p in scanned {
            known.insert(p);
            by_name
                .entry(p.rsplit('/').next().unwrap_or(p))
                .or_default()
                .push(p);
        }
        let mut root = norm(&root.to_string_lossy());
        if !root.ends_with('/') {
            root.push('/');
        }
        PathMap {
            root,
            known,
            by_name,
            maps: maps
                .iter()
                .filter_map(|m| m.split_once('=').map(|(a, b)| (norm(a), norm(b))))
                .collect(),
        }
    }

    /// Scanned path named by a report path: as is, under each source root, under the scan root, then by unique suffix.
    fn resolve(&self, report_path: &str, sources: &[String]) -> Option<&'a str> {
        let mut p = norm(report_path);
        for (from, to) in &self.maps {
            if let Some(r) = p.strip_prefix(from.as_str()) {
                p = format!("{to}{r}");
                p = norm(&p);
                break;
            }
        }
        let mut cands = vec![p.clone()];
        for s in sources {
            let s = norm(s);
            let s = s.trim_end_matches('/');
            if !s.is_empty() {
                cands.push(format!("{s}/{p}"));
            }
        }
        for c in &cands {
            let rel = c.strip_prefix(self.root.as_str()).unwrap_or(c);
            let rel = rel.trim_start_matches('/');
            if let Some(&k) = self.known.get(rel) {
                return Some(k);
            }
        }
        for c in &cands {
            let name = c.rsplit('/').next().unwrap_or(c);
            let Some(list) = self.by_name.get(name) else {
                continue;
            };
            let hits: Vec<&str> = list
                .iter()
                .copied()
                .filter(|k| suffix_of(c, k) || suffix_of(k, c))
                .collect();
            if hits.len() == 1 {
                return Some(hits[0]);
            }
        }
        None
    }
}

/// True when `short` equals `long` or ends it on a `/` boundary.
fn suffix_of(long: &str, short: &str) -> bool {
    long == short
        || (long.ends_with(short) && long.as_bytes()[long.len() - short.len() - 1] == b'/')
}

/// Index of the innermost function holding `line`, ignoring the first `skip` lines of each.
pub(crate) fn innermost(funcs: &[FunctionMetrics], line: u32, skip: u32) -> Option<usize> {
    funcs
        .iter()
        .enumerate()
        .filter(|(_, f)| f.start_line + skip <= line && line <= f.end_line)
        .min_by_key(|(_, f)| f.end_line - f.start_line)
        .map(|(i, _)| i)
}

/// Read, parse and map a coverage report onto scanned files.
pub fn load(
    file: &Path,
    root: &Path,
    files: &[FileMetrics],
    maps: &[String],
) -> Result<CoverageReport> {
    let text = std::fs::read_to_string(file).with_context(|| format!("{}", file.display()))?;
    let parsed = parse(&text).with_context(|| format!("{}", file.display()))?;
    let mut r = attribute(&parsed, root, files, maps);
    r.source = file.display().to_string();
    Ok(r)
}

/// Attribute parsed coverage to the functions of `files`.
fn attribute(
    parsed: &Parsed,
    root: &Path,
    files: &[FileMetrics],
    maps: &[String],
) -> CoverageReport {
    let pm = PathMap::new(root, files.iter().map(|f| f.path.as_str()), maps);
    let by_path: HashMap<&str, &FileMetrics> = files.iter().map(|f| (f.path.as_str(), f)).collect();
    let mut r = CoverageReport {
        format: parsed.format.into(),
        files_in_report: parsed.files.len() as u32,
        ..Default::default()
    };
    let mut merged: BTreeMap<&str, Lines> = BTreeMap::new();
    for (p, lines) in &parsed.files {
        match pm.resolve(p, &parsed.sources) {
            Some(k) => {
                let m = merged.entry(k).or_default();
                for (&n, &h) in lines {
                    keep_max(m, n, h);
                }
            }
            None => {
                if r.unmatched.len() < 20 {
                    r.unmatched.push(p.clone());
                }
            }
        }
    }
    r.files_matched = merged.len() as u32;
    for (path, lines) in merged {
        let f = by_path[path];
        let mut acc = vec![(0u32, 0u32); f.functions.len()];
        for (&n, &h) in &lines {
            r.lines_coverable += 1;
            r.lines_covered += u64::from(h > 0);
            if let Some(i) = innermost(&f.functions, n, 1) {
                acc[i].1 += 1;
                acc[i].0 += u32::from(h > 0);
            }
        }
        for (g, (cov, all)) in f.functions.iter().zip(acc) {
            if all > 0 {
                r.functions.push(FunctionCoverage {
                    path: path.to_string(),
                    name: g.name.clone(),
                    start_line: g.start_line,
                    covered: cov,
                    coverable: all,
                    ratio: (f64::from(cov) / f64::from(all) * 10_000.0).round() / 10_000.0,
                });
            }
        }
    }
    r.percent = if r.lines_coverable == 0 {
        0.0
    } else {
        (r.lines_covered as f64 / r.lines_coverable as f64 * 10_000.0).round() / 100.0
    };
    r
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const LCOV: &str = "TN:\nSF:/work/repo/src/a.py\nDA:1,1\nDA:2,0\nDA:3,4\nDA:10,0\nDA:11,0\nend_of_record\nSF:other/x.py\nDA:1,1\nend_of_record\n";

    const COB: &str = r#"<?xml version="1.0" ?>
<coverage version="7.6" line-rate="0.5">
  <sources><source>/work/repo/src</source></sources>
  <packages><package name="."><classes>
    <class name="a.py" filename="a.py" line-rate="0.5">
      <methods><method name="f"><lines><line number="2" hits="3"/></lines></method></methods>
      <lines>
        <line number="1" hits="1"/>
        <line number="2" hits="0"/>
        <line hits='0' number='3'/>
      </lines>
    </class>
    <class name="b &amp; c" filename="pkg/b&amp;c.py"><lines><line number="5" hits="2"/></lines></class>
  </classes></package></packages>
</coverage>"#;

    pub(crate) fn func(name: &str, s: u32, e: u32) -> FunctionMetrics {
        FunctionMetrics {
            name: name.into(),
            start_line: s,
            end_line: e,
            ..Default::default()
        }
    }

    fn file(path: &str, functions: Vec<FunctionMetrics>) -> FileMetrics {
        FileMetrics {
            imports: Vec::new(),
            path: path.into(),
            lang: Lang::Python,
            content_hash: 0,
            lines: LineCounts::default(),
            functions,
            tokens: vec![],
        }
    }

    #[test]
    fn lcov_parses_and_maps_absolute_paths() {
        let p = parse(LCOV).unwrap();
        assert_eq!(p.format, "lcov");
        assert_eq!(p.files.len(), 2);
        assert_eq!(p.files[0].1.get(&3), Some(&4));
        let files = vec![file(
            "src/a.py",
            vec![func("outer", 1, 12), func("outer.inner", 10, 11)],
        )];
        let r = attribute(&p, Path::new("/work/repo"), &files, &[]);
        assert_eq!((r.files_matched, r.unmatched.len()), (1, 1));
        assert_eq!((r.lines_covered, r.lines_coverable), (2, 5));
        assert_eq!(r.percent, 40.0);
        let outer = &r.functions[0];
        assert_eq!(
            (outer.name.as_str(), outer.covered, outer.coverable),
            ("outer", 1, 3)
        );
        let inner = &r.functions[1];
        assert_eq!((inner.covered, inner.coverable, inner.ratio), (0, 1, 0.0));
    }

    #[test]
    fn cobertura_sources_entities_and_method_lines() {
        let p = parse(COB).unwrap();
        assert_eq!(p.format, "cobertura");
        assert_eq!(p.sources, vec!["/work/repo/src".to_string()]);
        assert_eq!(p.files[1].0, "pkg/b&c.py");
        assert_eq!(p.files[0].1.get(&2), Some(&3));
        assert_eq!(p.files[0].1.get(&3), Some(&0));
        let files = vec![
            file("src/a.py", vec![func("f", 1, 3)]),
            file("src/pkg/b&c.py", vec![func("g", 4, 6)]),
        ];
        let r = attribute(&p, Path::new("/work/repo"), &files, &[]);
        assert_eq!(r.files_matched, 2);
        assert_eq!((r.functions[0].covered, r.functions[0].coverable), (1, 2));
        assert_eq!((r.functions[1].covered, r.functions[1].coverable), (1, 1));
    }

    #[test]
    fn suffix_match_and_prefix_map() {
        let files = [file("lib/core/x.ts", vec![]), file("other/x.ts", vec![])];
        let pm = PathMap::new(Path::new("/r"), files.iter().map(|f| f.path.as_str()), &[]);
        assert_eq!(
            pm.resolve("/ci/build/lib/core/x.ts", &[]),
            Some("lib/core/x.ts")
        );
        assert_eq!(pm.resolve("x.ts", &[]), None);
        assert_eq!(pm.resolve("./other/x.ts", &[]), Some("other/x.ts"));
        assert_eq!(pm.resolve("ore/x.ts", &[]), None);
        let pm = PathMap::new(
            Path::new("/r"),
            files.iter().map(|f| f.path.as_str()),
            &["dist/=lib/".into()],
        );
        assert_eq!(pm.resolve("dist/core/x.ts", &[]), Some("lib/core/x.ts"));
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse("hello\n").is_err());
        assert!(parse("<html></html>").is_err());
        assert!(parse("DA:1,1\n").is_err());
    }
}
