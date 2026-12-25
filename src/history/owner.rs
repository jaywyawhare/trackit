use crate::model::{ModuleOwnership, OwnerRow, Ownership};
use std::collections::{BTreeMap, HashMap, HashSet};

pub const ISLAND_MIN_LINES: u64 = 20;

#[derive(Clone, Copy, Debug, Default)]
pub struct Contrib {
    pub added: u64,
    pub revs: u32,
}

pub struct FileOwners {
    pub path: String,
    pub by: HashMap<u32, Contrib>,
    pub creator: Option<u32>,
}

pub struct OwnerOpts<'a> {
    pub threshold: f64,
    pub former: &'a [String],
    pub module_depth: usize,
}

/// Lines added by all authors.
fn total_added(by: &HashMap<u32, Contrib>) -> u64 {
    by.values().map(|c| c.added).sum()
}

fn row(path: &str, by: &HashMap<u32, Contrib>, names: &[String]) -> OwnerRow {
    let total = total_added(by);
    let revs: u32 = by.values().map(|c| c.revs).sum();
    let main = by.iter().max_by(|a, b| {
        a.1.added
            .cmp(&b.1.added)
            .then(a.1.revs.cmp(&b.1.revs))
            .then_with(|| names[*b.0 as usize].cmp(&names[*a.0 as usize]))
    });
    let frag = if revs == 0 {
        0.0
    } else {
        1.0 - by
            .values()
            .map(|c| (f64::from(c.revs) / f64::from(revs)).powi(2))
            .sum::<f64>()
    };
    OwnerRow {
        path: path.to_string(),
        main_author: main.map_or_else(String::new, |m| names[*m.0 as usize].clone()),
        added: main.map_or(0, |m| m.1.added),
        total_added: total,
        ownership: main.map_or(0.0, |m| m.1.added as f64 / total.max(1) as f64),
        authors: by.len() as u32,
        revisions: revs,
        fragmentation: frag.max(0.0),
    }
}

/// Authors of a file by degree of authorship (Avelino et al. 2016).
fn doa_authors(f: &FileOwners) -> Vec<u32> {
    let total: u32 = f.by.values().map(|c| c.revs).sum();
    let doa: Vec<(u32, f64)> =
        f.by.iter()
            .map(|(&a, c)| {
                let fa = f64::from(u8::from(f.creator == Some(a)));
                let dl = f64::from(c.revs);
                let ac = f64::from(total - c.revs);
                (a, 3.293 + 1.098 * fa + 0.164 * dl - 0.321 * (1.0 + ac).ln())
            })
            .collect();
    let max = doa.iter().map(|d| d.1).fold(f64::MIN, f64::max);
    let mut out: Vec<u32> = doa
        .into_iter()
        .filter(|&(_, d)| d >= 3.293 && d / max > 0.75)
        .map(|d| d.0)
        .collect();
    out.sort_unstable();
    out
}

/// Truck factor of a set of files given each file's authors, after removing `gone` authors first.
fn truck_factor(authors: &[&Vec<u32>], gone: &HashSet<u32>) -> u32 {
    let n = authors.len();
    if n == 0 {
        return 0;
    }
    let mut removed: HashSet<u32> = gone.clone();
    let covered = |removed: &HashSet<u32>| {
        authors
            .iter()
            .filter(|a| a.iter().any(|x| !removed.contains(x)))
            .count()
    };
    let mut tf = 0;
    while covered(&removed) * 2 >= n {
        let mut count: BTreeMap<u32, u32> = BTreeMap::new();
        for a in authors {
            for x in a.iter().filter(|x| !removed.contains(x)) {
                *count.entry(*x).or_default() += 1;
            }
        }
        let Some((&top, _)) = count.iter().max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0))) else {
            break;
        };
        removed.insert(top);
        tf += 1;
    }
    tf
}

fn module_of(path: &str, depth: usize) -> String {
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() <= 1 {
        return ".".into();
    }
    parts[..depth.max(1).min(parts.len() - 1)].join("/")
}

