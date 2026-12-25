use crate::cache::{Cache, Key, content_hash, materialize};
use crate::model::{FileMetrics, Lang};
use anyhow::{Context, Result};
use gix::ObjectId;
use gix::objs::tree::EntryKind;
use rayon::prelude::*;
use std::path::Path;
use std::sync::{Arc, Mutex};

pub const MAX_FILE_BYTES: usize = 1 << 20;

const SKIP_DIRS: &[&str] = &[
    "node_modules",
    "dist",
    "build",
    ".venv",
    "venv",
    "target",
    "vendor",
    "__pycache__",
    ".git",
    ".trackit-cache",
    ".tox",
    ".nox",
    "Pods",
    "Carthage",
    "bower_components",
    ".gradle",
    ".build",
    ".dart_tool",
    "_build",
    ".stack-work",
    "dist-newstyle",
    ".terraform",
    "zig-cache",
    ".zig-cache",
    "zig-out",
];

pub type Shared = (String, Arc<FileMetrics>);

/// True for generated or vendored directory names that are never scanned.
pub fn is_skipped_dir(name: &str) -> bool {
    SKIP_DIRS.contains(&name)
}

fn is_generated_file(path: &str) -> bool {
    path.rsplit('/').next().is_some_and(|n| n.contains(".min."))
}

/// Skip build output dirs that are language specific (`obj/`, `deps/`), since elsewhere they often hold source.
fn in_language_build_dir(path: &str) -> bool {
    let Some((dirs, name)) = path.rsplit_once('/') else {
        return false;
    };
    let dir = match name.rsplit_once('.').map(|(_, e)| e) {
        Some("cs" | "fs") => "obj",
        Some("ex" | "exs" | "erl" | "hrl") => "deps",
        _ => return false,
    };
    dirs.split('/').any(|d| d == dir)
}

pub(crate) fn wanted(path: &str) -> Option<Lang> {
    if is_generated_file(path) || in_language_build_dir(path) {
        return None;
    }
    crate::lang::detect(path).filter(|&l| allowed(l))
}

/// Languages to analyze: `TRACKIT_LANGS` (comma-separated, for example `python,go,java`), default all.
fn allowed(l: Lang) -> bool {
    static ALLOW: std::sync::OnceLock<Option<Vec<Lang>>> = std::sync::OnceLock::new();
    ALLOW
        .get_or_init(|| {
            let v = std::env::var("TRACKIT_LANGS").ok()?;
            Some(
                v.split(',')
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .filter_map(|n| {
                        let n = n.to_ascii_lowercase();
                        serde_json::from_value(serde_json::Value::String(n.clone()))
                            .map_err(|_| {
                                eprintln!("trackit: unknown language {n:?} in TRACKIT_LANGS")
                            })
                            .ok()
                    })
                    .collect(),
            )
        })
        .as_ref()
        .is_none_or(|v| v.contains(&l))
}

fn analyze_bytes(
    path: &str,
    lang: Lang,
    bytes: &[u8],
    want_tokens: bool,
    cache: &Cache,
    blob_key: Option<Key>,
) -> Option<Arc<FileMetrics>> {
    let h = content_hash(bytes);
    let ck = Key::content(h, lang);
    let found = match blob_key {
        Some(_) => cache.peek(ck, want_tokens),
        None => cache.get(ck, want_tokens),
    };
    if let Some(fm) = found {
        if let Some(bk) = blob_key {
            cache.insert(bk, fm.clone(), want_tokens);
        }
        return Some(fm);
    }
    let mut fm = match crate::lang::analyze_hashed(path, lang, bytes, want_tokens, h) {
        Ok(fm) => fm,
        Err(_) => {
            cache.note_failure();
            return None;
        }
    };
    fm.path.clear();
    let fm = Arc::new(fm);
    cache.insert(ck, fm.clone(), want_tokens);
    if let Some(bk) = blob_key {
        cache.insert(bk, fm.clone(), want_tokens);
    }
    Some(fm)
}

