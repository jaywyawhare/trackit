use crate::model::*;
use crate::rules::{self, Thresholds};
use globset::{Glob, GlobBuilder, GlobMatcher, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Off,
    Warn,
    Error,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Layer {
    #[serde(
        deserialize_with = "one_or_many",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub glob: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub rules: BTreeMap<String, Mode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thresholds: Option<toml::Table>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub rules: BTreeMap<String, Mode>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub classes: BTreeMap<String, Layer>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<Layer>,
}

impl Policy {
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty() && self.classes.is_empty() && self.paths.is_empty()
    }
}

fn one_or_many<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(String),
        Many(Vec<String>),
    }
    Ok(match OneOrMany::deserialize(d)? {
        OneOrMany::One(s) => vec![s],
        OneOrMany::Many(v) => v,
    })
}

pub const CLASSES: [&str; 3] = ["test", "generated", "vendored"];

/// Built-in path globs of a class.
pub fn builtin_globs(class: &str) -> &'static [&'static str] {
    match class {
        "test" => &[
            "**/test/**",
            "**/tests/**",
            "**/__tests__/**",
            "**/__mocks__/**",
            "**/spec/**/*.{rb,lua}",
            "**/testdata/**/*.go",
            "**/src/*Test/**",
            "**/src/testFixtures/**",
            "**/*Tests/**/*.{cs,fs,swift,m,mm}",
            "**/*.Test/**/*.{cs,fs}",
            "**/*.test.*",
            "**/*.spec.*",
            "**/*_test.*",
            "**/*_tests.{c,cc,cpp,cxx,erl,rs,go,exs}",
            "**/*_unittest.{c,cc,cpp,cxx}",
            "**/*_spec.{rb,lua}",
            "**/test_*.{py,c,cc,cpp,ml,lua,jl,sh}",
            "**/tests.py",
            "**/conftest.py",
            "**/*{Test,Tests}.{java,kt,scala,groovy,cs,fs,php,swift,m,mm,hs}",
            "**/*{TestCase,IT}.java",
            "**/*Spec.{scala,groovy,kt,hs}",
            "**/*Suite.scala",
            "**/*_SUITE.erl",
            "**/*.{Test,Tests}.ps1",
            "**/*.bats",
            "**/*.t.sol",
            "**/*.tftest.hcl",
            "**/runtests.jl",
        ],
        "generated" => &[
            "**/*_pb2.py",
            "**/*_pb2_grpc.py",
            "**/*_pb2.pyi",
            "**/*.pb.ts",
            "**/*_pb.js",
            "**/*_pb.ts",
            "**/*_pb.rb",
            "**/*.pb.go",
            "**/*.pb.gw.go",
            "**/*.pb.{cc,h,swift,dart,ex}",
            "**/*.pb-c.{c,h}",
            "**/*.g.dart",
            "**/*.freezed.dart",
            "**/*.mocks.dart",
            "**/*.{Designer,designer}.cs",
            "**/*.g.cs",
            "**/*.g.i.cs",
            "**/zz_generated.*",
            "**/*_generated.*",
            "**/*.generated.*",
            "**/*.gen.*",
            "**/generated/**",
            "**/__generated__/**",
        ],
        "vendored" => &[
            "**/vendor/**",
            "**/vendored/**",
            "**/_vendor/**",
            "**/third_party/**",
            "**/third-party/**",
            "**/thirdparty/**",
            "**/deps/**",
        ],
        _ => &[],
    }
}

/// True for test code in any supported language: the built-in globs of the `test` class.
pub fn is_test_path(path: &str) -> bool {
    static SET: std::sync::OnceLock<GlobSet> = std::sync::OnceLock::new();
    SET.get_or_init(|| path_set(builtin_globs("test")).expect("builtin globs"))
        .is_match(path)
}

