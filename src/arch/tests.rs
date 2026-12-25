use super::extract::*;
use super::*;
use crate::model::{Import, Lang};
use std::path::PathBuf;

fn imps(lang: Lang, src: &str) -> Vec<Import> {
    crate::lang::analyze("t", lang, src.as_bytes(), false)
        .unwrap()
        .imports
}

/// Spec, comma-joined names and flags of each import.
fn triples(v: &[Import]) -> Vec<(&str, &str, u8)> {
    v.iter()
        .map(|i| (i.spec.as_str(), i.names.as_str(), i.flags))
        .collect()
}

fn specs(lang: Lang, src: &str) -> Vec<String> {
    imps(lang, src).into_iter().map(|i| i.spec).collect()
}

struct Fx {
    dir: PathBuf,
    files: Vec<String>,
}

impl Fx {
    fn new<P: AsRef<str>>(name: &str, files: &[(P, &str)]) -> Fx {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("bench/out/arch-test")
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        for (p, body) in files {
            let f = dir.join(p.as_ref());
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, body).unwrap();
        }
        Fx {
            dir,
            files: files.iter().map(|f| f.0.as_ref().to_string()).collect(),
        }
    }

    fn metrics(&self) -> Vec<FileMetrics> {
        let mut v: Vec<FileMetrics> = self
            .files
            .iter()
            .filter_map(|p| {
                let lang = crate::lang::detect(p)?;
                let src = std::fs::read(self.dir.join(p)).unwrap();
                Some(crate::lang::analyze(p, lang, &src, false).unwrap())
            })
            .collect();
        v.sort_by(|a, b| a.path.cmp(&b.path));
        v
    }

    fn analysis(&self, cfg: &ArchConfig) -> Analysis {
        analyze(&self.dir, &self.metrics(), cfg, None).unwrap()
    }

    fn default_analysis(&self) -> Analysis {
        self.analysis(&ArchConfig::default())
    }

    /// Edges as "from -> to" strings, all kinds.
    fn edges(&self) -> Vec<String> {
        let a = self.default_analysis();
        let g = &a.graph;
        let mut v: Vec<String> = g
            .edges
            .iter()
            .map(|e| {
                format!(
                    "{} -> {}",
                    g.modules[e.from as usize], g.modules[e.to as usize]
                )
            })
            .collect();
        v.sort();
        v
    }

    fn external(&self) -> Vec<String> {
        let a = self.default_analysis();
        let mut v: Vec<String> = a.graph.external.iter().map(|x| x.module.clone()).collect();
        v.sort();
        v.dedup();
        v
    }
}

