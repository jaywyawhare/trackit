use crate::cache::Cache;
use crate::gate::{git_stdout, nul_names};
use crate::model::FileMetrics;
use crate::policy::Source;
use crate::scan;
use anyhow::{Context, Result};
use gix::ObjectId;
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub struct Index {
    tsr: gix::ThreadSafeRepository,
    blobs: HashMap<String, ObjectId>,
}

impl Index {
    /// Read the index of the repository containing `root`.
    pub fn open(root: &Path) -> Result<Self> {
        use gix::index::entry::{Mode, Stage};
        let (tsr, prefix) = crate::history::discover(root)?;
        let repo = tsr.to_thread_local();
        let index = repo.index_or_empty().context("reading the git index")?;
        let mut blobs = HashMap::new();
        for e in index.entries() {
            if e.stage() != Stage::Unconflicted
                || !(e.mode == Mode::FILE || e.mode == Mode::FILE_EXECUTABLE)
            {
                continue;
            }
            let Ok(p) = std::str::from_utf8(e.path(&index)) else {
                continue;
            };
            let Some(rel) = p.strip_prefix(prefix.as_str()) else {
                continue;
            };
            blobs.insert(rel.to_string(), e.id);
        }
        Ok(Index { tsr, blobs })
    }

    /// Analyze every staged file the worktree scan would analyze; sorted by path.
    pub fn scan(&self, cache: &Cache, want_tokens: bool) -> Vec<FileMetrics> {
        let entries: Vec<_> = self
            .blobs
            .iter()
            .filter(|(p, _)| !p.split('/').rev().skip(1).any(scan::is_skipped_dir))
            .filter_map(|(p, id)| Some((p.clone(), *id, scan::wanted(p)?)))
            .collect();
        let v = scan::scan_blobs(&self.tsr, entries, cache, want_tokens);
        scan::finish(v, want_tokens)
    }
}

impl Source for Index {
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        let id = self.blobs.get(path)?;
        let repo = self.tsr.to_thread_local();
        let obj = repo.find_object(*id).ok()?;
        Some(obj.data.clone())
    }
}

/// Files staged relative to HEAD, plus those changed between `base` and HEAD.
pub fn changed_files(root: &Path, base: Option<&str>) -> Result<HashSet<String>> {
    let flags = ["-z", "--name-only", "--relative", "--no-renames"];
    let mut set = HashSet::new();
    let has_head = git_stdout(root, &["rev-parse", "--verify", "-q", "HEAD"]).is_ok();
    let mut cached = vec!["diff", "--cached"];
    cached.extend(flags);
    if !has_head {
        set.extend(nul_names(&git_stdout(root, &["ls-files", "-z"])?));
        return Ok(set);
    }
    cached.push("HEAD");
    set.extend(nul_names(&git_stdout(root, &cached)?));
    if let Some(b) = base {
        let range = format!("{b}...HEAD");
        let mut args = vec!["diff"];
        args.extend(flags);
        args.push(&range);
        set.extend(nul_names(&git_stdout(root, &args)?));
    }
    Ok(set)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::tests::git;

    #[test]
    fn index_differs_from_worktree() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("bench/out/staged-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        git(&dir, &["init", "-q"]);
        std::fs::write(dir.join("sub/a.py"), "def f():\n    return 1\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-qm", "a"]);
        std::fs::write(
            dir.join("sub/a.py"),
            "def f(x):\n    if x:\n        return 1\n    return 2\n",
        )
        .unwrap();
        git(&dir, &["add", "sub/a.py"]);
        std::fs::write(dir.join("sub/a.py"), "x = 1\n").unwrap();
        std::fs::write(dir.join("sub/b.py"), "def g():\n    pass\n").unwrap();
        let root = dir.join("sub").canonicalize().unwrap();
        let idx = Index::open(&root).unwrap();
        let files = idx.scan(&Cache::in_memory(), false);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "a.py");
        assert_eq!(files[0].functions[0].ccn, 2);
        assert!(idx.read("a.py").unwrap().starts_with(b"def f(x)"));
        assert!(idx.read("b.py").is_none());
        let ch = changed_files(&root, None).unwrap();
        assert_eq!(ch, HashSet::from(["a.py".to_string()]));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