/// True when the first lines of a file carry a generated-code marker in a comment.
pub fn is_generated_header(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(2048)];
    let text = String::from_utf8_lossy(head).to_ascii_lowercase();
    text.lines().take(12).any(|l| {
        let l = l.trim_start();
        let comment = [
            "#", "//", "/*", "*", "\"\"\"", "'''", "--", "{-", "%", "(*", "<#",
        ]
        .iter()
        .any(|c| l.starts_with(c));
        comment
            && (l.contains("@generated")
                || l.contains("do not edit")
                || l.contains("auto-generated")
                || l.contains("autogenerated")
                || l.contains("automatically generated")
                || l.contains("code generated by"))
    })
}

pub trait Source: Sync {
    fn read(&self, path: &str) -> Option<Vec<u8>>;
}

impl<T: Source + ?Sized> Source for &T {
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        (**self).read(path)
    }
}

pub struct Worktree<'a>(pub &'a Path);

impl Source for Worktree<'_> {
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        std::fs::read(self.0.join(path)).ok()
    }
}

/// Glob whose `*` stays within one path segment; errors quote `shown`.
fn literal_glob(pattern: &str, shown: &str) -> anyhow::Result<Glob> {
    GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()
        .map_err(|e| anyhow::anyhow!("bad glob {shown:?}: {e}"))
}

fn glob(pattern: &str) -> anyhow::Result<GlobMatcher> {
    Ok(literal_glob(pattern, pattern)?.compile_matcher())
}

/// Glob over paths where `*` stays within one segment.
pub(crate) fn path_set(patterns: &[impl AsRef<str>]) -> anyhow::Result<GlobSet> {
    let mut b = GlobSetBuilder::new();
    for p in patterns {
        let p = p.as_ref();
        b.add(literal_glob(p.trim_start_matches("./"), p)?);
    }
    Ok(b.build()?)
}

/// Rule glob: exact ids and `complexity/*`; `*` alone matches every rule.
pub(crate) fn rule_matcher(pattern: &str) -> anyhow::Result<GlobMatcher> {
    if pattern == "*" {
        return glob("**");
    }
    if !pattern.contains(['*', '?', '[', '{']) && !rules::RULES.iter().any(|r| r.id == pattern) {
        anyhow::bail!("unknown rule {pattern:?}");
    }
    glob(pattern)
}

struct CLayer {
    set: Option<GlobSet>,
    header: bool,
    mode: Option<Mode>,
    rules: Vec<(GlobMatcher, Mode)>,
    thresholds: Option<toml::Table>,
}

impl CLayer {
    fn new(l: &Layer, globs: Option<Vec<String>>, base: &toml::Table) -> anyhow::Result<Self> {
        let mut rules: Vec<(String, GlobMatcher, Mode)> = l
            .rules
            .iter()
            .map(|(k, m)| Ok((k.clone(), rule_matcher(k)?, *m)))
            .collect::<anyhow::Result<_>>()?;
        rules.sort_by_key(|(k, ..)| (k.contains('*'), std::cmp::Reverse(k.len())));
        if let Some(t) = &l.thresholds {
            if t.contains_key("policy") {
                anyhow::bail!("policy cannot be nested in thresholds");
            }
            let mut b = base.clone();
            rules::merge_toml(&mut b, t.clone());
            b.try_into::<Thresholds>()
                .map_err(|e| anyhow::anyhow!("thresholds: {e}"))?;
        }
        Ok(CLayer {
            set: globs.map(|g| path_set(&g)).transpose()?,
            header: false,
            mode: l.mode,
            rules: rules.into_iter().map(|(_, g, m)| (g, m)).collect(),
            thresholds: l.thresholds.clone(),
        })
    }

    fn mode(&self, rule: &str) -> Option<Mode> {
        self.rules
            .iter()
            .find(|(g, _)| g.is_match(rule))
            .map(|r| r.1)
            .or(self.mode)
    }
}

pub struct Compiled {
    base: toml::Table,
    global: Arc<Thresholds>,
    layers: Vec<CLayer>,
    generated: Option<usize>,
    resolved: Mutex<HashMap<Vec<u16>, Arc<Thresholds>>>,
}