/// Owned metrics sorted by path.
pub(crate) fn finish(mut v: Vec<Shared>, want_tokens: bool) -> Vec<FileMetrics> {
    v.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    v.into_iter()
        .map(|(p, fm)| materialize(&fm, &p, want_tokens))
        .collect()
}

/// Scan the working tree under `root`, honoring .gitignore; results sorted by path.
pub fn scan_worktree(root: &Path, cache: &Cache, want_tokens: bool) -> Vec<FileMetrics> {
    let (walked, tracked) = std::thread::scope(|s| {
        let tracked = s.spawn(|| tracked_files(root));
        let walked = walk(root, cache, want_tokens);
        (walked, tracked.join().unwrap_or_default())
    });
    let extra = unwalked(root, tracked, &walked);
    let mut v: Vec<Shared> = walked
        .into_iter()
        .filter_map(|(p, fm)| Some((p, fm?)))
        .collect();
    v.par_extend(extra.into_par_iter().filter_map(|(rel, lang)| {
        let fm = scan_file(&root.join(&rel), &rel, lang, cache, want_tokens)?;
        Some((rel, fm))
    }));
    finish(v, want_tokens)
}

/// Parallel gitignore-aware walk that analyzes each wanted file as it is found.
fn walk(root: &Path, cache: &Cache, want_tokens: bool) -> Vec<(String, Option<Arc<FileMetrics>>)> {
    let out = Mutex::new(Vec::new());
    let walker = ignore::WalkBuilder::new(root)
        .threads(rayon::current_num_threads())
        .hidden(false)
        .require_git(false)
        .filter_entry(|e| !excluded_dir(e))
        .build_parallel();
    walker.run(|| {
        let mut fl = Flush {
            local: Vec::new(),
            out: &out,
        };
        Box::new(move |entry| {
            use ignore::WalkState;
            let Ok(e) = entry else {
                cache.note_failure();
                return WalkState::Continue;
            };
            if !e.file_type().is_some_and(|t| t.is_file()) {
                return WalkState::Continue;
            }
            let Ok(rel) = e.path().strip_prefix(root) else {
                cache.note_failure();
                return WalkState::Continue;
            };
            let Some(rel) = rel.to_str() else {
                if wanted(&rel.to_string_lossy()).is_some() {
                    cache.note_failure();
                }
                return WalkState::Continue;
            };
            let rel = rel.replace('\\', "/");
            if let Some(lang) = wanted(&rel) {
                let fm = scan_file(e.path(), &rel, lang, cache, want_tokens);
                fl.local.push((rel, fm));
            }
            WalkState::Continue
        })
    });
    out.into_inner().unwrap()
}

fn excluded_dir(e: &ignore::DirEntry) -> bool {
    e.depth() > 0
        && e.file_type().is_some_and(|t| t.is_dir())
        && (e.file_name().to_str().is_some_and(is_skipped_dir)
            || e.path().join(".git").symlink_metadata().is_ok())
}

fn scan_file(
    abs: &Path,
    rel: &str,
    lang: Lang,
    cache: &Cache,
    want_tokens: bool,
) -> Option<Arc<FileMetrics>> {
    use std::io::Read;
    let Ok(meta) = std::fs::metadata(abs) else {
        cache.note_failure();
        return None;
    };
    if meta.len() > MAX_FILE_BYTES as u64 {
        cache.note_skipped(rel);
        return None;
    }
    if let Some(fm) = cache.stamped(abs, lang, &meta, want_tokens) {
        return Some(fm);
    }
    let Ok(mut f) = std::fs::File::open(abs) else {
        cache.note_failure();
        return None;
    };
    let mut bytes = Vec::with_capacity(meta.len() as usize + 1);
    if f.read_to_end(&mut bytes).is_err() {
        cache.note_failure();
        return None;
    }
    if bytes.len() > MAX_FILE_BYTES {
        cache.note_skipped(rel);
        return None;
    }
    let fm = analyze_bytes(rel, lang, &bytes, want_tokens, cache, None)?;
    cache.stamp(abs, lang, &meta, fm.content_hash);
    Some(fm)
}

