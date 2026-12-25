use crate::cache::{Cache, atomic_write};
use crate::model::*;
use crate::policy::{Source, path_set, rule_matcher};
use anyhow::{Context, bail};
use chrono::NaiveDate;
use globset::{GlobMatcher, GlobSet};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

pub const FILE: &str = ".trackit-suppress.toml";
const MARK: &[u8] = b"trackit-ignore";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    rule: String,
    path: String,
    #[serde(default)]
    symbol: Option<String>,
    reason: String,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    expires: Option<toml::Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Doc {
    #[serde(default)]
    suppress: Vec<Entry>,
}

struct Matcher {
    rule: GlobMatcher,
    path: GlobSet,
    symbol: Option<GlobMatcher>,
    active: bool,
}

#[derive(Default)]
pub struct Suppressions {
    file: Vec<(Matcher, Suppression)>,
    warnings: Vec<String>,
}

fn parse_date(s: &str, at: &str) -> anyhow::Result<NaiveDate> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .ok()
        .filter(|_| s.len() == 10)
        .with_context(|| format!("{at}: invalid expires date {s:?}, use YYYY-MM-DD"))
}

impl Suppressions {
    /// Read `root/.trackit-suppress.toml`; empty when absent. Bad entries are errors.
    pub fn load(root: &Path, today: NaiveDate) -> anyhow::Result<Self> {
        match std::fs::read_to_string(root.join(FILE)) {
            Ok(s) => Self::parse(&s, today).with_context(|| FILE.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(anyhow::Error::from(e).context(FILE)),
        }
    }

    pub fn parse(s: &str, today: NaiveDate) -> anyhow::Result<Self> {
        let doc: Doc = toml::from_str(s)?;
        let mut out = Suppressions::default();
        for (i, e) in doc.suppress.into_iter().enumerate() {
            let at = format!("suppress[{i}]");
            if e.reason.trim().is_empty() {
                bail!("{at}: reason must not be empty");
            }
            let expires = match e.expires {
                None => None,
                Some(toml::Value::String(s)) => Some((parse_date(&s, &at)?, s)),
                Some(toml::Value::Datetime(d)) => {
                    let s = d.to_string();
                    Some((parse_date(&s, &at)?, s))
                }
                Some(v) => bail!("{at}: invalid expires {v}, use YYYY-MM-DD"),
            };
            let expired = expires.as_ref().is_some_and(|(d, _)| *d < today);
            let source = format!("{FILE}#{}", i + 1);
            if expired {
                out.warnings.push(format!(
                    "{source}: suppression of {} in {} expired on {}; its findings are active again",
                    e.rule,
                    e.path,
                    expires.as_ref().unwrap().1
                ));
            }
            let m = Matcher {
                rule: rule_matcher(&e.rule).with_context(|| at.clone())?,
                path: path_set(&[&e.path]).with_context(|| at.clone())?,
                symbol: e
                    .symbol
                    .as_deref()
                    .map(|s| globset::Glob::new(s).map(|g| g.compile_matcher()))
                    .transpose()
                    .with_context(|| at.clone())?,
                active: !expired,
            };
            out.file.push((
                m,
                Suppression {
                    kind: "file".into(),
                    source,
                    rule: e.rule,
                    path: e.path,
                    symbol: e.symbol,
                    reason: e.reason,
                    author: e.author,
                    expires: expires.map(|e| e.1),
                    expired,
                    hides: 0,
                },
            ));
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Directive {
    pub line: u32,
    pub to: u32,
    pub rules: Vec<String>,
    pub reason: String,
    pub expires: Option<String>,
    pub problem: Option<String>,
}

#[derive(Clone, Copy)]
enum Syntax {
    Hash,
    Slash,
    Spec(&'static crate::langs::Comment),
}

fn syntax(path: &str) -> Syntax {
    match crate::lang::detect(path) {
        Some(Lang::Python) => Syntax::Hash,
        Some(l) => crate::langs::spec(l).map_or(Syntax::Slash, |s| Syntax::Spec(&s.comment)),
        None => Syntax::Slash,
    }
}

/// Comment-only, decorator or attribute line: may sit between a directive and its target.
fn is_preamble(line: &str, syn: Syntax) -> bool {
    let t = line.trim_start();
    if t.is_empty() {
        return false;
    }
    match syn {
        Syntax::Hash => t.starts_with('#') || t.starts_with('@'),
        Syntax::Spec(c) => c
            .line
            .iter()
            .chain(c.block)
            .chain(c.preamble)
            .any(|m| t.starts_with(m)),
        Syntax::Slash => {
            t.starts_with("//")
                || t.starts_with("/*")
                || t.starts_with('*')
                || t.starts_with('@')
                || t.starts_with("#[")
                || t.starts_with("#![")
        }
    }
}

fn in_comment(before: &str, syn: Syntax) -> bool {
    match syn {
        Syntax::Hash => before.contains('#'),
        Syntax::Spec(c) => c.line.iter().chain(c.block).any(|m| before.contains(m)),
        Syntax::Slash => {
            before.contains("//") || before.contains("/*") || before.trim_start().starts_with('*')
        }
    }
}

/// Inline directives of a file. Cheap when the marker is absent.
pub fn parse_inline(path: &str, bytes: &[u8]) -> Vec<Directive> {
    if memchr::memmem::find(bytes, MARK).is_none() {
        return Vec::new();
    }
    let syn = syntax(path);
    let text = String::from_utf8_lossy(bytes);
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        let Some(at) = l.find("trackit-ignore") else {
            continue;
        };
        if !in_comment(&l[..at], syn) {
            continue;
        }
        let mut rest = &l[at + MARK.len()..];
        let file_level = rest.starts_with("-file");
        if file_level {
            rest = &rest[5..];
        } else if rest.starts_with('-') {
            continue;
        }
        let rest = rest.trim_start_matches(':').trim();
        let rest = rest.strip_suffix("*/").unwrap_or(rest).trim();
        let (rules, reason) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let mut expires = None;
        let reason: Vec<&str> = reason
            .split_whitespace()
            .filter(|w| match w.strip_prefix("expires=") {
                Some(d) => {
                    expires = Some(d.to_string());
                    false
                }
                None => true,
            })
            .collect();
        let reason = reason
            .join(" ")
            .trim_start_matches(['-', ':', ' '])
            .to_string();
        let rules: Vec<String> = rules
            .split(',')
            .filter(|r| !r.is_empty())
            .map(str::to_string)
            .collect();
        let line = i as u32 + 1;
        let problem = if rules.is_empty() {
            Some("no rule given".to_string())
        } else if let Some(bad) = rules.iter().find(|r| rule_matcher(r).is_err()) {
            Some(format!("unknown rule {bad:?}"))
        } else if reason.is_empty() {
            Some("a reason is required".to_string())
        } else {
            None
        };
        let to = if file_level {
            0
        } else {
            let mut j = i + 1;
            while j < lines.len() && is_preamble(lines[j], syn) {
                j += 1;
            }
            if j < lines.len() && !lines[j].trim().is_empty() {
                j as u32 + 1
            } else {
                line
            }
        };
        out.push(Directive {
            line,
            to,
            rules,
            reason,
            expires,
            problem,
        });
    }
    out
}

fn covers(d: &Directive, rule: &str, line: u32) -> bool {
    (d.to == 0 || (d.line..=d.to).contains(&line))
        && d.rules
            .iter()
            .any(|r| rule_matcher(r).is_ok_and(|m| m.is_match(rule)))
}

/// Inline directives for `paths`, memoized by file contents.
fn directives(
    report: &Report,
    paths: &[&str],
    src: &dyn Source,
    cache: Option<&Cache>,
) -> BTreeMap<String, Vec<Directive>> {
    use rayon::prelude::*;
    let hash = |p: &str| -> Option<u64> {
        report
            .files
            .binary_search_by(|f| f.path.as_str().cmp(p))
            .ok()
            .map(|i| report.files[i].content_hash)
    };
    let mut all_hashed = true;
    let mut h = xxhash_rust::xxh3::Xxh3::new();
    h.update(b"suppress1");
    for p in paths {
        let ch = hash(p);
        all_hashed &= ch.is_some();
        h.update(p.as_bytes());
        h.update(&ch.unwrap_or(0).to_le_bytes());
    }
    let key = h.digest();
    let memo = cache
        .and_then(Cache::dir)
        .filter(|_| all_hashed)
        .map(|d| d.join(MEMO));
    if let Some(m) = memo.as_deref().and_then(|p| load_memo(p, key)) {
        return m;
    }
    let found: BTreeMap<String, Vec<Directive>> = paths
        .par_iter()
        .filter_map(|p| {
            let d = parse_inline(p, &src.read(p)?);
            (!d.is_empty()).then(|| (p.to_string(), d))
        })
        .collect();
    if let Some(p) = &memo {
        save_memo(p, key, &found);
    }
    found
}

const MEMO: &str = "suppress.bin";
type Memo = (u64, BTreeMap<String, Vec<Directive>>);

fn load_memo(path: &Path, key: u64) -> Option<BTreeMap<String, Vec<Directive>>> {
    let bytes = std::fs::read(path).ok()?;
    let (tag, rest) = bytes.split_at_checked(MEMO_TAG.len())?;
    if tag != MEMO_TAG {
        return None;
    }
    let (k, m): Memo = postcard::from_bytes(rest).ok()?;
    (k == key).then_some(m)
}

fn save_memo(path: &Path, key: u64, m: &BTreeMap<String, Vec<Directive>>) {
    let Ok(body) = postcard::to_stdvec(&(key, m)) else {
        return;
    };
    let bytes = [MEMO_TAG, &body].concat();
    if path.parent().is_some_and(Path::is_dir) {
        let _ = atomic_write(path, |tmp| Ok(std::fs::write(tmp, bytes)?));
    }
}

const MEMO_TAG: &[u8] = b"trackit-suppress-1\0";

/// Move suppressed findings to `report.suppressed` and return warnings; unparsable inline expiry dates are errors.
pub fn apply(
    report: &mut Report,
    rules: &Suppressions,
    src: &dyn Source,
    cache: Option<&Cache>,
    today: NaiveDate,
) -> anyhow::Result<Vec<String>> {
    let mut warnings = rules.warnings.clone();
    let mut list: Vec<Suppression> = rules.file.iter().map(|(_, s)| s.clone()).collect();
    if report.findings.is_empty() && list.is_empty() {
        return Ok(warnings);
    }
    let unique: std::collections::HashSet<&str> = report
        .findings
        .iter()
        .flat_map(|f| {
            std::iter::once(f.path.as_str()).chain(f.related.iter().map(|r| r.path.as_str()))
        })
        .collect();
    let mut paths: Vec<&str> = unique.into_iter().collect();
    paths.sort_unstable();
    let inline = directives(report, &paths, src, cache);
    if inline.is_empty() && list.is_empty() {
        return Ok(warnings);
    }
    let mut index: HashMap<(&str, u32), usize> = HashMap::new();
    let mut active: HashMap<usize, bool> = HashMap::new();
    for (path, ds) in &inline {
        for d in ds {
            let source = format!("{path}:{}", d.line);
            if let Some(p) = &d.problem {
                warnings.push(format!("{source}: trackit-ignore ignored: {p}"));
                continue;
            }
            let expired = match &d.expires {
                Some(s) => parse_date(s, &source)? < today,
                None => false,
            };
            if expired {
                warnings.push(format!(
                    "{source}: suppression expired on {}; its findings are active again",
                    d.expires.as_deref().unwrap_or("")
                ));
            }
            index.insert((path.as_str(), d.line), list.len());
            active.insert(list.len(), !expired);
            list.push(Suppression {
                kind: "inline".into(),
                source,
                rule: d.rules.join(","),
                path: path.clone(),
                symbol: None,
                reason: d.reason.clone(),
                author: None,
                expires: d.expires.clone(),
                expired,
                hides: 0,
            });
        }
    }
    let by_file = |f: &Finding| -> Option<usize> {
        rules.file.iter().position(|(m, _)| {
            m.active
                && m.rule.is_match(&f.rule)
                && (m.path.is_match(&f.path) || f.related.iter().any(|r| m.path.is_match(&r.path)))
                && m.symbol
                    .as_ref()
                    .is_none_or(|s| f.symbol.as_deref().is_some_and(|x| s.is_match(x)))
        })
    };
    let by_inline = |path: &str, line: u32, rule: &str| -> Option<usize> {
        inline.get(path)?.iter().find_map(|d| {
            let i = *index.get(&(path, d.line))?;
            (active[&i] && covers(d, rule, line)).then_some(i)
        })
    };
    let findings = std::mem::take(&mut report.findings);
    for f in findings {
        let hit = by_file(&f)
            .or_else(|| by_inline(&f.path, f.line, &f.rule))
            .or_else(|| {
                f.related
                    .iter()
                    .find_map(|r| by_inline(&r.path, r.start_line, &f.rule))
            });
        match hit {
            Some(i) => {
                list[i].hides += 1;
                report.suppressed.push(SuppressedFinding {
                    finding: f,
                    suppression: i,
                });
            }
            None => report.findings.push(f),
        }
    }
    report.suppressions = list;
    Ok(warnings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::tests::{Mem, mem};
    use crate::rules::tests::{file, finding, span};

    fn day(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn f(rule: &str, path: &str, line: u32, sym: Option<&str>) -> Finding {
        Finding {
            severity: Severity::Error,
            fingerprint: format!("{rule}{path}{line}"),
            ..finding(rule, path, sym, line, 30.0)
        }
    }

    #[test]
    fn directives_are_memoized_by_content() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Counting(Mem, AtomicUsize);
        impl Source for Counting {
            fn read(&self, p: &str) -> Option<Vec<u8>> {
                self.1.fetch_add(1, Ordering::Relaxed);
                self.0.read(p)
            }
        }
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("bench/out/suppress-memo-test");
        std::fs::create_dir_all(&dir).unwrap();
        let cache = Cache::open(&dir);
        std::fs::create_dir_all(cache.dir().unwrap()).unwrap();
        let src = Counting(
            mem(&[("a.py", "x = 1  # trackit-ignore: * why\n")]),
            AtomicUsize::new(0),
        );
        let mut r = Report {
            files: vec![file("a.py", vec![])],
            ..Default::default()
        };
        r.files[0].content_hash = 7;
        let first = directives(&r, &["a.py"], &src, Some(&cache));
        let again = directives(&r, &["a.py"], &src, Some(&cache));
        assert_eq!(first, again);
        assert_eq!(first["a.py"].len(), 1);
        assert_eq!(src.1.load(Ordering::Relaxed), 1);
        r.files[0].content_hash = 8;
        directives(&r, &["a.py"], &src, Some(&cache));
        assert_eq!(src.1.load(Ordering::Relaxed), 2);
        let memo = cache.dir().unwrap().join(MEMO);
        std::fs::remove_file(&memo).unwrap();
        let _ = std::fs::remove_dir(cache.dir().unwrap());
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn inline_python_above_and_trailing() {
        let src = "\
# trackit-ignore: complexity/ccn dispatch table, flat by design
@decorator
def big(x):
    pass

def other():  # trackit-ignore: size/params,complexity/* legacy API expires=2099-01-01
    pass

# trackit-ignore: complexity/ccn

def gap():
    pass
";
        let d = parse_inline("a.py", src.as_bytes());
        assert_eq!(d.len(), 3);
        assert_eq!((d[0].line, d[0].to), (1, 3));
        assert_eq!(d[0].reason, "dispatch table, flat by design");
        assert_eq!(d[1].rules, ["size/params", "complexity/*"]);
        assert_eq!(d[1].expires.as_deref(), Some("2099-01-01"));
        assert_eq!(d[1].reason, "legacy API");
        assert_eq!(d[2].problem.as_deref(), Some("a reason is required"));
        assert!(covers(&d[0], "complexity/ccn", 3));
        assert!(covers(&d[0], "complexity/ccn", 2));
        assert!(!covers(&d[0], "complexity/cognitive", 3));
        assert!(!covers(&d[0], "complexity/ccn", 4));
        assert!(covers(&d[1], "complexity/cognitive", 6));
    }

    #[test]
    fn inline_ts_rust_and_file_level() {
        let ts = "/* trackit-ignore-file: duplication/clone generated fixtures */\n\
                  /**\n * trackit-ignore: complexity/ccn parser\n * more docs\n */\n\
                  export function parse() {}\n\
                  const s = \"trackit-ignore: complexity/ccn not a comment\";\n";
        let d = parse_inline("a.ts", ts.as_bytes());
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].to, 0);
        assert_eq!(d[0].reason, "generated fixtures");
        assert_eq!((d[1].line, d[1].to), (3, 6));
        let rs = "// trackit-ignore: size/params builder\n#[allow(clippy::too_many_arguments)]\npub fn new() {}\n";
        let d = parse_inline("a.rs", rs.as_bytes());
        assert_eq!((d[0].line, d[0].to), (1, 3));
        let py = "x = '# trackit-ignore: complexity/ccn nope'\n";
        assert_eq!(parse_inline("a.py", py.as_bytes()).len(), 1);
        assert!(
            parse_inline("a.py", b"x = 1  # trackit-ignored\n")
                .iter()
                .all(|d| d.problem.is_some())
        );
        assert!(parse_inline("a.py", b"x = 1\n").is_empty());
    }

    #[test]
    fn file_entries_validate() {
        let today = day("2026-06-01");
        let ok = Suppressions::parse(
            "[[suppress]]\nrule = \"complexity/ccn\"\npath = \"src/**\"\nreason = \"r\"\nexpires = \"2026-12-31\"\n\
             [[suppress]]\nrule = \"*\"\npath = \"old/*.py\"\nreason = \"r\"\nexpires = 2026-01-01\nauthor = \"ann\"\n",
            today,
        )
        .unwrap();
        assert_eq!(ok.file.len(), 2);
        assert!(ok.file[0].0.active);
        assert!(!ok.file[1].0.active && ok.file[1].1.expired);
        assert_eq!(ok.warnings.len(), 1);
        for bad in [
            "[[suppress]]\nrule = \"complexity/ccn\"\npath = \"a\"\n",
            "[[suppress]]\nrule = \"complexity/ccn\"\npath = \"a\"\nreason = \" \"\n",
            "[[suppress]]\nrule = \"complexity/ccn\"\npath = \"a\"\nreason = \"r\"\nexpires = \"2026-13-01\"\n",
            "[[suppress]]\nrule = \"complexity/ccn\"\npath = \"a\"\nreason = \"r\"\nexpires = \"31/12/2026\"\n",
            "[[suppress]]\nrule = \"complexity/ccn\"\npath = \"a\"\nreason = \"r\"\nexpires = 20261231\n",
            "[[suppress]]\nrule = \"complexity/cnn\"\npath = \"a\"\nreason = \"r\"\n",
            "[[suppress]]\nrule = \"complexity/ccn\"\npath = \"a\"\nreason = \"r\"\nowner = \"x\"\n",
        ] {
            assert!(Suppressions::parse(bad, today).is_err(), "{bad}");
        }
    }

    #[test]
    fn apply_counts_and_moves() {
        let today = day("2026-06-01");
        let rules = Suppressions::parse(
            "[[suppress]]\nrule = \"complexity/*\"\npath = \"legacy/**\"\nsymbol = \"parse_*\"\nreason = \"rewrite planned\"\n\
             [[suppress]]\nrule = \"*\"\npath = \"gone/**\"\nreason = \"unused\"\n\
             [[suppress]]\nrule = \"*\"\npath = \"src/x.py\"\nreason = \"old\"\nexpires = \"2026-01-01\"\n",
            today,
        )
        .unwrap();
        let src = mem(&[
            (
                "src/a.py",
                "# trackit-ignore: complexity/ccn table\ndef big():\n    pass\n",
            ),
            (
                "src/b.py",
                "def f():  # trackit-ignore: complexity/ccn x expires=2026-05-01\n",
            ),
        ]);
        let mut r = Report {
            findings: vec![
                f("complexity/ccn", "legacy/p.py", 5, Some("parse_expr")),
                f("complexity/cognitive", "legacy/p.py", 5, Some("parse_expr")),
                f("complexity/ccn", "legacy/p.py", 9, Some("emit")),
                f("complexity/ccn", "src/a.py", 2, Some("big")),
                f("complexity/cognitive", "src/a.py", 2, Some("big")),
                f("complexity/ccn", "src/b.py", 1, Some("f")),
                f("complexity/ccn", "src/x.py", 1, Some("g")),
            ],
            ..Default::default()
        };
        let w = apply(&mut r, &rules, &src, None, today).unwrap();
        assert_eq!(r.findings.len(), 4);
        assert_eq!(r.suppressed.len(), 3);
        let hides: Vec<(String, u32)> = r
            .suppressions
            .iter()
            .map(|s| (s.source.clone(), s.hides))
            .collect();
        assert_eq!(
            hides,
            [
                (".trackit-suppress.toml#1".to_string(), 2),
                (".trackit-suppress.toml#2".to_string(), 0),
                (".trackit-suppress.toml#3".to_string(), 0),
                ("src/a.py:1".to_string(), 1),
                ("src/b.py:1".to_string(), 0),
            ]
        );
        assert!(r.suppressions[4].expired);
        assert_eq!(w.len(), 2, "{w:?}");
        assert_eq!(r.suppressed[2].suppression, 3);
    }

    #[test]
    fn clone_suppressed_from_either_copy_and_bad_inline_date_errors() {
        let mut c = f("duplication/clone", "a.py", 1, None);
        c.related = vec![span("b.py", 10, 30)];
        let src = mem(&[(
            "b.py",
            "\n\n\n\n\n\n\n\n# trackit-ignore: duplication/clone kept apart on purpose\ndef g():\n",
        )]);
        let mut r = Report {
            findings: vec![c],
            ..Default::default()
        };
        apply(
            &mut r,
            &Suppressions::default(),
            &src,
            None,
            day("2026-01-01"),
        )
        .unwrap();
        assert_eq!(r.suppressed.len(), 1);
        let src = mem(&[(
            "a.py",
            "def f():  # trackit-ignore: * x expires=2026-02-30\n",
        )]);
        let mut r = Report {
            findings: vec![f("complexity/ccn", "a.py", 1, None)],
            ..Default::default()
        };
        assert!(
            apply(
                &mut r,
                &Suppressions::default(),
                &src,
                None,
                day("2026-01-01")
            )
            .is_err()
        );
    }
}