impl Compiled {
    pub fn new(t: &Thresholds) -> anyhow::Result<Self> {
        let p = &t.policy;
        let mut plain = t.clone();
        plain.policy = Policy::default();
        let base = toml::Table::try_from(&plain)?;
        let global = Layer {
            rules: p.rules.clone(),
            ..Default::default()
        };
        let mut layers = vec![CLayer::new(&global, None, &base)?];
        let mut generated = None;
        for (name, l) in &p.classes {
            if !CLASSES.contains(&name.as_str()) {
                anyhow::bail!("unknown path class {name:?} (use {})", CLASSES.join(", "));
            }
            let mut globs: Vec<String> =
                builtin_globs(name).iter().map(|s| s.to_string()).collect();
            globs.extend(l.glob.iter().cloned());
            let mut c = CLayer::new(l, Some(globs), &base)?;
            if name == "generated" {
                c.header = true;
                generated = Some(layers.len());
            }
            layers.push(c);
        }
        for (i, l) in p.paths.iter().enumerate() {
            if l.glob.is_empty() {
                anyhow::bail!("policy.paths[{i}] needs a glob");
            }
            layers.push(CLayer::new(l, Some(l.glob.clone()), &base)?);
        }
        if layers.len() > u16::MAX as usize {
            anyhow::bail!("too many policy entries");
        }
        Ok(Compiled {
            base,
            global: Arc::new(plain),
            layers,
            generated,
            resolved: Mutex::new(HashMap::new()),
        })
    }

    /// True when the policy changes nothing.
    pub fn is_trivial(&self) -> bool {
        self.layers.len() == 1 && self.layers[0].rules.is_empty()
    }

    /// Layers matching `path` by glob only, in application order.
    fn by_glob(&self, path: &str) -> Vec<u16> {
        let cand = globset::Candidate::new(path);
        self.layers
            .iter()
            .enumerate()
            .filter(|(_, l)| l.set.as_ref().is_none_or(|s| s.is_match_candidate(&cand)))
            .map(|(i, _)| i as u16)
            .collect()
    }

    fn with_generated(&self, layers: &[u16]) -> Option<Vec<u16>> {
        let g = self.generated? as u16;
        if layers.contains(&g) {
            return None;
        }
        let mut v = layers.to_vec();
        v.push(g);
        v.sort_unstable();
        Some(v)
    }

    /// Layers matching `path`, reading its header only if the generated class needs it.
    fn layers_for(&self, path: &str, src: &dyn Source) -> Vec<u16> {
        let v = self.by_glob(path);
        match self.with_generated(&v) {
            Some(g) if src.read(path).is_some_and(|b| is_generated_header(&b)) => g,
            _ => v,
        }
    }

    /// Effective thresholds for a set of layers.
    fn thresholds(&self, layers: &[u16]) -> Arc<Thresholds> {
        let mut key: Vec<u16> = layers
            .iter()
            .copied()
            .filter(|&i| self.layers[i as usize].thresholds.is_some())
            .collect();
        if key.is_empty() {
            return self.global.clone();
        }
        key.sort_unstable();
        let mut m = self.resolved.lock().unwrap();
        if let Some(t) = m.get(&key) {
            return t.clone();
        }
        let mut b = self.base.clone();
        for &i in &key {
            if let Some(t) = &self.layers[i as usize].thresholds {
                rules::merge_toml(&mut b, t.clone());
            }
        }
        let t = Arc::new(b.try_into().unwrap_or_else(|_| (*self.global).clone()));
        m.insert(key, t.clone());
        t
    }

    fn mode(&self, rule: &str, layers: &[u16]) -> Option<Mode> {
        layers
            .iter()
            .filter_map(|&i| self.layers[i as usize].mode(rule))
            .next_back()
    }

    /// True when findings of `rule` at `path` are switched off.
    pub fn is_off(&self, rule: &str, path: &str, src: &dyn Source) -> bool {
        if self.is_trivial() {
            return false;
        }
        let v = self.by_glob(path);
        if self.mode(rule, &v) == Some(Mode::Off) {
            return true;
        }
        self.with_generated(&v).is_some_and(|g| {
            self.mode(rule, &g) == Some(Mode::Off)
                && src.read(path).is_some_and(|b| is_generated_header(&b))
        })
    }
}