/// Ownership over `files` (limited to `tip` when known); `--former` matches names or keys, case-insensitive.
pub fn ownership(
    files: &[FileOwners],
    names: &[String],
    keys: &[String],
    tip: Option<&HashSet<String>>,
    o: &OwnerOpts,
) -> Ownership {
    let former: HashSet<u32> = (0..names.len() as u32)
        .filter(|&a| {
            o.former.iter().any(|f| {
                let f = f.trim().to_lowercase();
                !f.is_empty()
                    && (names[a as usize].to_lowercase() == f
                        || keys[a as usize].to_lowercase() == f)
            })
        })
        .collect();
    let live: Vec<&FileOwners> = files
        .iter()
        .filter(|f| tip.is_none_or(|t| t.contains(&f.path)))
        .collect();
    let mut rows: Vec<OwnerRow> = live.iter().map(|f| row(&f.path, &f.by, names)).collect();
    let mut dirs: BTreeMap<String, HashMap<u32, Contrib>> = BTreeMap::new();
    for f in &live {
        let mut dir = f.path.as_str();
        while let Some(i) = dir.rfind('/') {
            dir = &dir[..i];
            let d = dirs.entry(dir.to_string()).or_default();
            for (&a, c) in &f.by {
                let e = d.entry(a).or_default();
                e.added += c.added;
                e.revs += c.revs;
            }
        }
    }
    let dir_rows: Vec<OwnerRow> = dirs.iter().map(|(p, by)| row(p, by, names)).collect();
    let island = |r: &OwnerRow| r.total_added >= ISLAND_MIN_LINES && r.ownership >= o.threshold;
    let islands: Vec<String> = rows
        .iter()
        .filter(|r| island(r))
        .map(|r| r.path.clone())
        .collect();
    let authors: Vec<Vec<u32>> = live.iter().map(|f| doa_authors(f)).collect();
    let none = HashSet::new();
    let share = |idx: &[usize]| -> (f64, Vec<String>) {
        let (mut gone, mut all) = (0u64, 0u64);
        let mut loss = Vec::new();
        for &i in idx {
            let f = live[i];
            let g: u64 =
                f.by.iter()
                    .filter(|(a, _)| former.contains(a))
                    .map(|(_, c)| c.added)
                    .sum();
            let t = total_added(&f.by);
            gone += g;
            all += t;
            if t > 0 && g * 2 >= t {
                loss.push(f.path.clone());
            }
        }
        (gone as f64 / all.max(1) as f64, loss)
    };
    let mut by_module: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, f) in live.iter().enumerate() {
        by_module
            .entry(module_of(&f.path, o.module_depth))
            .or_default()
            .push(i);
    }
    let with_former = !o.former.is_empty();
    let modules = by_module
        .iter()
        .map(|(m, idx)| {
            let a: Vec<&Vec<u32>> = idx.iter().map(|&i| &authors[i]).collect();
            let (fs, loss) = share(idx);
            ModuleOwnership {
                module: m.clone(),
                files: idx.len() as u32,
                truck_factor: truck_factor(&a, &none),
                knowledge_islands: idx.iter().filter(|&&i| island(&rows[i])).count() as u32,
                former_share: with_former.then_some(fs),
                knowledge_loss_files: with_former.then_some(loss.len() as u32),
                truck_factor_after: with_former.then(|| truck_factor(&a, &former)),
            }
        })
        .collect();
    let all: Vec<&Vec<u32>> = authors.iter().collect();
    let idx: Vec<usize> = (0..live.len()).collect();
    let (fs, loss) = share(&idx);
    rows.sort_by(|a, b| a.path.cmp(&b.path));
    Ownership {
        island_threshold: o.threshold,
        definitions: [
            ("main_author", "author with the most added lines in the mined history"),
            ("ownership", "main author's added lines / all added lines"),
            ("fragmentation", "1 - sum((revisions by author / revisions)^2)"),
            ("knowledge_island", "file whose main author wrote at least island_threshold of its added lines (20+ lines)"),
            ("truck_factor", "Avelino et al. ICPC 2016: authors (by degree of authorship) removed, most files first, until under half the files keep an author"),
            ("former", "share of added lines by --former authors; knowledge loss at 50% or more of a file"),
            ("dirs", "sums over the current files below each directory; revisions are summed per file"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .to_vec(),
        files: rows,
        dirs: dir_rows,
        knowledge_islands: islands,
        modules,
        truck_factor: truck_factor(&all, &none),
        former: o.former.to_vec(),
        former_share: with_former.then_some(fs),
        knowledge_loss_files: with_former.then_some(loss),
        truck_factor_after: with_former.then(|| truck_factor(&all, &former)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, by: &[(u32, u64, u32)], creator: u32) -> FileOwners {
        FileOwners {
            path: path.into(),
            by: by
                .iter()
                .map(|&(a, added, revs)| (a, Contrib { added, revs }))
                .collect(),
            creator: Some(creator),
        }
    }

    #[test]
    fn main_dev_fragmentation_islands() {
        let names: Vec<String> = ["ann", "bob", "cy"].map(String::from).to_vec();
        let files = vec![
            file("src/a.py", &[(0, 90, 3), (1, 10, 1)], 0),
            file("src/b.py", &[(1, 100, 4)], 1),
            file("lib/c.py", &[(0, 5, 1), (1, 5, 2), (2, 5, 1)], 2),
        ];
        let o = OwnerOpts {
            threshold: 0.95,
            former: &[],
            module_depth: 1,
        };
        let r = ownership(&files, &names, &names, None, &o);
        let a = &r.files[1];
        assert_eq!(
            (
                a.path.as_str(),
                a.main_author.as_str(),
                a.added,
                a.total_added
            ),
            ("src/a.py", "ann", 90, 100)
        );
        assert!((a.fragmentation - (1.0 - (0.75f64.powi(2) + 0.25f64.powi(2)))).abs() < 1e-12);
        assert_eq!(r.files[0].main_author, "bob");
        assert!((r.files[0].fragmentation - 0.625).abs() < 1e-12);
        assert_eq!(r.knowledge_islands, vec!["src/b.py".to_string()]);
        let src = r.dirs.iter().find(|d| d.path == "src").unwrap();
        assert_eq!(
            (src.main_author.as_str(), src.added, src.total_added),
            ("bob", 110, 200)
        );
        assert_eq!(r.modules.len(), 2);
    }

    #[test]
    fn truck_factor_and_former() {
        let names: Vec<String> = ["ann", "bob", "cy"].map(String::from).to_vec();
        let files = vec![
            file("a", &[(0, 50, 5)], 0),
            file("b", &[(0, 50, 5)], 0),
            file("c", &[(0, 50, 5)], 0),
            file("d", &[(1, 50, 5)], 1),
        ];
        let former = vec!["ANN".to_string()];
        let o = OwnerOpts {
            threshold: 0.95,
            former: &former,
            module_depth: 1,
        };
        let r = ownership(&files, &names, &names, None, &o);
        assert_eq!(r.truck_factor, 1);
        assert_eq!(r.former_share, Some(0.75));
        assert_eq!(r.knowledge_loss_files.as_ref().unwrap().len(), 3);
        assert_eq!(r.truck_factor_after, Some(0));
        let files = vec![
            file("a", &[(0, 50, 5)], 0),
            file("b", &[(1, 50, 5)], 1),
            file("c", &[(2, 50, 5)], 2),
        ];
        let r = ownership(&files, &names, &names, None, &o);
        assert_eq!(r.truck_factor, 2);
        let f = file("x", &[(0, 100, 20), (1, 1, 1)], 0);
        assert_eq!(doa_authors(&f), vec![0]);
    }
}
