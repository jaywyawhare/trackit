use super::{Edge, ExtRef, Graph, ancestors, extract, parent, within};
use crate::model::{FileMetrics, Import, Lang};
use rayon::prelude::*;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::Path;

enum Res {
    File(u32),
    Files(Vec<u32>),
    External(String),
    Unresolved,
    Skip,
}

impl Res {
    /// The file `i`, or unresolved when there is none.
    fn found(i: Option<u32>) -> Res {
        i.map_or(Res::Unresolved, Res::File)
    }

    /// One or several files, or None when `v` is empty.
    fn many(v: Vec<u32>) -> Option<Res> {
        match v[..] {
            [] => None,
            [i] => Some(Res::File(i)),
            _ => Some(Res::Files(v)),
        }
    }
}

/// Languages whose imports name packages and types.
fn namespaced(l: Lang) -> bool {
    matches!(
        l,
        Lang::Java | Lang::Kotlin | Lang::Scala | Lang::Groovy | Lang::CSharp
    )
}

/// First `/`-separated segment of `p`.
fn head(p: &str) -> &str {
    p.split('/').next().unwrap_or(p)
}

/// Last `/`-separated segment of `p`.
fn base_name(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

/// `p` and every suffix of it that starts after a `/`.
fn tails(p: &str) -> impl Iterator<Item = &str> {
    std::iter::once(p).chain(p.match_indices('/').map(|(i, _)| &p[i + 1..]))
}

/// `p` without the extension of its last segment.
fn strip_ext(p: &str) -> &str {
    match p.rsplit_once('.') {
        Some((s, e)) if !e.contains('/') && !s.is_empty() && !s.ends_with('/') => s,
        _ => p,
    }
}

/// Matches `s` against a `pre*suf` pattern, returning the length of `pre` and what `*` covers.
fn wildcard<'s>(pat: &str, s: &'s str) -> Option<(usize, &'s str)> {
    let (pre, suf) = pat.split_once('*')?;
    (s.len() >= pre.len() + suf.len() && s.starts_with(pre) && s.ends_with(suf))
        .then(|| (pre.len(), &s[pre.len()..s.len() - suf.len()]))
}

/// The string items of a JSON array.
fn strings(v: &[Value]) -> Vec<String> {
    v.iter()
        .filter_map(|x| x.as_str().map(String::from))
        .collect()
}

/// Value found at `dir` or its nearest ancestor where `probe` stops, memoized for every directory walked.
fn nearest<T: Clone>(
    memo: &mut HashMap<String, Option<T>>,
    dir: &str,
    mut probe: impl FnMut(&str) -> Option<Option<T>>,
) -> Option<T> {
    let mut chain = Vec::new();
    let mut found = None;
    for d in ancestors(dir) {
        if let Some(v) = memo.get(d) {
            found = v.clone();
            break;
        }
        chain.push(d);
        if let Some(v) = probe(d) {
            found = v;
            break;
        }
    }
    for d in chain {
        memo.insert(d.to_string(), found.clone());
    }
    found
}

/// Joins `a` and `b` with a `/`, skipping an empty side.
fn join(a: &str, b: &str) -> String {
    match (a.is_empty(), b.is_empty()) {
        (true, _) => b.to_string(),
        (_, true) => a.to_string(),
        _ => format!("{a}/{b}"),
    }
}

/// Joins `rel` onto directory `base`, folding `.` and `..`; None when it leaves the repo.
fn normalize(base: &str, rel: &str) -> Option<String> {
    let mut parts: Vec<&str> = base.split('/').filter(|s| !s.is_empty()).collect();
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    Some(parts.join("/"))
}

const PY_EXTS: &[&str] = &[".py", ".pyi"];

const TS_EXTS: &[&str] = &[
    ".ts", ".tsx", ".d.ts", ".js", ".jsx", ".mjs", ".cjs", ".mts", ".cts", ".d.mts", ".d.cts",
];

const ASSET_EXTS: &[&str] = &[
    ".json", ".css", ".scss", ".sass", ".less", ".svg", ".png", ".jpg", ".jpeg", ".gif", ".webp",
    ".ico", ".html", ".md", ".mdx", ".txt", ".wasm", ".node", ".vue", ".svelte", ".astro", ".yaml",
    ".yml", ".graphql", ".gql", ".woff", ".woff2", ".ttf",
];

const NODE_BUILTINS: &[&str] = &[
    "assert",
    "async_hooks",
    "buffer",
    "child_process",
    "cluster",
    "console",
    "constants",
    "crypto",
    "dgram",
    "diagnostics_channel",
    "dns",
    "domain",
    "events",
    "fs",
    "http",
    "http2",
    "https",
    "inspector",
    "module",
    "net",
    "os",
    "path",
    "perf_hooks",
    "process",
    "punycode",
    "querystring",
    "readline",
    "repl",
    "stream",
    "string_decoder",
    "sys",
    "timers",
    "tls",
    "trace_events",
    "tty",
    "url",
    "util",
    "v8",
    "vm",
    "wasi",
    "worker_threads",
    "zlib",
    "test",
];

#[derive(Default, Clone)]
struct TsCfg {
    paths_base: String,
    paths: Vec<(String, Vec<String>)>,
    base_url: Option<String>,
    conditions: Vec<String>,
}