/// Findings under `t` and its policy. Without a policy this is `rules::evaluate_with`.
pub fn evaluate(
    report: &Report,
    t: &Thresholds,
    clones: Vec<Finding>,
    src: &dyn Source,
) -> Vec<Finding> {
    let c = match Compiled::new(t) {
        Ok(c) if !c.is_trivial() => c,
        _ => return rules::evaluate_with(report, t, clones),
    };
    use rayon::prelude::*;
    let mut other: HashSet<&str> = clones.iter().map(|f| f.path.as_str()).collect();
    other.extend(report.hotspots.iter().map(|h| h.path.as_str()));
    let layers: HashMap<&str, Vec<u16>> = report
        .files
        .par_iter()
        .with_min_len(16)
        .map(|f| {
            let v = c.by_glob(&f.path);
            let v = match c.with_generated(&v) {
                Some(g) => {
                    let need = other.contains(f.path.as_str())
                        || !rules::file_findings(f, &c.thresholds(&v)).is_empty()
                        || !rules::file_findings(f, &c.thresholds(&g)).is_empty();
                    if need && src.read(&f.path).is_some_and(|b| is_generated_header(&b)) {
                        g
                    } else {
                        v
                    }
                }
                None => v,
            };
            (f.path.as_str(), v)
        })
        .collect();
    let lookup = |path: &str| -> Vec<u16> {
        layers
            .get(path)
            .cloned()
            .unwrap_or_else(|| c.layers_for(path, src))
    };
    let mut out = rules::evaluate_by(report, t, clones, |f| {
        let l = layers.get(f.path.as_str()).map_or(&[][..], Vec::as_slice);
        rules::file_findings(f, &c.thresholds(l))
    });
    let global = c.global.clone();
    out.retain_mut(|f| {
        let l = lookup(&f.path);
        if f.rule == "duplication/clone" {
            let th = c.thresholds(&l);
            if th.clone_tokens != global.clone_tokens {
                match th.clone_tokens.classify(f.value as u32) {
                    Some(s) => f.severity = s,
                    None => return false,
                }
            }
        }
        match c.mode(&f.rule, &l) {
            Some(Mode::Off) => return false,
            Some(Mode::Warn) => f.severity = Severity::Warning,
            Some(Mode::Error) => f.severity = Severity::Error,
            None => {}
        }
        true
    });
    rules::sort_findings(&mut out);
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::rules::tests::{file, func, span};

    pub(crate) struct Mem(HashMap<String, Vec<u8>>);

    impl Source for Mem {
        fn read(&self, p: &str) -> Option<Vec<u8>> {
            self.0.get(p).cloned()
        }
    }

    /// In-memory source from (path, contents) pairs.
    pub(crate) fn mem(files: &[(&str, &str)]) -> Mem {
        Mem(files
            .iter()
            .map(|(p, s)| (p.to_string(), s.as_bytes().to_vec()))
            .collect())
    }

    /// Built-in and header-detected path classes of `path`.
    fn classes(path: &str, src: &dyn Source) -> Vec<&'static str> {
        let header =
            |c| c == "generated" && src.read(path).is_some_and(|b| is_generated_header(&b));
        CLASSES
            .into_iter()
            .filter(|&c| path_set(builtin_globs(c)).unwrap().is_match(path) || header(c))
            .collect()
    }

    fn report() -> Report {
        Report {
            files: vec![
                file("src/a.py", vec![func("big", 10, 30), func("mid", 50, 16)]),
                file("tests/test_a.py", vec![func("t_big", 1, 30)]),
                file("vendor/lib.py", vec![func("v", 1, 18)]),
                file("gen/api.py", vec![func("g", 1, 18)]),
            ],
            ..Default::default()
        }
    }

    fn run(toml: &str) -> Vec<Finding> {
        let t = Thresholds::from_toml(toml).unwrap();
        let src = mem(&[("gen/api.py", "# Code generated by protoc. DO NOT EDIT.\n")]);
        evaluate(&report(), &t, vec![], &src)
    }

    fn keys(f: &[Finding]) -> Vec<(String, String, Severity)> {
        let mut v: Vec<_> = f
            .iter()
            .map(|f| {
                (
                    f.path.clone(),
                    f.symbol.clone().unwrap_or_default(),
                    f.severity,
                )
            })
            .collect();
        v.sort();
        v
    }

    #[test]
    fn empty_policy_is_identical() {
        let t = Thresholds::default();
        let a = rules::evaluate(&report(), &t);
        let b = evaluate(&report(), &t, vec![], &mem(&[]));
        assert_eq!(keys(&a), keys(&b));
        assert!(Compiled::new(&t).unwrap().is_trivial());
        assert_eq!(toml::Table::try_from(&t).unwrap().get("policy"), None);
    }

    #[test]
    fn rule_modes() {
        let f = run("[policy.rules]\n\"complexity/ccn\" = \"off\"\n");
        assert!(f.iter().all(|x| x.rule != "complexity/ccn"));
        let f = run("[policy.rules]\n\"complexity/*\" = \"warn\"\n");
        assert!(f.iter().all(|x| x.severity == Severity::Warning));
        let f = run("[policy.rules]\n\"*\" = \"error\"\n\"complexity/ccn\" = \"warn\"\n");
        let ccn = f
            .iter()
            .find(|x| x.symbol.as_deref() == Some("big"))
            .unwrap();
        assert_eq!(ccn.severity, Severity::Warning);
    }

    #[test]
    fn classes_apply_only_when_configured() {
        let none = run("");
        assert!(none.iter().any(|x| x.path == "tests/test_a.py"));
        let f = run("[policy.classes.test]\nmode = \"off\"\n");
        assert!(f.iter().all(|x| x.path != "tests/test_a.py"));
        assert!(f.iter().any(|x| x.path == "src/a.py"));
        let f = run("[policy.classes.test.thresholds]\nccn = { warn = 40, error = 60 }\n");
        assert!(f.iter().all(|x| x.path != "tests/test_a.py"));
        let f = run("[policy.classes.vendored]\nmode = \"off\"\n");
        assert!(f.iter().all(|x| x.path != "vendor/lib.py"));
    }

    #[test]
    fn generated_by_header() {
        let f = run("[policy.classes.generated]\nmode = \"off\"\n");
        assert!(f.iter().all(|x| x.path != "gen/api.py"));
        assert!(f.iter().any(|x| x.path == "src/a.py"));
        let c = Compiled::new(
            &Thresholds::from_toml("[policy.classes.generated]\nmode = \"off\"\n").unwrap(),
        )
        .unwrap();
        let src = mem(&[("gen/api.py", "# @generated\n")]);
        assert!(c.is_off("complexity/ccn", "gen/api.py", &src));
        assert!(!c.is_off("complexity/ccn", "src/a.py", &src));
        assert!(c.is_off("complexity/ccn", "x/y_pb2.py", &mem(&[])));
        assert_eq!(classes("gen/api.py", &src), ["generated"]);
    }

    #[test]
    fn path_thresholds_later_wins() {
        let f = run(
            "[[policy.paths]]\nglob = \"src/**\"\nthresholds = { ccn = { warn = 10, error = 12 } }\n\
             [[policy.paths]]\nglob = [\"src/a.py\"]\nrules = { \"complexity/cognitive\" = \"off\" }\n",
        );
        let mid = f
            .iter()
            .find(|x| x.symbol.as_deref() == Some("mid") && x.rule == "complexity/ccn")
            .unwrap();
        assert_eq!(mid.severity, Severity::Error);
        assert!(mid.message.contains("limit 12"));
        let big = f
            .iter()
            .find(|x| x.symbol.as_deref() == Some("t_big"))
            .unwrap();
        assert!(big.message.contains("limit 25"));
        let f = run(
            "[[policy.paths]]\nglob = \"src/**\"\nmode = \"off\"\n[[policy.paths]]\nglob = \"src/a.py\"\nmode = \"warn\"\n",
        );
        assert!(f.iter().any(|x| x.path == "src/a.py"));
    }

    #[test]
    fn clone_tokens_per_path() {
        let mut r = report();
        r.dup = Some(DupReport {
            pairs: vec![ClonePair {
                a: span("tests/test_a.py", 1, 20),
                b: span("tests/test_b.py", 1, 20),
                tokens: 150,
            }],
            ..Default::default()
        });
        let clones = || {
            rules::clone_findings(
                r.dup.as_ref().unwrap(),
                &Thresholds::default(),
                &["x".into()],
            )
        };
        assert_eq!(clones().len(), 1);
        let t = Thresholds::from_toml(
            "[policy.classes.test.thresholds]\nclone_tokens = { warn = 300 }\n",
        )
        .unwrap();
        let f = evaluate(&r, &t, clones(), &mem(&[]));
        assert!(f.iter().all(|x| x.rule != "duplication/clone"));
        let t = Thresholds::from_toml(
            "[policy.classes.test.thresholds]\nclone_tokens = { warn = 100, error = 120 }\n",
        )
        .unwrap();
        let f = evaluate(&r, &t, clones(), &mem(&[]));
        let c = f.iter().find(|x| x.rule == "duplication/clone").unwrap();
        assert_eq!(c.severity, Severity::Error);
    }

    #[test]
    fn invalid_config_is_an_error() {
        for bad in [
            "[policy.rules]\n\"complexity/ccx\" = \"off\"\n",
            "[policy.rules]\n\"complexity/ccn\" = \"block\"\n",
            "[policy.classes.tests]\nmode = \"off\"\n",
            "[[policy.paths]]\nmode = \"off\"\n",
            "[[policy.paths]]\nglob = \"a\"\nthresholds = { ccn = { warn = \"x\" } }\n",
            "[[policy.paths]]\nglob = \"a\"\nmodee = \"off\"\n",
        ] {
            assert!(Thresholds::from_toml(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn header_detection() {
        assert!(is_generated_header(
            b"// Code generated by sqlc. DO NOT EDIT.\npackage x\n"
        ));
        assert!(is_generated_header(b"# -*- coding: utf-8 -*-\n# Generated by the protocol buffer compiler.  DO NOT EDIT!\n"));
        assert!(is_generated_header(
            b"/* eslint-disable */\n/**\n * @generated\n */\n"
        ));
        assert!(!is_generated_header(
            b"def f():\n    return autogenerated_id()\n"
        ));
        assert!(!is_generated_header(b"x = 1\n"));
    }

    /// Policy and suppression overhead: `TRACKIT_BENCH_REPORT=r.json TRACKIT_BENCH_ROOT=repo cargo test -- --ignored overhead`.
    #[test]
    #[ignore]
    fn overhead_on_saved_report() {
        let (Ok(p), Ok(root)) = (
            std::env::var("TRACKIT_BENCH_REPORT"),
            std::env::var("TRACKIT_BENCH_ROOT"),
        ) else {
            return;
        };
        let r: Report = serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap();
        let root = Path::new(&root);
        let t = Thresholds::load(root).unwrap();
        let cache = crate::cache::Cache::for_repo(root);
        let sup =
            crate::suppress::Suppressions::load(root, chrono::Utc::now().date_naive()).unwrap();
        let best = |f: &mut dyn FnMut()| {
            (0..50)
                .map(|_| {
                    let s = std::time::Instant::now();
                    f();
                    s.elapsed()
                })
                .min()
                .unwrap()
        };
        let best_excl =
            |f: &mut dyn FnMut() -> std::time::Duration| (0..50).map(|_| f()).min().unwrap();
        let plain = best(&mut || {
            std::hint::black_box(rules::evaluate_with(&r, &t, vec![]));
        });
        let pol = best(&mut || {
            std::hint::black_box(evaluate(&r, &t, vec![], &Worktree(root)));
        });
        let mut copies: Vec<Report> = (0..50).map(|_| r.clone()).collect();
        let sup_t = best_excl(&mut || {
            let mut r2 = copies.pop().unwrap();
            let warm: usize = r2
                .findings
                .iter()
                .map(|f| f.path.len() + f.related.len())
                .sum();
            std::hint::black_box(warm);
            let s = std::time::Instant::now();
            crate::suppress::apply(
                &mut r2,
                &sup,
                &Worktree(root),
                Some(&cache),
                chrono::Utc::now().date_naive(),
            )
            .unwrap();
            let took = s.elapsed();
            std::mem::forget(r2);
            took
        });
        eprintln!("evaluate_with {plain:?}  policy::evaluate {pol:?}  suppress::apply {sup_t:?}");
    }

    #[test]
    fn builtin_class_globs() {
        assert_eq!(classes("pkg/tests/x.py", &mem(&[])), ["test"]);
        assert_eq!(classes("test_x.py", &mem(&[])), ["test"]);
        assert_eq!(classes("src/a.spec.ts", &mem(&[])), ["test"]);
        assert_eq!(classes("src/latest.py", &mem(&[])), Vec::<&str>::new());
        assert_eq!(classes("a/third_party/b.js", &mem(&[])), ["vendored"]);
        assert_eq!(classes("api_pb2.py", &mem(&[])), ["generated"]);
    }

    #[test]
    fn test_conventions_per_language() {
        for p in [
            "pkg/a_test.go",
            "pkg/testdata/x.go",
            "src/test/java/a/Fixtures.java",
            "app/src/androidTest/kotlin/A.kt",
            "a/UserTest.java",
            "a/UserIT.java",
            "a/UserSpec.scala",
            "a/UserSuite.scala",
            "a/UserTests.cs",
            "My.App.Tests/Helpers.cs",
            "AppUITests/Flow.swift",
            "Tests/FooTests/a.swift",
            "spec/models/user.rb",
            "lib/user_spec.rb",
            "test/user_test.rb",
            "tests/Unit/A.php",
            "src/ATest.php",
            "test/a_test.exs",
            "test/a_test.dart",
            "src/a_test.cc",
            "src/a_unittest.cc",
            "src/test_a.c",
            "src/FooSpec.hs",
            "apps/x/a_SUITE.erl",
            "src/a_tests.erl",
            "tests/testthat/test-a.R",
            "test/runtests.jl",
            "a_spec.lua",
            "A.Tests.ps1",
            "a.bats",
            "src/Token.t.sol",
            "tests/a.py",
            "pkg/test/x.rs",
            "src/__tests__/a.ts",
            "test_x.py",
            "x.test.ts",
            "y.spec.tsx",
            "conftest.py",
        ] {
            assert!(is_test_path(p), "{p}");
        }
        for p in [
            "main.go",
            "src/main/java/a/Testimonial.java",
            "src/Contest.java",
            "src/latest.kt",
            "docs/spec/schema.py",
            "spec/openapi.ts",
            "src/testdata/x.py",
            "lib/attest.rb",
            "a/Protest.cs",
            "bin/tool.sh",
            "src/testing.py",
            "latest.py",
            "contest.py",
            "src/a.ts",
            "tests.rs",
        ] {
            assert!(!is_test_path(p), "{p}");
        }
    }

    #[test]
    fn generated_and_vendored_conventions() {
        for p in [
            "a/x.pb.go",
            "a/zz_generated.deepcopy.go",
            "a/x_generated.rs",
            "lib/m.g.dart",
            "lib/m.freezed.dart",
            "Form1.Designer.cs",
            "a/x.pb.cc",
            "a/x.pb.h",
        ] {
            assert_eq!(classes(p, &mem(&[])), ["generated"], "{p}");
        }
        assert_eq!(classes("deps/jemalloc/a.c", &mem(&[])), ["vendored"]);
        for h in [
            "-- Code generated by x. DO NOT EDIT.\n",
            "%% @generated\n",
            "(* auto-generated *)\n",
        ] {
            assert!(is_generated_header(h.as_bytes()), "{h}");
        }
    }
}