/// Analyzable, non-vendored file paths in the git index of `root`, if it is a repo root.
fn tracked_files(root: &Path) -> Vec<(String, Lang)> {
    use gix::index::entry::Mode;
    if root.join(".git").symlink_metadata().is_err() {
        return Vec::new();
    }
    let Some(index) = gix::open(root).ok().and_then(|r| r.index_or_empty().ok()) else {
        return Vec::new();
    };
    index
        .entries()
        .iter()
        .filter(|e| e.mode == Mode::FILE || e.mode == Mode::FILE_EXECUTABLE)
        .filter_map(|e| std::str::from_utf8(e.path(&index)).ok())
        .filter(|p| !p.split('/').rev().skip(1).any(is_skipped_dir))
        .filter_map(|p| Some((p.to_string(), wanted(p)?)))
        .collect()
}

/// Tracked files the walk did not see (ignored but committed) that exist as regular files.
fn unwalked<T>(
    root: &Path,
    tracked: Vec<(String, Lang)>,
    seen: &[(String, T)],
) -> Vec<(String, Lang)> {
    if tracked.is_empty() {
        return tracked;
    }
    let seen: std::collections::HashSet<&str> = seen.iter().map(|s| s.0.as_str()).collect();
    tracked
        .into_iter()
        .filter(|(p, _)| {
            !seen.contains(p.as_str())
                && root
                    .join(p)
                    .symlink_metadata()
                    .is_ok_and(|m| m.file_type().is_file())
        })
        .collect()
}

struct Flush<'a, T = Shared> {
    local: Vec<T>,
    out: &'a Mutex<Vec<T>>,
}

impl<T> Drop for Flush<'_, T> {
    fn drop(&mut self) {
        self.out.lock().unwrap().append(&mut self.local);
    }
}

/// Analyzable blobs of a tree: (path, blob id, lang), skipping vendored directories.
pub fn list_tree(repo: &gix::Repository, tree: ObjectId) -> Result<Vec<(String, ObjectId, Lang)>> {
    let mut out = Vec::new();
    let mut stack = vec![(tree, String::new())];
    while let Some((id, prefix)) = stack.pop() {
        let t = repo.find_tree(id)?;
        for e in t.iter() {
            let e = e?;
            let Ok(name) = std::str::from_utf8(e.filename()) else {
                continue;
            };
            let path = if prefix.is_empty() {
                name.to_string()
            } else {
                format!("{prefix}/{name}")
            };
            match e.kind() {
                EntryKind::Tree if !is_skipped_dir(name) => stack.push((e.object_id(), path)),
                EntryKind::Blob | EntryKind::BlobExecutable => {
                    if let Some(lang) = wanted(&path) {
                        out.push((path, e.object_id(), lang));
                    }
                }
                _ => {}
            }
        }
    }
    Ok(out)
}

/// Resolve a revision to (commit id, tree id).
pub fn resolve(repo: &gix::Repository, rev: &str) -> Result<(ObjectId, ObjectId)> {
    let id = repo
        .rev_parse_single(rev)
        .with_context(|| format!("cannot resolve {rev}"))?;
    let commit = id.object()?.peel_to_commit()?;
    Ok((commit.id, commit.tree_id()?.detach()))
}

/// Analyze the tree at `commit` straight from the object DB; results sorted by path.
pub fn scan_tree(
    repo: &Path,
    commit: &str,
    cache: &Cache,
    want_tokens: bool,
) -> Result<Vec<FileMetrics>> {
    let tsr = gix::open(repo)?.into_sync();
    let (_, tree) = resolve(&tsr.to_thread_local(), commit)?;
    let entries = list_tree(&tsr.to_thread_local(), tree)?;
    Ok(finish(
        scan_blobs(&tsr, entries, cache, want_tokens),
        want_tokens,
    ))
}