struct Pkg {
    name: String,
    dir: String,
    json: Value,
}

struct RustFile {
    moddir: String,
    path: Vec<String>,
    crate_dir: String,
    crate_file: Option<u32>,
    lib: Option<(String, u32, String)>,
}

#[derive(Default)]
struct Ctx<'a> {
    paths: Vec<&'a str>,
    files: HashMap<&'a str, u32>,
    dirs: HashSet<String>,
    py_root: HashMap<u32, String>,
    py_roots: Vec<String>,
    py_top: HashMap<String, Vec<usize>>,
    ts_cfg: HashMap<String, Option<usize>>,
    ts_cfgs: Vec<TsCfg>,
    pkgs: Vec<Pkg>,
    rust: HashMap<u32, RustFile>,
    extra: Vec<String>,
    gen_stem: HashMap<String, Vec<u32>>,
    gen_dir: HashMap<String, Vec<u32>>,
    ns_dir: HashMap<String, Vec<u32>>,
    dart_pkg: Option<String>,
}

fn read_json(root: &Path, rel: &str) -> Option<Value> {
    let s = std::fs::read_to_string(root.join(rel)).ok()?;
    serde_json::from_str(&strip_jsonc(&s)).ok()
}

/// JSON with comments and trailing commas (tsconfig style) to plain JSON.
pub fn strip_jsonc(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'"' {
            let st = i;
            i += 1;
            while i < b.len() && b[i] != b'"' {
                i += if b[i] == b'\\' { 2 } else { 1 };
            }
            i = (i + 1).min(b.len());
            out.push_str(&s[st..i]);
        } else if let Some(end) = comment_end(b, i) {
            i = end;
        } else if c == b',' {
            if !matches!(next_json_byte(&b[i + 1..]), Some(b'}') | Some(b']')) {
                out.push(',');
            }
            i += 1;
        } else {
            let st = i;
            i += 1;
            while i < b.len() && !matches!(b[i], b'"' | b'/' | b',') {
                i += 1;
            }
            out.push_str(&s[st..i]);
        }
    }
    out
}

/// End of the `//` or `/* */` comment starting at `i`, if one does.
fn comment_end(b: &[u8], i: usize) -> Option<usize> {
    let rest = &b[i..];
    if rest.starts_with(b"//") {
        Some(memchr::memchr(b'\n', rest).map_or(b.len(), |e| i + e))
    } else if rest.starts_with(b"/*") {
        Some(memchr::memmem::find(&rest[2..], b"*/").map_or(b.len(), |e| i + e + 4))
    } else {
        None
    }
}

/// First byte after whitespace and comments.
fn next_json_byte(b: &[u8]) -> Option<u8> {
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_whitespace() {
            i += 1;
        } else if let Some(end) = comment_end(b, i) {
            i = end;
        } else {
            return Some(b[i]);
        }
    }
    None
}