impl Drop for Fx {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn python_extraction() {
    let src = "import os, a.b as c\nfrom . import x, y as z\nfrom ..pkg.mod import (q,\n  r)\nfrom m import *\nfrom __future__ import annotations\n\
               def f():\n    import lazy\nif TYPE_CHECKING:\n    from t import T\nelse:\n    import notype\n# import fake\ns = 'import fake2'\n";
    let v = imps(Lang::Python, src);
    assert_eq!(
        triples(&v),
        vec![
            ("os", "", 0),
            ("a.b", "", 0),
            (".", "x,y", 0),
            ("..pkg.mod", "q,r", 0),
            ("m", "*", 0),
            ("lazy", "", LAZY),
            ("t", "T", TYPE_CHECKING),
            ("notype", "", 0),
        ]
    );
    assert_eq!(v[3].line, 3);
}

#[test]
fn script_extraction() {
    let src = r#"import a from "./a";
import type { T } from "./types";
import { type U, type V } from "./uv";
import { type W, X } from "./wx";
import "./side";
export * from "./re";
export type { Y } from "./ty";
export const k = 1;
const m = require("./req");
const d = await import("./dyn");
const t = import(`./tmpl`);
const n = import(`./${x}`);
import fs = require("fs");
// import z from "./comment";
const s = "import q from './str'";
"#;
    let v = imps(Lang::TypeScript, src);
    let got: Vec<(&str, u8)> = v.iter().map(|i| (i.spec.as_str(), i.flags)).collect();
    assert_eq!(
        got,
        vec![
            ("./a", 0),
            ("./types", TYPE_ONLY),
            ("./uv", TYPE_ONLY),
            ("./wx", 0),
            ("./side", 0),
            ("./re", REEXPORT),
            ("./ty", REEXPORT | TYPE_ONLY),
            ("./req", REQUIRE),
            ("./dyn", DYNAMIC),
            ("./tmpl", DYNAMIC),
            ("fs", REQUIRE),
        ]
    );
    assert_eq!(
        specs(
            Lang::JavaScript,
            "const a = require('x'); obj.require('y'); require(a);"
        ),
        vec!["x"]
    );
}

#[test]
fn rust_extraction() {
    let src = "use std::io;\nuse crate::a::{b, c::{d, e as f}, self};\npub(crate) use super::*;\nmod m;\nmod inline { use super::g; mod deep; }\nextern crate serde;\nfn user() { let used = 1; }\n";
    let v = imps(Lang::Rust, src);
    assert_eq!(
        triples(&v),
        vec![
            ("std::io", "", 0),
            ("crate::a::b", "", 0),
            ("crate::a::c::d", "", 0),
            ("crate::a::c::e", "", 0),
            ("crate::a", "", 0),
            ("super::*", "", 0),
            ("m", "", RUST_MOD),
            ("super::g", "inline", 0),
            ("deep", "inline", RUST_MOD),
            ("serde", "", 0),
        ]
    );
}

#[test]
fn python_resolution() {
    let fx = Fx::new(
        "py",
        &[
            ("src/pkg/__init__.py", "from .core import run\n"),
            (
                "src/pkg/core.py",
                "from . import util\nfrom pkg.sub import thing\nimport requests\n",
            ),
            (
                "src/pkg/util.py",
                "from .sub.leaf import X\nfrom ..outside import y\n",
            ),
            ("src/pkg/sub/__init__.py", "thing = 1\n"),
            (
                "src/pkg/sub/leaf.py",
                "from pkg import util, missing_attr\nimport pkg.sub.leaf.Cls\n",
            ),
            (
                "tests/test_core.py",
                "import helpers\nfrom pkg.core import run\n",
            ),
            ("tests/helpers.py", "import os\n"),
            ("scripts/ns/tool.py", "import pkg\n"),
        ],
    );
    assert_eq!(
        fx.edges(),
        vec![
            "scripts/ns/tool.py -> src/pkg/__init__.py",
            "src/pkg/__init__.py -> src/pkg/core.py",
            "src/pkg/core.py -> src/pkg/sub/__init__.py",
            "src/pkg/core.py -> src/pkg/util.py",
            "src/pkg/sub/leaf.py -> src/pkg/__init__.py",
            "src/pkg/sub/leaf.py -> src/pkg/util.py",
            "src/pkg/util.py -> src/pkg/sub/leaf.py",
            "tests/test_core.py -> src/pkg/core.py",
            "tests/test_core.py -> tests/helpers.py",
        ]
    );
    assert_eq!(fx.external(), vec!["os", "requests"]);
    let a = fx.default_analysis();
    assert_eq!(a.graph.unresolved.len(), 1, "{:?}", a.graph.unresolved);
}

#[test]
fn script_resolution() {
    let fx = Fx::new(
        "ts",
        &[
            (
                "tsconfig.json",
                "{\n // comment\n \"compilerOptions\": { \"baseUrl\": \".\", \"paths\": { \"@/*\": [\"src/*\"], \"#cfg\": [\"src/config/index.ts\"] }, },\n}\n",
            ),
            (
                "src/app.ts",
                "import { a } from './lib/a.js';\nimport b from '@/lib/b';\nimport cfg from '#cfg';\nimport idx from './lib';\nimport u from 'src/lib/u';\nimport r from 'react';\nimport s from '@scope/pkg/sub';\nimport fs from 'node:fs/promises';\nimport p from 'path';\nimport './style.css';\nimport w from 'workspace-lib/feature';\nimport m from './missing';\nimport q from './queries/x.scm?raw';\nimport deb from 'lodash.debounce';\n",
            ),
            ("src/lib/a.ts", "export const a = 1;\n"),
            ("src/lib/b.tsx", "export default 1;\n"),
            ("src/lib/index.ts", "export * from './a';\n"),
            ("src/lib/u.mts", "export default 1;\n"),
            ("src/config/index.ts", "export default {};\n"),
            (
                "packages/wl/package.json",
                "{\"name\": \"workspace-lib\", \"exports\": {\"./*\": {\"source\": \"./src/*.ts\", \"import\": \"./dist/*.js\"}}}",
            ),
            ("packages/wl/src/feature.ts", "export {};\n"),
            (
                "packages/wl/src/x.js",
                "module.exports = require('./y.cjs');\n",
            ),
            ("packages/wl/src/y.cjs", "\n"),
        ],
    );
    assert_eq!(
        fx.edges(),
        vec![
            "packages/wl/src/x.js -> packages/wl/src/y.cjs",
            "src/app.ts -> packages/wl/src/feature.ts",
            "src/app.ts -> src/config/index.ts",
            "src/app.ts -> src/lib/a.ts",
            "src/app.ts -> src/lib/b.tsx",
            "src/app.ts -> src/lib/index.ts",
            "src/app.ts -> src/lib/u.mts",
            "src/lib/index.ts -> src/lib/a.ts",
        ]
    );
    assert_eq!(
        fx.external(),
        vec![
            "@scope/pkg",
            "lodash.debounce",
            "node:fs",
            "node:path",
            "react"
        ]
    );
    let a = fx.default_analysis();
    assert_eq!(a.graph.unresolved.len(), 1);
}

#[test]
fn rust_resolution() {
    let fx = Fx::new(
        "rs",
        &[
            ("Cargo.toml", "[package]\nname = \"my-crate\"\n"),
            ("src/lib.rs", "pub mod a;\npub mod b;\npub use a::Thing;\n"),
            ("src/main.rs", "use my_crate::b::run;\nmod cli;\n"),
            ("src/cli.rs", "use crate::cli2;\n"),
            (
                "src/a.rs",
                "mod inner;\nuse crate::b::{self, B};\npub struct Thing;\n#[cfg(test)]\nmod tests { use super::*; use super::super::b::B; }\n",
            ),
            (
                "src/a/inner.rs",
                "use super::Thing;\nuse super::super::b;\nuse self::deeper::X;\n",
            ),
            (
                "src/b/mod.rs",
                "use crate::a::inner::Z;\nuse std::fmt;\nuse serde::Serialize;\nuse crate::Thing;\n",
            ),
            ("tests/it.rs", "use my_crate::a::Thing;\nmod common;\n"),
            ("tests/common/mod.rs", "\n"),
        ],
    );
    let mut cfg = ArchConfig::default();
    let all = fx.edges();
    assert_eq!(
        all,
        vec![
            "src/a.rs -> src/a/inner.rs",
            "src/a.rs -> src/b/mod.rs",
            "src/a/inner.rs -> src/a.rs",
            "src/a/inner.rs -> src/b/mod.rs",
            "src/b/mod.rs -> src/a/inner.rs",
            "src/b/mod.rs -> src/lib.rs",
            "src/cli.rs -> src/main.rs",
            "src/lib.rs -> src/a.rs",
            "src/lib.rs -> src/b/mod.rs",
            "src/main.rs -> src/b/mod.rs",
            "src/main.rs -> src/cli.rs",
            "tests/it.rs -> src/a.rs",
            "tests/it.rs -> tests/common/mod.rs",
        ]
    );
    let ext = fx.external();
    assert_eq!(ext, vec!["serde", "std"]);
    let a = fx.analysis(&cfg);
    assert_eq!(a.summary.cycle_groups.len(), 1);
    assert_eq!(
        a.summary.cycle_groups[0].modules,
        vec!["src/a.rs", "src/a/inner.rs", "src/b/mod.rs", "src/lib.rs"]
    );
    cfg.rust_mod = Include::Include;
    let b = fx.analysis(&cfg);
    assert!(b.summary.cyclic_modules > a.summary.cyclic_modules);
}

#[test]
fn cycles_cut_and_cyclicity() {
    let adj: Vec<Vec<u32>> = vec![vec![1], vec![2], vec![0, 3], vec![1], vec![]];
    let groups = graph::cycle_groups(&adj);
    assert_eq!(groups, vec![vec![0, 1, 2, 3]]);
    let c = graph::cut_group(&adj, &groups[0], 1000, |_, _| (1, 0));
    assert_eq!(c.cycles, 2);
    assert!(c.complete);
    assert_eq!(c.cut, vec![(1, 2, 2)]);
    let one: Vec<Vec<u32>> = vec![(0..50).collect()];
    assert!((relative_cyclicity(&one, 50) - 100.0).abs() < 1e-9);
    let pairs: Vec<Vec<u32>> = (0..25).map(|i| vec![2 * i, 2 * i + 1]).collect();
    assert!((relative_cyclicity(&pairs, 50) - 20.0).abs() < 1e-9);
}

#[test]
fn cut_is_feedback_set_on_dense_group() {
    let n = 7u32;
    let adj: Vec<Vec<u32>> = (0..n)
        .map(|u| (0..n).filter(|&v| v != u).collect())
        .collect();
    let members: Vec<u32> = (0..n).collect();
    for cap in [5, 100_000] {
        let c = graph::cut_group(&adj, &members, cap, |_, _| (1, 0));
        let cut: HashSet<(u32, u32)> = c.cut.iter().map(|e| (e.0, e.1)).collect();
        let rest: Vec<Vec<u32>> = (0..n)
            .map(|u| {
                adj[u as usize]
                    .iter()
                    .copied()
                    .filter(|&v| !cut.contains(&(u, v)))
                    .collect()
            })
            .collect();
        assert!(graph::cycle_groups(&rest).is_empty());
        assert_eq!(c.cut.len(), 21, "cap {cap}");
        assert_eq!(c.complete, cap > 5);
    }
}

#[test]
fn type_only_and_deferred_are_separate_and_configurable() {
    let fx = Fx::new(
        "kinds",
        &[
            (
                "a.ts",
                "import type { B } from './b';\nexport const a = 1;\n",
            ),
            ("b.ts", "import { a } from './a';\nexport type B = 1;\n"),
            ("p/__init__.py", ""),
            ("p/x.py", "from p import y\n"),
            ("p/y.py", "def f():\n    from p import x\n"),
        ],
    );
    let a = fx.default_analysis();
    assert_eq!(a.summary.cycle_groups.len(), 0);
    assert_eq!(a.summary.cycle_groups_all_edges, 2);
    assert_eq!(a.summary.edges_by_kind.get("type"), Some(&1));
    assert_eq!(a.summary.edges_by_kind.get("deferred"), Some(&1));
    let mut cfg = ArchConfig {
        type_only: Include::Include,
        ..Default::default()
    };
    let b = fx.analysis(&cfg);
    assert_eq!(b.summary.cycle_groups.len(), 1);
    assert_eq!(b.summary.cycle_groups[0].modules, vec!["a.ts", "b.ts"]);
    cfg.deferred = Include::Include;
    assert_eq!(fx.analysis(&cfg).summary.cycle_groups.len(), 2);
}

#[test]
fn findings_have_stable_fingerprints() {
    let files = [
        ("src/api/h.py", "from src.core import m\n"),
        ("src/core/__init__.py", ""),
        ("src/core/m.py", "import src.api.h\nimport requests\n"),
        ("src/api/__init__.py", ""),
        ("src/__init__.py", ""),
    ];
    let toml = "[architecture]\nlayers = [{ name = \"api\", paths = \"src/api\" }, { name = \"core\", paths = [\"src/core/**\"] }]\nforbid = [{ from = \"src/core/**\", to = \"requests\", reason = \"no HTTP in core\" }]\n";
    let cfg = ArchConfig::from_toml(toml).unwrap();
    let fx = Fx::new("rules", &files);
    let a = fx.analysis(&cfg);
    let mut got: Vec<(String, String, Option<String>)> = a
        .findings
        .iter()
        .map(|f| (f.rule.clone(), f.path.clone(), f.symbol.clone()))
        .collect();
    got.sort();
    assert_eq!(
        got,
        vec![
            ("architecture/cycle".into(), "src/api/h.py".into(), None),
            (
                "architecture/forbidden-dependency".into(),
                "src/core/m.py".into(),
                Some("requests".into())
            ),
            (
                "architecture/forbidden-dependency".into(),
                "src/core/m.py".into(),
                Some("src/api/h.py".into())
            ),
        ]
    );
    let fx2 = Fx::new(
        "rules2",
        &[
            ("src/api/h.py", "\n\nimport os\nfrom src.core import m\n"),
            ("src/core/__init__.py", ""),
            ("src/core/m.py", "import requests\n\nimport src.api.h\n"),
            ("src/api/__init__.py", ""),
            ("src/__init__.py", ""),
        ],
    );
    let b = fx2.analysis(&cfg);
    let fp = |v: &[Finding]| {
        let mut x: Vec<String> = v.iter().map(|f| f.fingerprint.clone()).collect();
        x.sort();
        x
    };
    assert_eq!(fp(&a.findings), fp(&b.findings));
    let cut = &a.summary.cycle_groups[0].cut;
    assert_eq!(
        (cut[0].from.as_str(), cut[0].to.as_str()),
        ("src/core/m.py", "src/api/h.py")
    );
    assert!(
        a.findings
            .iter()
            .zip(&b.findings)
            .any(|(x, y)| x.line != y.line)
    );
}

#[test]
fn wide_directory() {
    let mut files: Vec<(String, &str)> = (0..14).map(|i| (format!("d/f{i}.py"), "")).collect();
    files.push(("d/sub/x.py".into(), ""));
    files.push(("d/sub2/deep/y.py".into(), ""));
    let fx = Fx::new("wide", &files);
    let a = fx.default_analysis();
    let w: Vec<&Finding> = a
        .findings
        .iter()
        .filter(|f| f.rule == RULE_WIDE_DIR)
        .collect();
    assert_eq!(w.len(), 1);
    assert_eq!(w[0].path, "d");
    assert_eq!(w[0].value, 16.0);
}

#[test]
fn config_parses_and_defaults() {
    let c = ArchConfig::from_toml("[ccn]\nwarn = 3\n").unwrap();
    assert_eq!(c, ArchConfig::default());
    let c = ArchConfig::from_toml("[architecture]\ntype_only = \"include\"\nwide_directory = 0\n")
        .unwrap();
    assert_eq!(c.type_only, Include::Include);
    assert_eq!(c.wide_directory, 0);
    assert!(ArchConfig::from_toml("[architecture]\ntype_only = \"maybe\"\n").is_err());
    let m = Matcher::new(&["src/api".into(), "lib/**/*.ts".into()]).unwrap();
    assert!(m.is_match("src/api/x.py") && m.is_match("src/api"));
    assert!(!m.is_match("src/apix/y.py"));
    assert!(m.is_match("lib/a/b/c.ts") && !m.is_match("lib/a/b/c.tsx"));
}

#[test]
fn jsonc() {
    let s = "{\n  // c\n  \"a\": \"x // not a comment\", /* b */\n  \"b\": [1, 2,],\n}";
    let v: serde_json::Value = serde_json::from_str(&resolve::strip_jsonc(s)).unwrap();
    assert_eq!(v["a"], "x // not a comment");
    assert_eq!(v["b"].as_array().unwrap().len(), 2);
}

#[test]
fn modularity_violations_need_no_import_path() {
    let fx = Fx::new(
        "modv",
        &[("a.py", "import b\n"), ("b.py", ""), ("c.py", "")],
    );
    let h = HistoryReport {
        commits_scanned: 10,
        files: vec![],
        coupling: vec![
            crate::model::Coupling {
                a: "a.py".into(),
                b: "b.py".into(),
                shared: 5,
                degree: 80.0,
            },
            crate::model::Coupling {
                a: "a.py".into(),
                b: "c.py".into(),
                shared: 4,
                degree: 60.0,
            },
        ],
        ..Default::default()
    };
    let a = analyze(&fx.dir, &fx.metrics(), &ArchConfig::default(), Some(&h)).unwrap();
    let v: Vec<(&str, &str)> = a
        .summary
        .modularity_violations
        .iter()
        .map(|m| (m.a.as_str(), m.b.as_str()))
        .collect();
    assert_eq!(v, vec![("a.py", "c.py")]);
}

#[test]
fn python_namespace_dir_does_not_shadow_installed_package() {
    let fx = Fx::new(
        "pyns",
        &[
            ("src/pkg/__init__.py", ""),
            (
                "src/pkg/a.py",
                "import opentelemetry.sdk.trace\nimport opentelemetry.notes\nfrom opentelemetry import notes\n",
            ),
            ("src/opentelemetry/notes.py", ""),
        ],
    );
    assert_eq!(
        fx.edges(),
        vec!["src/pkg/a.py -> src/opentelemetry/notes.py"]
    );
    assert_eq!(fx.external(), vec!["opentelemetry"]);
}

#[test]
fn memo_reuses_and_invalidates_on_config_change() {
    let fx = Fx::new(
        "memo",
        &[
            (
                "tsconfig.json",
                "{\"compilerOptions\": {\"paths\": {\"@/*\": [\"src/*\"]}}}",
            ),
            ("src/a.ts", "import b from '@/b';\n"),
            ("src/b.ts", "import a from './a';\n"),
        ],
    );
    let cache = crate::cache::Cache::open(fx.dir.join(".cache"));
    let files = fx.metrics();
    let cfg = ArchConfig::default();
    let (s1, f1) = analyze_cached(&fx.dir, &files, &cfg, None, &cache).unwrap();
    assert_eq!(s1.cycle_groups.len(), 1);
    let (s2, f2) = analyze_cached(&fx.dir, &files, &cfg, None, &cache).unwrap();
    assert_eq!(
        serde_json::to_value(&s1).unwrap(),
        serde_json::to_value(&s2).unwrap()
    );
    assert_eq!(f1.len(), f2.len());
    std::fs::write(fx.dir.join("tsconfig.json"), "{\"compilerOptions\": {}}").unwrap();
    let (s3, _) = analyze_cached(&fx.dir, &files, &cfg, None, &cache).unwrap();
    assert_eq!(s3.cycle_groups.len(), 0);
    assert_eq!(s3.external_imports, 1);
}

#[test]
fn jvm_and_dart_resolution() {
    let fx = Fx::new(
        "jvm_dart",
        &[
            ("src/a/b/C.java", "package a.b;\nclass C {}\n"),
            ("src/a/b/List.java", "package a.b;\nclass List {}\n"),
            (
                "src/a/M.java",
                "import java.util.List;\nimport a.b.C.Inner;\nimport a.b.Missing;\nimport a.b.*;\nclass M {}\n",
            ),
            ("pkgs/h/lib/h.dart", "void h() {}\n"),
            (
                "app/main.dart",
                "import 'package:h/h.dart';\nimport 'package:other/h.dart';\n",
            ),
        ],
    );
    assert_eq!(
        fx.edges(),
        [
            "app/main.dart -> pkgs/h/lib/h.dart",
            "src/a/M.java -> src/a/b/C.java",
            "src/a/M.java -> src/a/b/List.java",
        ]
    );
    assert_eq!(fx.external(), ["java", "other"]);
}