/// Analyze listed blobs in parallel, reading only those missing from the cache; results unsorted.
pub fn scan_blobs(
    tsr: &gix::ThreadSafeRepository,
    entries: Vec<(String, ObjectId, Lang)>,
    cache: &Cache,
    want_tokens: bool,
) -> Vec<Shared> {
    let mut todo = Vec::new();
    let mut done = Vec::with_capacity(entries.len());
    for (path, oid, lang) in entries {
        match cache.get(Key::blob(oid.as_bytes(), lang), want_tokens) {
            Some(fm) => done.push((path, fm)),
            None => todo.push((path, oid, lang)),
        }
    }
    let out = Mutex::new(done);
    todo.into_par_iter().for_each_init(
        || {
            (
                Flush {
                    local: Vec::new(),
                    out: &out,
                },
                local_repo(tsr),
            )
        },
        |(fl, repo), (path, oid, lang)| {
            let Ok(blob) = repo.find_blob(oid) else {
                cache.note_failure();
                return;
            };
            if blob.data.len() > MAX_FILE_BYTES {
                cache.note_skipped(&path);
                return;
            }
            let bk = Some(Key::blob(oid.as_bytes(), lang));
            if let Some(fm) = analyze_bytes(&path, lang, &blob.data, want_tokens, cache, bk) {
                fl.local.push((path, fm));
            }
        },
    );
    out.into_inner().unwrap()
}