impl<'a> Ctx<'a> {
    fn new(root: &Path, files: &[&'a FileMetrics]) -> Ctx<'a> {
        let ids: HashMap<&str, u32> = files
            .iter()
            .enumerate()
            .map(|(i, f)| (f.path.as_str(), i as u32))
            .collect();
        let mut dirs = HashSet::new();
        for f in files {
            for d in ancestors(parent(&f.path)) {
                if !dirs.insert(d.to_string()) {
                    break;
                }
            }
        }
        let pubspec = std::fs::read_to_string(root.join("pubspec.yaml")).ok();
        let mut cx = Ctx {
            paths: files.iter().map(|f| f.path.as_str()).collect(),
            files: ids,
            dirs,
            dart_pkg: pubspec.and_then(|s| {
                let name = s.lines().find_map(|l| l.strip_prefix("name:"))?;
                Some(name.trim().to_string())
            }),
            ..Default::default()
        };
        cx.init_generic(files);
        cx.init_python(files);
        cx.init_ts(root, files);
        cx.init_rust(root, files);
        cx
    }

    fn init_generic(&mut self, files: &[&'a FileMetrics]) {
        for (i, f) in files.iter().enumerate() {
            if crate::langs::spec(f.lang).is_none() {
                continue;
            }
            let i = i as u32;
            if namespaced(f.lang) {
                let dir = match f.lang {
                    Lang::CSharp => parent(&f.path).replace('.', "/"),
                    _ => parent(&f.path).to_string(),
                };
                for tail in tails(&dir) {
                    self.ns_dir.entry(tail.to_string()).or_default().push(i);
                }
            }
            self.gen_dir
                .entry(parent(&f.path).to_string())
                .or_default()
                .push(i);
            let stem = strip_ext(&f.path);
            let init = (f.lang == Lang::Lua)
                .then(|| stem.strip_suffix("/init"))
                .flatten();
            for tail in [Some(stem), init].into_iter().flatten().flat_map(tails) {
                self.gen_stem.entry(tail.to_string()).or_default().push(i);
            }
        }
    }

    /// Resolve a `/`-separated spec for spec-driven languages: relative to the importer, by path tail, else external.
    fn generic(&self, from: u32, spec: &str) -> Res {
        if spec.is_empty() {
            return Res::Skip;
        }
        let own = self.path(from);
        let ext = |p: &'a str| p.rsplit_once('.').map(|x| x.1);
        let same_lang = |i: &u32| {
            let p = self.path(*i);
            crate::lang::detect(own) == crate::lang::detect(p) || ext(own) == ext(p)
        };
        let fn_hooks = crate::lang::detect(own).and_then(crate::langs::fn_hooks);
        let pick = |v: &Vec<u32>| -> Option<Res> {
            let same: Vec<u32> = v.iter().copied().filter(same_lang).collect();
            let mut v = if same.is_empty() { v.clone() } else { same };
            if fn_hooks.is_some() && v.len() > 1 {
                let near = |i: u32| {
                    let dirs = parent(own).split('/');
                    dirs.zip(parent(self.path(i)).split('/'))
                        .take_while(|(a, b)| a == b)
                        .count()
                };
                let best = v.iter().map(|&i| near(i)).max().unwrap_or(0);
                v.retain(|&i| near(i) == best);
            }
            Res::many(v)
        };
        if (spec.starts_with("./") || spec.starts_with("../"))
            && let Some(p) = self.relative(from, spec)
        {
            if let Some(i) = self.id(&p) {
                return Res::File(i);
            }
            if let Some(i) = self.id(&join(&p, "default.nix"))
                && own.ends_with(".nix")
            {
                return Res::File(i);
            }
            if let Some(i) = self.gen_stem.get(strip_ext(&p)).and_then(|v| {
                v.iter()
                    .copied()
                    .find(|&i| self.path(i).starts_with(p.as_str()))
            }) {
                return Res::File(i);
            }
            if let Some(r) = self.gen_dir.get(&p).and_then(pick) {
                return r;
            }
        }
        let bare = spec.trim_start_matches("./").trim_start_matches("../");
        if let Some(i) = self.id(bare) {
            return Res::File(i);
        }
        let stem = |s: &str| self.gen_stem.get(strip_ext(s)).and_then(pick);
        let dir = |d: &str| {
            if fn_hooks.is_some() {
                None
            } else {
                self.gen_dir.get(d).and_then(pick)
            }
        };
        if let Some(r) = stem(bare).or_else(|| dir(bare)) {
            return r;
        }
        if !fn_hooks.is_some_and(|h| h.exact_imports) {
            for tail in tails(bare).skip(1) {
                if let Some(r) = dir(tail).or_else(|| stem(tail)) {
                    return r;
                }
            }
        }
        Res::External(head(bare).to_string())
    }

    /// Resolve a JVM or C# import, which names a package or type, never a path tail (`java.util.List` is not `List.java`).
    fn namespace(&self, from: u32, spec: &str) -> Res {
        if spec.is_empty() {
            return Res::Skip;
        }
        let lang = crate::lang::detect(self.path(from));
        let pick = |v: &Vec<u32>| -> Option<Res> {
            let ns: Vec<u32> = v
                .iter()
                .copied()
                .filter(|&i| {
                    i != from
                        && crate::lang::detect(self.path(i)).is_some_and(|l| {
                            namespaced(l) && (l == Lang::CSharp) == (lang == Some(Lang::CSharp))
                        })
                })
                .collect();
            Res::many(ns)
        };
        let file = |s: &str| self.gen_stem.get(s).and_then(pick);
        let dir = |s: &str| self.ns_dir.get(s).and_then(pick);
        if let Some(r) = file(spec).or_else(|| dir(spec)) {
            return r;
        }
        let upper = |s: &str| base_name(s).starts_with(|c: char| c.is_ascii_uppercase());
        let mut outer = spec;
        while let Some((h, _)) = outer.rsplit_once('/') {
            if upper(h)
                && let Some(r) = file(h)
            {
                return r;
            }
            outer = h;
        }
        let package = parent(spec);
        if matches!(lang, Some(Lang::Kotlin | Lang::Scala))
            && package.contains('/')
            && let Some(r) = dir(package)
        {
            return r;
        }
        let mut segs = spec.split('/');
        let root = segs.next().unwrap_or(spec);
        match segs.next() {
            Some(second) if self.ns_dir.contains_key(&format!("{root}/{second}")) => {
                Res::Unresolved
            }
            _ => Res::External(root.to_string()),
        }
    }

    /// Resolve a Dart import: relative paths, `dart:` libraries, and `package:p/x` as `p/lib/x` (`lib/x` for the root).
    fn dart(&self, from: u32, spec: &str) -> Res {
        if spec.starts_with("dart:") {
            return Res::External(spec.to_string());
        }
        let Some(rest) = spec.strip_prefix("package:") else {
            return Res::found(self.relative(from, spec).and_then(|p| self.id(&p)));
        };
        let (pkg, path) = rest.split_once('/').unwrap_or((rest, ""));
        let path = path.strip_suffix(".dart").unwrap_or(path);
        let lib = format!("{pkg}/lib/{path}");
        if let Some(&i) = self.gen_stem.get(&lib).and_then(|v| v.first()) {
            return Res::File(i);
        }
        if self.dart_pkg.as_deref() == Some(pkg) {
            return Res::found(self.id(&format!("lib/{path}.dart")));
        }
        Res::External(pkg.to_string())
    }

    fn id(&self, p: &str) -> Option<u32> {
        self.files.get(p).copied()
    }

    fn path(&self, i: u32) -> &'a str {
        self.paths[i as usize]
    }

    /// `spec` joined onto the directory of file `from`.
    fn relative(&self, from: u32, spec: &str) -> Option<String> {
        normalize(parent(self.path(from)), spec)
    }

    /// The first file named `stem` plus one of `exts`, built in `buf`.
    fn probe(&self, buf: &mut String, stem: &str, exts: &[&str]) -> Option<u32> {
        exts.iter().find_map(|e| {
            buf.clear();
            buf.push_str(stem);
            buf.push_str(e);
            self.id(buf)
        })
    }

    /// The `__init__` file of the Python package directory `dir`.
    fn py_init(&self, buf: &mut String, dir: &str) -> Option<u32> {
        self.probe(buf, &join(dir, "__init__"), PY_EXTS)
    }

    fn init_python(&mut self, files: &[&FileMetrics]) {
        let mut roots: HashMap<String, usize> = HashMap::new();
        let mut buf = String::new();
        for (i, f) in files.iter().enumerate() {
            if f.lang != Lang::Python {
                continue;
            }
            let mut d = parent(&f.path);
            let mut depth = 0;
            while !d.is_empty() && self.py_init(&mut buf, d).is_some() {
                d = parent(d);
                depth += 1;
            }
            if depth > 0 {
                *roots.entry(d.to_string()).or_default() += 1;
            }
            self.py_root.insert(i as u32, d.to_string());
        }
        let mut r: Vec<(String, usize)> = roots.into_iter().collect();
        for extra in ["", "src"] {
            if self.dirs.contains(extra) && !r.iter().any(|(p, _)| p == extra) {
                r.push((extra.to_string(), 0));
            }
        }
        r.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        self.py_roots = r.into_iter().map(|x| x.0).collect();
        let ix: HashMap<&str, usize> = self
            .py_roots
            .iter()
            .enumerate()
            .map(|(i, r)| (r.as_str(), i))
            .collect();
        let mut top: HashMap<String, Vec<usize>> = HashMap::new();
        for f in files.iter().filter(|f| f.lang == Lang::Python) {
            let p = f.path.as_str();
            for rest in tails(p) {
                let dir = &p[..(p.len() - rest.len()).saturating_sub(1)];
                let Some(&r) = ix.get(dir) else { continue };
                let name = head(rest);
                let name = name
                    .strip_suffix(".pyi")
                    .or(name.strip_suffix(".py"))
                    .unwrap_or(name);
                let v = top.entry(name.to_string()).or_default();
                if !v.contains(&r) {
                    v.push(r);
                }
            }
        }
        for v in top.values_mut() {
            v.sort_unstable();
        }
        self.py_top = top;
    }

    fn py_module(&self, base: &str, parts: &[&str]) -> Option<u32> {
        let p = join(base, &parts.join("/"));
        let mut buf = String::with_capacity(p.len() + 13);
        if !parts.is_empty()
            && let Some(i) = self.probe(&mut buf, &p, PY_EXTS)
        {
            return Some(i);
        }
        self.py_init(&mut buf, &p)
    }

    /// Resolves `parts` (plus from-import `names`) under the directory `base`.
    fn py_in(&self, base: &str, parts: &[&str], names: &[&str]) -> Res {
        let mut out = Vec::new();
        let mut need_module = names.is_empty();
        for n in names {
            if *n == "*" {
                need_module = true;
                continue;
            }
            match self.py_module(base, &[parts, &[*n]].concat()) {
                Some(f) => out.push(f),
                None => need_module = true,
            }
        }
        if need_module {
            if let Some(m) = self.py_module(base, parts) {
                out.push(m);
            } else if let Some(m) = (1..parts.len())
                .rev()
                .find_map(|k| self.py_module(base, &parts[..k]))
            {
                out.push(m);
            } else if out.is_empty() {
                let dir = join(base, &parts.join("/"));
                return if self.dirs.contains(&dir) {
                    Res::Skip
                } else {
                    Res::Unresolved
                };
            }
        }
        Res::Files(out)
    }

    fn python(&self, from: u32, imp: &Import) -> Res {
        let spec = imp.spec.as_str();
        let level = spec.bytes().take_while(|&b| b == b'.').count();
        let names = split_names(&imp.names);
        let rest: Vec<&str> = spec[level..].split('.').filter(|s| !s.is_empty()).collect();
        if level > 0 {
            return match ancestors(parent(self.path(from))).nth(level - 1) {
                Some(base) => self.py_in(base, &rest, &names),
                None => Res::Unresolved,
            };
        }
        let Some(top) = rest.first() else {
            return Res::Skip;
        };
        let own = self.py_root.get(&from).map(String::as_str).unwrap_or("");
        let others = self
            .py_top
            .get(*top)
            .into_iter()
            .flatten()
            .map(|&r| self.py_roots[r].as_str())
            .filter(|r| *r != own);
        let roots: Vec<&str> = std::iter::once(own).chain(others).collect();
        for r in &roots {
            if self.py_module(r, &[top]).is_some() {
                return self.py_in(r, &rest, &names);
            }
        }
        for r in &roots {
            if self.dirs.contains(&join(r, top))
                && (self.py_module(r, &rest).is_some()
                    || names
                        .iter()
                        .any(|n| self.py_module(r, &[&rest[..], &[*n]].concat()).is_some()))
            {
                return self.py_in(r, &rest, &names);
            }
        }
        Res::External((*top).to_string())
    }

    fn init_ts(&mut self, root: &Path, files: &[&FileMetrics]) {
        let mut ts_dirs: HashSet<&str> = HashSet::new();
        for f in files {
            if matches!(f.lang, Lang::TypeScript | Lang::Tsx | Lang::JavaScript) {
                ts_dirs.insert(parent(&f.path));
            }
        }
        if ts_dirs.is_empty() {
            return;
        }
        let mut pkg_seen: HashSet<&str> = HashSet::new();
        let mut loaded: HashMap<String, Option<usize>> = HashMap::new();
        let mut dirs: Vec<&str> = ts_dirs.into_iter().collect();
        dirs.sort_unstable();
        let mut memo = std::mem::take(&mut self.ts_cfg);
        for d in dirs {
            nearest(&mut memo, d, |cur| {
                let p = ["tsconfig.json", "jsconfig.json"]
                    .iter()
                    .map(|n| join(cur, n))
                    .find(|p| root.join(p).is_file())?;
                if let Some(v) = loaded.get(&p) {
                    return Some(*v);
                }
                let v = load_tsconfig(root, &p, 0, &mut self.extra).map(|c| {
                    self.ts_cfgs.push(c);
                    self.ts_cfgs.len() - 1
                });
                loaded.insert(p, v);
                Some(v)
            });
            for cur in ancestors(d) {
                if !pkg_seen.insert(cur) {
                    break;
                }
                if let Some(json) = read_json(root, &join(cur, "package.json"))
                    && let Some(name) = json.get("name").and_then(Value::as_str)
                {
                    self.pkgs.push(Pkg {
                        name: name.to_string(),
                        dir: cur.to_string(),
                        json,
                    });
                }
            }
        }
        self.ts_cfg = memo;
        self.pkgs.sort_by(|a, b| {
            b.name
                .len()
                .cmp(&a.name.len())
                .then_with(|| a.dir.cmp(&b.dir))
        });
    }

    /// A repo file for path `p` (no extension, a `.js` alias of a `.ts` file, or a directory).
    fn ts_file(&self, p: &str) -> Option<u32> {
        if let Some(i) = self.id(p) {
            return Some(i);
        }
        let mut buf = String::with_capacity(p.len() + 12);
        for (js, alts) in [
            (".js", &[".ts", ".tsx", ".d.ts"][..]),
            (".jsx", &[".tsx"][..]),
            (".mjs", &[".mts", ".d.mts"][..]),
            (".cjs", &[".cts", ".d.cts"][..]),
        ] {
            if let Some(stem) = p.strip_suffix(js)
                && let Some(i) = self.probe(&mut buf, stem, alts)
            {
                return Some(i);
            }
        }
        if let Some(i) = self.probe(&mut buf, p, TS_EXTS) {
            return Some(i);
        }
        if self.dirs.contains(p) {
            return self.probe(&mut buf, &join(p, "index"), TS_EXTS);
        }
        None
    }

    /// A non-code file (stylesheet, JSON, query file, ...), judged by its extension.
    fn is_asset(spec: &str, relative: bool) -> bool {
        let s = spec.to_ascii_lowercase();
        if ASSET_EXTS.iter().any(|e| s.ends_with(e)) {
            return true;
        }
        if !relative {
            return false;
        }
        match base_name(&s).rsplit_once('.') {
            Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() && ext.len() <= 8 => {
                ext.bytes().all(|b| b.is_ascii_alphanumeric())
                    && !matches!(
                        ext,
                        "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts"
                    )
            }
            _ => false,
        }
    }

    fn script(&self, from: u32, spec: &str) -> Res {
        let spec = spec.split('?').next().unwrap_or(spec);
        let spec = match spec.find('#') {
            Some(i) if i > 0 => &spec[..i],
            _ => spec,
        };
        if spec.is_empty() {
            return Res::Skip;
        }
        if spec.starts_with("./") || spec.starts_with("../") || spec == "." || spec == ".." {
            let Some(p) = self.relative(from, spec) else {
                return Res::Unresolved;
            };
            return match self.ts_file(&p) {
                Some(i) => Res::File(i),
                None if Self::is_asset(spec, true) => Res::Skip,
                None => Res::Unresolved,
            };
        }
        if spec.starts_with('/') || spec.contains(':') && !spec.starts_with("node:") {
            return Res::External(spec.to_string());
        }
        if let Some(b) = spec.strip_prefix("node:") {
            return Res::External(format!("node:{}", head(b)));
        }
        let cfg = self
            .ts_cfg
            .get(parent(self.path(from)))
            .copied()
            .flatten()
            .map(|i| &self.ts_cfgs[i]);
        if let Some(c) = cfg {
            let mut best: Option<(usize, &str, &[String])> = None;
            for (pat, targets) in &c.paths {
                let hit = if pat.contains('*') {
                    wildcard(pat, spec)
                } else {
                    (spec == pat).then_some((pat.len(), ""))
                };
                if let Some((n, star)) = hit
                    && best.is_none_or(|b| n > b.0)
                {
                    best = Some((n, star, targets));
                }
            }
            if let Some((_, star, targets)) = best
                && let Some(i) = targets.iter().find_map(|t| {
                    self.ts_file(&normalize(&c.paths_base, &t.replacen('*', star, 1))?)
                })
            {
                return Res::File(i);
            }
            if let Some(b) = &c.base_url
                && let Some(i) = normalize(b, spec).and_then(|p| self.ts_file(&p))
            {
                return Res::File(i);
            }
        }
        if let Some(r) = self.workspace(spec, cfg.map(|c| c.conditions.as_slice()).unwrap_or(&[])) {
            return r;
        }
        if Self::is_asset(spec, false) {
            return Res::Skip;
        }
        let name = if spec.starts_with('@') {
            spec.splitn(3, '/').take(2).collect::<Vec<_>>().join("/")
        } else {
            head(spec).to_string()
        };
        if NODE_BUILTINS.contains(&name.as_str()) {
            return Res::External(format!("node:{name}"));
        }
        Res::External(name)
    }

    /// A workspace package imported by name (`pkg`, `pkg/sub`, `@scope/pkg/sub`).
    fn workspace(&self, spec: &str, conds: &[String]) -> Option<Res> {
        let pkg = self.pkgs.iter().find(|p| within(spec, &p.name))?;
        let sub = if spec.len() == pkg.name.len() {
            ".".to_string()
        } else {
            format!(".{}", &spec[pkg.name.len()..])
        };
        let file = |t: &str| normalize(&pkg.dir, t).and_then(|p| self.ts_file(&p));
        if let Some(exports) = pkg.json.get("exports") {
            let entry = match exports {
                Value::Object(m) if m.keys().any(|k| k.starts_with('.')) => m
                    .get(&sub)
                    .map(|v| (v, ""))
                    .or_else(|| m.iter().find_map(|(k, v)| Some((v, wildcard(k, &sub)?.1)))),
                v if sub == "." => Some((v, "")),
                _ => None,
            };
            let Some((target, star)) = entry else {
                return Some(Res::Unresolved);
            };
            let mut cands = Vec::new();
            export_targets(target, conds, &mut cands);
            return Some(Res::found(
                cands.iter().find_map(|c| file(&c.replace('*', star))),
            ));
        }
        let hit = if sub == "." {
            ["source", "module", "main", "types", "typings"]
                .iter()
                .find_map(|k| file(pkg.json.get(k)?.as_str()?))
                .or_else(|| file("index"))
        } else {
            file(&sub)
        };
        Some(Res::found(hit))
    }

    fn init_rust(&mut self, root: &Path, files: &[&FileMetrics]) {
        let mut crate_of: HashMap<String, Option<(String, String)>> = HashMap::new();
        for (i, f) in files.iter().enumerate() {
            if f.lang != Lang::Rust {
                continue;
            }
            let krate = nearest(&mut crate_of, parent(&f.path), |cur| {
                let s = std::fs::read_to_string(root.join(join(cur, "Cargo.toml"))).ok()?;
                let t = s.parse::<toml::Table>().ok()?;
                let name_of = |k| {
                    t.get(k)
                        .and_then(|x| x.get("name"))
                        .and_then(|n| n.as_str())
                };
                let name = name_of("lib")
                    .or_else(|| name_of("package"))
                    .unwrap_or("")
                    .replace('-', "_");
                Some(Some((cur.to_string(), name)))
            });
            let (cdir, name) = krate.unwrap_or_default();
            let src = join(&cdir, "src");
            let lib_rs = self.id(&join(&src, "lib.rs"));
            let main_rs = self.id(&join(&src, "main.rs"));
            let lib = lib_rs.map(|l| (src.clone(), l, name.clone()));
            let p = f.path.as_str();
            let stem = p.strip_suffix(".rs").unwrap_or(p);
            let file_name = base_name(p);
            let rf = if let Some(rel) =
                p.strip_prefix(&format!("{src}/"))
                    .or(if src.is_empty() { Some(p) } else { None })
                && !rel.starts_with("bin/")
            {
                let rel = rel.strip_suffix(".rs").unwrap_or(rel);
                let mut segs: Vec<String> = rel.split('/').map(str::to_string).collect();
                let is_root = segs.len() == 1 && (segs[0] == "lib" || segs[0] == "main");
                let moddir = if is_root || file_name == "mod.rs" {
                    parent(p).to_string()
                } else {
                    stem.to_string()
                };
                if is_root {
                    segs.clear();
                } else if segs.last().is_some_and(|s| s == "mod") {
                    segs.pop();
                }
                let crate_file = if p.ends_with("/main.rs") && main_rs == Some(i as u32) {
                    main_rs
                } else {
                    lib_rs.or(main_rs)
                };
                RustFile {
                    moddir,
                    path: segs,
                    crate_dir: src.clone(),
                    crate_file,
                    lib,
                }
            } else {
                let is_mod = file_name == "mod.rs";
                let base = if is_mod { parent(parent(p)) } else { parent(p) };
                RustFile {
                    moddir: parent(p).to_string(),
                    path: if is_mod {
                        vec![base_name(parent(p)).to_string()]
                    } else {
                        Vec::new()
                    },
                    crate_dir: base.to_string(),
                    crate_file: (!is_mod).then_some(i as u32),
                    lib,
                }
            };
            self.rust.insert(i as u32, rf);
        }
        let mut roots: Vec<u32> = self
            .rust
            .iter()
            .filter(|(i, rf)| rf.crate_file == Some(**i) && rf.path.is_empty())
            .map(|(i, _)| *i)
            .collect();
        let mut owner: HashMap<u32, u32> = HashMap::new();
        roots.sort_by_key(|r| (!self.paths[*r as usize].ends_with("lib.rs"), *r));
        for r in roots {
            let mut stack = vec![r];
            while let Some(u) = stack.pop() {
                if owner.contains_key(&u) && u != r {
                    continue;
                }
                owner.entry(u).or_insert(r);
                let Some(rf) = self.rust.get(&u) else {
                    continue;
                };
                for imp in files[u as usize]
                    .imports
                    .iter()
                    .filter(|m| m.flags & extract::RUST_MOD != 0)
                {
                    let dir = join(&rf.moddir, &imp.names.replace(',', "/"));
                    if let Some(c) = self.rust_mod_file(&dir, &imp.spec)
                        && !owner.contains_key(&c)
                    {
                        stack.push(c);
                    }
                }
            }
        }
        for (u, r) in owner {
            if let Some(rf) = self.rust.get_mut(&u)
                && !rf.path.is_empty()
            {
                rf.crate_file = Some(r);
            }
        }
    }

    fn rust_mod_file(&self, dir: &str, name: &str) -> Option<u32> {
        let p = join(dir, name);
        let mut buf = String::with_capacity(p.len() + 7);
        self.probe(&mut buf, &p, &[".rs", "/mod.rs"])
    }

    /// Longest prefix of `segs` that names a module file under `dir`, else `fallback`.
    fn rust_from(&self, dir: &str, fallback: Option<u32>, segs: &[&str]) -> Option<u32> {
        for k in (1..=segs.len()).rev() {
            if let Some(i) = self.rust_mod_file(dir, &segs[..k].join("/")) {
                return Some(i);
            }
        }
        fallback
    }

    fn rust(&self, from: u32, imp: &Import) -> Res {
        let Some(rf) = self.rust.get(&from) else {
            return Res::Skip;
        };
        let inline = split_names(&imp.names);
        if imp.flags & extract::RUST_MOD != 0 {
            let dir = join(&rf.moddir, &inline.join("/"));
            return Res::found(self.rust_mod_file(&dir, &imp.spec));
        }
        let mut segs: Vec<&str> = imp.spec.split("::").filter(|s| !s.is_empty()).collect();
        if segs.last() == Some(&"*") {
            segs.pop();
        }
        let Some(&first) = segs.first() else {
            return Res::Skip;
        };
        let r = match first {
            "crate" => self.rust_from(&rf.crate_dir, rf.crate_file, &segs[1..]),
            "self" => {
                if !inline.is_empty() {
                    return Res::Skip;
                }
                self.rust_from(&rf.moddir, Some(from), &segs[1..])
            }
            "super" => {
                let k = segs.iter().take_while(|s| **s == "super").count();
                if k <= inline.len() {
                    return Res::Skip;
                }
                let up = k - inline.len();
                if up > rf.path.len() {
                    return Res::Unresolved;
                }
                let ppath = &rf.path[..rf.path.len() - up];
                let pfile = if ppath.is_empty() {
                    rf.crate_file
                } else {
                    self.rust_from(
                        &rf.crate_dir,
                        None,
                        &ppath.iter().map(String::as_str).collect::<Vec<_>>(),
                    )
                };
                let pdir = join(&rf.crate_dir, &ppath.join("/"));
                self.rust_from(&pdir, pfile, &segs[k..])
            }
            "std" | "core" | "alloc" | "proc_macro" | "test" => {
                return Res::External(first.to_string());
            }
            name => {
                if let Some((dir, lib, lname)) = &rf.lib
                    && name == lname
                {
                    self.rust_from(dir, Some(*lib), &segs[1..])
                } else if inline.is_empty() && self.rust_mod_file(&rf.moddir, name).is_some() {
                    self.rust_from(&rf.moddir, None, &segs)
                } else {
                    return Res::External(name.to_string());
                }
            }
        };
        match r {
            Some(i) if i == from => Res::Skip,
            r => Res::found(r),
        }
    }
}

fn split_names(s: &str) -> Vec<&str> {
    s.split(',').filter(|n| !n.is_empty()).collect()
}

/// Candidate files of a package.json `exports` target, best condition first.
fn export_targets(v: &Value, conds: &[String], out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.push(s.clone()),
        Value::Array(a) => {
            for x in a {
                export_targets(x, conds, out);
            }
        }
        Value::Object(m) => {
            let pref = [
                "source", "import", "module", "default", "require", "node", "types",
            ];
            let mut keys: Vec<&String> = Vec::new();
            let preferred = conds
                .iter()
                .map(String::as_str)
                .chain(pref)
                .filter_map(|c| m.get_key_value(c).map(|x| x.0));
            for k in preferred.chain(m.keys()) {
                if !keys.contains(&k) {
                    keys.push(k);
                }
            }
            for k in keys {
                export_targets(&m[k], conds, out);
            }
        }
        _ => {}
    }
}

fn load_tsconfig(root: &Path, rel: &str, depth: u32, extra: &mut Vec<String>) -> Option<TsCfg> {
    if depth > 0 {
        extra.push(rel.to_string());
    }
    let json = read_json(root, rel)?;
    let dir = parent(rel).to_string();
    let mut cfg = TsCfg::default();
    if depth < 8 {
        let ext: Vec<String> = match json.get("extends") {
            Some(Value::String(s)) => vec![s.clone()],
            Some(Value::Array(a)) => strings(a),
            _ => Vec::new(),
        };
        for e in ext {
            if !e.starts_with('.') {
                continue;
            }
            let Some(mut p) = normalize(&dir, &e) else {
                continue;
            };
            if !p.ends_with(".json") {
                p.push_str(".json");
            }
            if let Some(base) = load_tsconfig(root, &p, depth + 1, extra) {
                cfg = base;
            }
        }
    }
    let co = json.get("compilerOptions");
    if let Some(b) = co.and_then(|c| c.get("baseUrl")).and_then(Value::as_str) {
        let b = normalize(&dir, b).unwrap_or_default();
        cfg.paths_base = b.clone();
        cfg.base_url = Some(b);
    }
    if let Some(Value::Object(p)) = co.and_then(|c| c.get("paths")) {
        if cfg.base_url.is_none() {
            cfg.paths_base = dir.clone();
        }
        cfg.paths = p
            .iter()
            .map(|(k, v)| {
                let t = v.as_array().map(|a| strings(a)).unwrap_or_default();
                (k.clone(), t)
            })
            .collect();
    }
    if let Some(Value::Array(c)) = co.and_then(|c| c.get("customConditions")) {
        cfg.conditions = strings(c);
    }
    Some(cfg)
}

/// The import graph of `files` (sorted by path) rooted at `root`.
pub fn build(root: &Path, files: &[&FileMetrics]) -> Graph {
    let mut cx = Ctx::new(root, files);
    let per_file: Vec<(Vec<Edge>, Vec<ExtRef>, Vec<ExtRef>)> = files
        .par_iter()
        .enumerate()
        .map(|(i, f)| {
            let from = i as u32;
            let mut edges: Vec<Edge> = Vec::new();
            let mut ext = Vec::new();
            let mut unres = Vec::new();
            for imp in &f.imports {
                let kind = super::EdgeKind::of(imp.flags);
                let bare = crate::langs::spec(f.lang).is_none()
                    && !matches!(f.lang, Lang::Python | Lang::Rust)
                    && !imp.spec.starts_with('.');
                let res = match f.lang {
                    Lang::Python => cx.python(from, imp),
                    Lang::Rust => cx.rust(from, imp),
                    Lang::Dart => cx.dart(from, &imp.spec),
                    l if namespaced(l) => cx.namespace(from, &imp.spec),
                    Lang::R if !imp.spec.ends_with(".R") && !imp.spec.ends_with(".r") => {
                        Res::External(imp.spec.clone())
                    }
                    l if crate::langs::spec(l).is_some() => cx.generic(from, &imp.spec),
                    _ => cx.script(from, &imp.spec),
                };
                let mut add = |to: u32| {
                    if to == from {
                        return;
                    }
                    match edges.iter_mut().find(|e| e.to == to) {
                        Some(e) => {
                            e.count += 1;
                            e.line = e.line.min(imp.line);
                            e.kind = e.kind.max(kind);
                            e.reexport |= imp.flags & extract::REEXPORT != 0;
                            e.bare &= bare;
                        }
                        None => edges.push(Edge {
                            from,
                            to,
                            line: imp.line,
                            count: 1,
                            kind,
                            reexport: imp.flags & extract::REEXPORT != 0,
                            bare,
                        }),
                    }
                };
                match res {
                    Res::File(t) => add(t),
                    Res::Files(v) => {
                        for t in v {
                            add(t);
                        }
                    }
                    Res::External(m) => ext.push(ExtRef {
                        from,
                        module: m,
                        line: imp.line,
                        kind,
                    }),
                    Res::Unresolved => unres.push(ExtRef {
                        from,
                        module: imp.spec.clone(),
                        line: imp.line,
                        kind,
                    }),
                    Res::Skip => {}
                }
            }
            edges.sort_by_key(|e| e.to);
            (edges, ext, unres)
        })
        .collect();
    let mut g = Graph {
        modules: files.iter().map(|f| f.path.clone()).collect(),
        langs: files.iter().map(|f| f.lang).collect(),
        ..Default::default()
    };
    g.config_files = std::mem::take(&mut cx.extra);
    for (e, x, u) in per_file {
        g.edges.extend(e);
        g.external.extend(x);
        g.unresolved.extend(u);
    }
    g
}