/// Thread-local repository handle with a pack cache suited to repeated blob reads.
pub fn local_repo(tsr: &gix::ThreadSafeRepository) -> gix::Repository {
    let mut r = tsr.to_thread_local();
    r.object_cache_size_if_unset(16 << 20);
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    static LOCK: Mutex<()> = Mutex::new(());

    fn write(root: &Path, rel: &str, body: &[u8]) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    #[test]
    fn build_dirs_by_language() {
        for p in [
            "App/obj/Debug/App.AssemblyInfo.cs",
            "obj/a.fs",
            "deps/jason/lib/jason.ex",
            "apps/a/deps/x/src/x.erl",
        ] {
            assert!(wanted(p).is_none(), "{p}");
        }
        for p in [
            "src/obj/a.py",
            "deps/x.c",
            "bin/run.rb",
            "out/a.go",
            "obj.cs",
        ] {
            assert!(wanted(p).is_some(), "{p}");
        }
        for d in [
            "Pods",
            "_build",
            ".terraform",
            ".zig-cache",
            "dist-newstyle",
        ] {
            assert!(is_skipped_dir(d), "{d}");
        }
        assert!(!is_skipped_dir("bin"));
    }

    #[test]
    fn worktree_filters_and_caches() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("bench/out/trend/scan-test");
        let src = b"def f(x):\n    if x:\n        return 1\n    return 2\n";
        write(&root, ".gitignore", b"ignored.py\n");
        write(&root, "a.py", src);
        write(
            &root,
            "pkg/b.py",
            b"def g(y):\n    if y:\n        return 3\n    return 4\n",
        );
        write(&root, "ignored.py", src);
        write(&root, "node_modules/x/c.py", src);
        write(&root, "build/d.py", src);
        write(&root, "app.min.js", b"function f(){}");
        write(&root, "notes.txt", b"hello");
        let mut big = b"x = 1\n".repeat(MAX_FILE_BYTES / 6 + 10);
        big.extend_from_slice(src);
        write(&root, "big.py", &big);
        let c = Cache::in_memory();
        c.take_skipped();
        let v = scan_worktree(&root, &c, false);
        assert_eq!(c.take_skipped(), ["big.py"]);
        assert!(c.take_skipped().is_empty());
        let paths: Vec<_> = v.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["a.py", "pkg/b.py"]);
        assert_eq!(v[0].functions.len(), 1);
        assert_eq!(v[0].content_hash, content_hash(src));
        let (h0, m0) = c.stats();
        assert_eq!(h0 + m0, 2);
        let w = scan_worktree(&root, &c, false);
        assert_eq!(c.stats(), (h0 + 2, m0));
        assert_eq!(w[1].path, "pkg/b.py");
        assert_eq!(w[1].functions[0].ccn, v[1].functions[0].ccn);
        assert!(w.iter().all(|f| f.tokens.is_empty()));
        let t = scan_worktree(&root, &c, true);
        assert!(t.iter().all(|f| !f.tokens.is_empty()));
        assert_eq!(c.stats(), (h0 + 2, m0 + 2));
    }

    #[test]
    fn worktree_matches_git_tree() {
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("bench/out/fix-s/wt-test");
        let git = |dir: &Path, args: &[&str]| {
            std::process::Command::new("git")
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .current_dir(dir)
                .output()
                .is_ok_and(|o| o.status.success())
        };
        let src = b"def f(x):\n    return x\n";
        write(&root, ".gitignore", b"forced.py\n");
        write(&root, ".github/scripts/ci.py", src);
        write(&root, ".hidden.py", src);
        write(&root, "forced.py", src);
        write(&root, "src/main.py", src);
        write(&root, "src/build/gen.py", src);
        write(&root, "nested/n.py", src);
        write(
            &root,
            "huge.py",
            &b"x = 1\n".repeat(MAX_FILE_BYTES / 6 + 10),
        );
        let nested = root.join("nested");
        if !git(&root, &["init", "-q"]) || !git(&nested, &["init", "-q"]) {
            return;
        }
        assert!(git(&nested, &["add", "."]));
        assert!(git(&nested, &["commit", "-q", "--allow-empty", "-m", "n"]));
        assert!(git(&root, &["add", "."]));
        assert!(git(&root, &["add", "-f", "forced.py"]));
        assert!(git(&root, &["commit", "-q", "--allow-empty", "-m", "x"]));
        let c = Cache::in_memory();
        let paths = |v: Vec<FileMetrics>| v.into_iter().map(|f| f.path).collect::<Vec<_>>();
        let wt = paths(scan_worktree(&root, &c, false));
        assert_eq!(c.take_skipped(), ["huge.py"]);
        let head = paths(scan_tree(&root, "HEAD", &c, false).unwrap());
        assert_eq!(c.take_skipped(), ["huge.py"]);
        assert_eq!(wt, head);
        assert_eq!(
            wt,
            [
                ".github/scripts/ci.py",
                ".hidden.py",
                "forced.py",
                "src/main.py"
            ]
        );
        assert_eq!(c.take_failures(), 0);
    }

    #[test]
    fn tree_scan_matches_head() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("bench/targets/mixed");
        let Ok(repo) = gix::open(&root) else { return };
        let (_, tree) = resolve(&repo, "HEAD~5").unwrap();
        let entries = list_tree(&repo, tree).unwrap();
        assert!(entries.iter().all(|e| !e.0.contains("node_modules/")));
        let pick: Vec<_> = entries.into_iter().take(40).collect();
        let tsr = repo.into_sync();
        let c = Cache::in_memory();
        let a = scan_blobs(&tsr, pick.clone(), &c, false);
        let n = a.len() as u64;
        assert_eq!(c.stats(), (0, n));
        assert_eq!(scan_blobs(&tsr, pick.clone(), &c, false).len(), a.len());
        assert_eq!(c.stats(), (n, n));
        let local = tsr.to_thread_local();
        for (path, fm) in &a {
            let (_, oid, lang) = pick.iter().find(|e| &e.0 == path).unwrap();
            let data = local.find_blob(*oid).unwrap().detach().data;
            assert_eq!(fm.content_hash, content_hash(&data));
            let direct = crate::lang::analyze(path, *lang, &data, false).unwrap();
            assert_eq!(direct.functions.len(), fm.functions.len());
            let k = Key::content(content_hash(&data), *lang);
            assert!(c.peek(k, false).is_some());
        }
    }
}
