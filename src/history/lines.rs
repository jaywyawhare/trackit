use super::attr::{self, Notes};
use super::numstat::{self, Bits, split};
use super::store::{LineChange, Strings};
use gix::hash::ObjectId;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

pub const MOVE_MIN: usize = 3;
pub const COPY_MIN: usize = 5;
pub const PERIODS: [(&str, i64); 4] = [("30d", 30), ("90d", 90), ("365d", 365), ("all", 0)];
pub const AGES: usize = 367;
const UNKNOWN: u32 = u32::MAX;

/// The trimmed line if it has at least 3 bytes and one alphanumeric (so `}`, `*/`, blank lines are not).
fn significant(line: &[u8]) -> Option<&[u8]> {
    let t = line.trim_ascii();
    (t.len() >= 3 && t.iter().any(u8::is_ascii_alphanumeric)).then_some(t)
}

/// Hash of a significant line.
fn meaningful(line: &[u8]) -> Option<u64> {
    significant(line).map(xxhash_rust::xxh3::xxh3_64)
}

fn ranges(flags: &[bool]) -> Vec<u32> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < flags.len() {
        if !flags[i] {
            i += 1;
            continue;
        }
        let s = i;
        while i < flags.len() && flags[i] {
            i += 1;
        }
        out.extend_from_slice(&[s as u32, (i - s) as u32]);
    }
    out
}

pub struct Side<'a> {
    pub old: &'a [u8],
    pub new: &'a [u8],
    pub hunks: &'a [u32],
}

/// The first `n` lines of `d` (fewer if it is shorter).
fn split_v(d: &[u8], n: usize) -> Vec<&[u8]> {
    split(d).take(n).collect()
}

const CONTEXT: usize = 64;

/// Per file of a commit, moved (at least `MOVE_MIN` deleted lines re-added) and copy-pasted (`COPY_MIN`) line ranges.
pub fn moves_and_copies(sides: &[Side]) -> Vec<(Vec<u32>, Vec<u32>)> {
    let mut out = vec![(Vec::new(), Vec::new()); sides.len()];
    let has_del = sides.iter().any(|s| s.hunks.chunks(4).any(|h| h[1] > 0));
    let news: Vec<Vec<&[u8]>> = sides
        .iter()
        .map(|s| {
            if s.hunks
                .chunks(4)
                .any(|h| h[3] > 0 && (has_del || h[3] as usize >= COPY_MIN))
            {
                let end = s
                    .hunks
                    .chunks(4)
                    .map(|h| (h[2] + h[3]) as usize)
                    .max()
                    .unwrap_or(0);
                split_v(s.new, end + CONTEXT)
            } else {
                Vec::new()
            }
        })
        .collect();
    let mut deleted: HashMap<u64, Vec<(u32, u32)>> = HashMap::new();
    let has_add = news.iter().any(|n| !n.is_empty());
    for (i, s) in sides.iter().enumerate() {
        if !has_add || s.hunks.chunks(4).all(|h| h[1] == 0) {
            continue;
        }
        let end = s
            .hunks
            .chunks(4)
            .map(|h| (h[0] + h[1]) as usize)
            .max()
            .unwrap_or(0);
        let old = split_v(s.old, end);
        for (n, h) in s.hunks.chunks(4).enumerate() {
            for l in &old[h[0] as usize..(h[0] + h[1]) as usize] {
                if let Some(k) = meaningful(l) {
                    deleted.entry(k).or_default().push((i as u32, n as u32));
                }
            }
        }
    }
    let mut taken: Vec<Vec<bool>> = news.iter().map(|n| vec![false; n.len()]).collect();
    if !deleted.is_empty() {
        for (i, s) in sides.iter().enumerate() {
            if news[i].is_empty() {
                continue;
            }
            for (n, h) in s.hunks.chunks(4).enumerate() {
                let here = (i as u32, n as u32);
                let (start, end) = (h[2] as usize, (h[2] + h[3]) as usize);
                let mut j = start;
                while j < end {
                    let seg = j;
                    let mut used: Vec<(u64, (u32, u32))> = Vec::new();
                    while j < end {
                        let Some(k) = meaningful(news[i][j]) else {
                            j += 1;
                            continue;
                        };
                        let from = deleted.get_mut(&k).and_then(|v| {
                            let at = v.iter().rposition(|&l| l != here)?;
                            Some(v.swap_remove(at))
                        });
                        match from {
                            Some(l) => {
                                used.push((k, l));
                                j += 1;
                            }
                            None => break,
                        }
                    }
                    if used.len() >= MOVE_MIN {
                        let lines = &news[i];
                        let first = (seg..j).find(|&x| meaningful(lines[x]).is_some());
                        let last = (seg..j).rev().find(|&x| meaningful(lines[x]).is_some());
                        if let (Some(a), Some(b)) = (first, last) {
                            taken[i][a..=b].fill(true);
                        }
                    } else {
                        for (k, l) in used {
                            deleted.entry(k).or_default().push(l);
                        }
                    }
                    if j == seg {
                        j += 1;
                    }
                }
            }
            out[i].0 = ranges(&taken[i]);
        }
    }
    let mut fresh: Vec<Vec<bool>> = taken.iter().map(|t| vec![false; t.len()]).collect();
    let mut any = false;
    for (i, s) in sides.iter().enumerate() {
        if news[i].is_empty() {
            continue;
        }
        for h in s.hunks.chunks(4) {
            let mut run = 0;
            for j in h[2] as usize..(h[2] + h[3]) as usize {
                if taken[i][j] {
                    run = 0;
                    continue;
                }
                fresh[i][j] = true;
                if meaningful(news[i][j]).is_some() {
                    run += 1;
                    any |= run >= COPY_MIN;
                }
            }
        }
    }
    if !any {
        return out;
    }
    let gram = |w: &[u64]| {
        w.iter().fold(0x9e37_79b9_7f4a_7c15u64, |h, &k| {
            (h.rotate_left(23) ^ k).wrapping_mul(0x517c_c1b7_2722_0a95)
        })
    };
    let mut cands: Vec<(usize, usize, usize, u64)> = Vec::new();
    let mut lines_of: HashSet<u64> = HashSet::new();
    let mut seen_bits = Bits::default();
    for (i, f) in fresh.iter().enumerate() {
        let mut win: Vec<(usize, u64)> = Vec::new();
        for (j, &is) in f.iter().enumerate() {
            if !is {
                win.clear();
                continue;
            }
            let Some(k) = meaningful(news[i][j]) else {
                continue;
            };
            win.push((j, k));
            if win.len() >= COPY_MIN {
                let w = &win[win.len() - COPY_MIN..];
                let ks: Vec<u64> = w.iter().map(|x| x.1).collect();
                for &(jj, kk) in w {
                    if lines_of.insert(kk) {
                        seen_bits.add(news[i][jj].trim_ascii());
                    }
                }
                cands.push((i, w[0].0, w[COPY_MIN - 1].0, gram(&ks)));
            }
        }
    }
    let wanted: HashSet<u64> = cands.iter().map(|c| c.3).collect();
    let key = |l: &[u8]| -> Option<u64> {
        let t = significant(l)?;
        if !seen_bits.has(t) {
            return Some(0);
        }
        let k = xxhash_rust::xxh3::xxh3_64(t);
        Some(if lines_of.contains(&k) { k } else { 0 })
    };
    let windows = |d: &[u8], f: &mut dyn FnMut(usize, u64)| {
        let mut win: Vec<(usize, u64)> = Vec::with_capacity(COPY_MIN + 1);
        for (j, l) in split(d).enumerate() {
            let Some(k) = key(l) else {
                continue;
            };
            if k == 0 {
                win.clear();
                continue;
            }
            win.push((j, k));
            if win.len() > COPY_MIN {
                win.remove(0);
            }
            if win.len() == COPY_MIN {
                let ks: [u64; COPY_MIN] = std::array::from_fn(|x| win[x].1);
                let g = gram(&ks);
                if wanted.contains(&g) {
                    f(win[0].0, g);
                }
            }
        }
    };
    let mut before: HashSet<u64> = HashSet::new();
    let mut scanned = vec![false; sides.len()];
    for &(i, ..) in &cands {
        if !std::mem::replace(&mut scanned[i], true) {
            windows(sides[i].old, &mut |_, g| {
                before.insert(g);
            });
        }
    }
    let mut first: HashMap<u64, (usize, usize)> = HashMap::new();
    for (i, s) in sides.iter().enumerate() {
        let lines = &news[i];
        if lines.is_empty() {
            continue;
        }
        let mut segs: Vec<(usize, usize)> = Vec::new();
        for h in s.hunks.chunks(4) {
            let (mut a, mut b) = (h[2] as usize, ((h[2] + h[3]) as usize).min(lines.len()));
            let mut m = 0;
            while a > 0 && m < COPY_MIN - 1 {
                a -= 1;
                m += usize::from(meaningful(lines[a]).is_some());
            }
            m = 0;
            while b < lines.len() && m < COPY_MIN - 1 {
                m += usize::from(meaningful(lines[b]).is_some());
                b += 1;
            }
            match segs.last_mut() {
                Some(l) if a <= l.1 => l.1 = l.1.max(b),
                _ => segs.push((a, b)),
            }
        }
        for (a, b) in segs {
            if a >= b {
                continue;
            }
            let base = s.new.as_ptr() as usize;
            let start = lines[a].as_ptr() as usize - base;
            let end = lines[b - 1].as_ptr() as usize - base + lines[b - 1].len();
            windows(&s.new[start..end], &mut |j, g| {
                first.entry(g).or_insert((i, a + j));
            });
        }
    }
    let mut copied: Vec<Vec<bool>> = fresh.iter().map(|f| vec![false; f.len()]).collect();
    for &(i, a, b, g) in &cands {
        if before.contains(&g) || first.get(&g) != Some(&(i, a)) {
            copied[i][a..=b].fill(true);
        }
    }
    for (i, c) in copied.iter().enumerate() {
        out[i].1 = ranges(c);
    }
    out
}

/// Pair each line of `new` added versus the first parent with an equal line of `p2`, in order, without a second diff.
pub fn match_lines(new: &[u8], hunks: &[u32], whole: bool, p2: &[u8]) -> Vec<u32> {
    let added: Vec<usize> = if whole {
        (0..numstat::lines(new)).collect()
    } else {
        hunks
            .chunks(4)
            .flat_map(|h| h[2] as usize..(h[2] + h[3]) as usize)
            .collect()
    };
    let Some(&last) = added.last() else {
        return Vec::new();
    };
    let lines = split_v(new, last + 1);
    let mut want: HashMap<u64, Vec<u32>> = HashMap::new();
    let mut bits = Bits::default();
    for &j in &added {
        let Some(l) = lines.get(j) else {
            continue;
        };
        want.entry(xxhash_rust::xxh3::xxh3_64(l)).or_default();
        bits.add(l);
    }
    for (k, l) in split(p2).enumerate() {
        if !bits.has(l) {
            continue;
        }
        if let Some(e) = want.get_mut(&xxhash_rust::xxh3::xxh3_64(l)) {
            e.push(k as u32);
        }
    }
    let mut used: HashSet<u32> = HashSet::new();
    let mut last: Option<u32> = None;
    let mut out = Vec::new();
    for &j in &added {
        let Some(l) = lines.get(j) else {
            continue;
        };
        let Some(e) = want.get(&xxhash_rust::xxh3::xxh3_64(l)) else {
            continue;
        };
        let from = last.map_or(0, |p| e.partition_point(|&k| k <= p));
        let k = e[from..]
            .iter()
            .chain(&e[..from])
            .copied()
            .find(|k| !used.contains(k));
        if let Some(k) = k {
            used.insert(k);
            last = Some(k);
            out.extend_from_slice(&[j as u32, k]);
        }
    }
    out
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cell {
    pub added: u64,
    pub removed: u64,
    pub new_work: u64,
    pub moved: u64,
    pub copied: u64,
    pub alive: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    pub cells: Vec<[Cell; 3]>,
    pub ages: Vec<u32>,
    pub commits: Vec<u32>,
    pub note_commits: u32,
    pub trailer_commits: u32,
    pub tip_lines: u64,
    pub tip_unknown: u64,
    pub tip_paths: Vec<String>,
}

impl Summary {
    /// Removed-line age histogram of period `p` and origin class `c`.
    pub fn ages(&self, p: usize, c: usize) -> &[u32] {
        let at = (p * 3 + c) * AGES;
        &self.ages[at..at + AGES]
    }
}

pub struct Step {
    pub id: ObjectId,
    pub parents: Vec<u32>,
    pub time: i64,
    pub counted: bool,
    pub class: u8,
}

pub struct Replay<'a> {
    pub strings: &'a Strings,
    pub prefix: &'a str,
    pub notes: &'a Notes,
    pub ignored: &'a dyn Fn(u32) -> bool,
    pub tip_time: i64,
    pub tip_id: ObjectId,
    pub tip: &'a [(String, ObjectId)],
}

type State = HashMap<ObjectId, Vec<(u32, Vec<u32>)>>;

/// Pick the first producer of a blob walking back from `start`, first parents first, as `git blame` does.
fn pick(versions: &[(u32, Vec<u32>)], start: &[u32], steps: &[Step]) -> usize {
    if versions.len() == 1 {
        return 0;
    }
    let low = versions.iter().map(|v| v.0).min().unwrap_or(0);
    let mut seen: HashSet<u32> = HashSet::new();
    let mut stack: Vec<u32> = start.iter().rev().copied().collect();
    while let Some(n) = stack.pop() {
        if n < low || !seen.insert(n) {
            continue;
        }
        if let Some(i) = versions.iter().position(|v| v.0 == n) {
            return i;
        }
        stack.extend(steps[n as usize].parents.iter().rev());
    }
    versions.len() - 1
}

/// Origins of blob `b` for one more reader from `start`, moved out of `state` on last use, unknown if absent.
fn take(
    uses: &mut HashMap<ObjectId, u32>,
    state: &mut State,
    b: &(ObjectId, u32),
    start: &[u32],
    steps: &[Step],
) -> Vec<u32> {
    let left = uses.get_mut(&b.0).map(|u| {
        *u = u.saturating_sub(1);
        *u
    });
    let got = if left == Some(0) {
        state.remove(&b.0).map(|mut v| {
            let i = pick(&v, start, steps);
            v.swap_remove(i).1
        })
    } else {
        state.get(&b.0).map(|v| v[pick(v, start, steps)].1.clone())
    };
    got.filter(|v| v.len() == b.1 as usize)
        .unwrap_or_else(|| vec![UNKNOWN; b.1 as usize])
}

fn period_mask(tip: i64, t: i64) -> u8 {
    let mut m = 0;
    for (p, &(_, days)) in PERIODS.iter().enumerate() {
        if days == 0 || tip - t < days * 86_400 {
            m |= 1 << p;
        }
    }
    m
}

/// Indices of the periods set in `mask`.
fn periods(mask: u8) -> impl Iterator<Item = usize> {
    (0..PERIODS.len()).filter(move |p| mask & (1 << p) != 0)
}

/// Replay `steps` (parents before children) over their stored line changes.
pub fn replay<'s>(
    r: &Replay,
    steps: &[Step],
    recs: &dyn Fn(&ObjectId) -> Option<&'s [LineChange]>,
) -> Summary {
    let np = PERIODS.len();
    let mut s = Summary {
        cells: vec![[Cell::default(); 3]; np],
        ages: vec![0; np * 3 * AGES],
        commits: vec![0; np],
        ..Default::default()
    };
    let mut uses: HashMap<ObjectId, u32> = HashMap::new();
    for st in steps {
        for c in recs(&st.id).unwrap_or_default() {
            for b in c.old.iter().map(|b| b.0).chain(c.p2.iter().map(|p| p.0)) {
                *uses.entry(b).or_default() += 1;
            }
        }
    }
    for (_, b) in r.tip {
        *uses.entry(*b).or_default() += 1;
    }
    let mut state: State = HashMap::new();
    let mut path_buf: Vec<u8> = Vec::new();
    let mut dump = std::env::var_os("TRACKIT_DUMP_REWORK")
        .and_then(|f| std::fs::File::create(f).ok())
        .map(std::io::BufWriter::new);
    let all = PERIODS.len() - 1;
    let totals = |s: &Summary| {
        let new_work: u64 = s.cells[all].iter().map(|c| c.new_work).sum();
        let removed: u64 = s.cells[all].iter().map(|c| c.removed).sum();
        let rework: u64 = (0..3)
            .map(|c| {
                s.ages(all, c)[..21]
                    .iter()
                    .map(|&x| u64::from(x))
                    .sum::<u64>()
            })
            .sum();
        (new_work, rework, removed - rework)
    };
    for (i, st) in steps.iter().enumerate() {
        let Some(changes) = recs(&st.id) else {
            continue;
        };
        let mask = if st.counted {
            period_mask(r.tip_time, st.time)
        } else {
            0
        };
        let note = r.notes.by_commit.get(&st.id);
        if st.counted {
            for p in periods(mask) {
                s.commits[p] += 1;
            }
            if note.is_some() {
                s.note_commits += 1;
            } else if st.class == attr::AI {
                s.trailer_commits += 1;
            }
        }
        let merge = changes.iter().any(|c| c.p2.is_some());
        let before = dump
            .as_ref()
            .filter(|_| st.counted && !merge)
            .map(|_| totals(&s));
        for c in changes.iter().filter(|c| !c.skipped) {
            let count = mask != 0 && !merge && !(r.ignored)(c.path);
            let cmask = if count { mask } else { 0 };
            let old = c
                .old
                .as_ref()
                .map(|b| take(&mut uses, &mut state, b, &st.parents, steps))
                .unwrap_or_default();
            let p2 = c.p2.as_ref().map(|(b, n, h)| {
                (
                    take(
                        &mut uses,
                        &mut state,
                        &(*b, *n),
                        st.parents.get(1..).unwrap_or_default(),
                        steps,
                    ),
                    h,
                )
            });
            let wanted = c
                .new
                .is_some_and(|(b, _)| uses.get(&b).is_some_and(|&u| u > 0));
            if cmask == 0 && !wanted {
                continue;
            }
            let mut class_of = |j: usize| -> u8 {
                match note {
                    Some(n) => {
                        path_buf.clear();
                        path_buf.extend_from_slice(r.prefix.as_bytes());
                        path_buf.extend_from_slice(r.strings.get(c.path));
                        n.class(&path_buf, j as u32 + 1)
                    }
                    None => st.class,
                }
            };
            let add = |cells: &mut Vec<[Cell; 3]>, class: u8, f: &dyn Fn(&mut Cell)| {
                for p in periods(cmask) {
                    f(&mut cells[p][class as usize]);
                }
            };
            let gone = |s: &mut Summary, o: u32| {
                let (class, age) = if o == UNKNOWN {
                    (attr::UNTRACKED, AGES - 1)
                } else {
                    let days = (st.time - steps[(o >> 2) as usize].time).max(0) / 86_400;
                    ((o & 3) as u8, (days as usize).min(AGES - 1))
                };
                for p in periods(cmask) {
                    s.cells[p][class as usize].removed += 1;
                    s.ages[(p * 3 + class as usize) * AGES + age] += 1;
                }
            };
            let Some((nb, nn)) = c.new else {
                for &o in &old {
                    gone(&mut s, o);
                }
                continue;
            };
            let whole = [0, old.len() as u32, 0, nn];
            let hunks: &[u32] = if c.old.is_none() || c.hunks.is_empty() && old.len() != nn as usize
            {
                &whole
            } else {
                &c.hunks
            };
            let from_p2: Option<Vec<u32>> = p2.map(|(o2, pairs)| {
                let mut m = vec![UNKNOWN; nn as usize];
                for pr in pairs.chunks(2) {
                    if let (Some(slot), Some(&o)) =
                        (m.get_mut(pr[0] as usize), o2.get(pr[1] as usize))
                    {
                        *slot = o;
                    }
                }
                m
            });
            let mut out: Vec<u32> = Vec::with_capacity(nn as usize);
            let mut po = 0usize;
            for h in hunks.chunks(4) {
                let (os, ol, ns, nl) = (h[0] as usize, h[1] as usize, h[2] as usize, h[3] as usize);
                out.extend_from_slice(&old[po.min(old.len())..os.min(old.len())]);
                for &o in &old[os.min(old.len())..(os + ol).min(old.len())] {
                    if cmask != 0 {
                        gone(&mut s, o);
                    }
                }
                for j in ns..ns + nl {
                    let o = match &from_p2 {
                        Some(m) if m[j] != UNKNOWN => m[j],
                        _ => {
                            let class = if merge { st.class } else { class_of(j) };
                            ((i as u32) << 2) | u32::from(class)
                        }
                    };
                    out.push(o);
                }
                if cmask != 0 {
                    let mut per = [(0u64, 0u64); 3];
                    for (k, &o) in out[out.len() - nl..].iter().enumerate() {
                        let e = &mut per[(o & 3) as usize];
                        e.0 += 1;
                        e.1 += u64::from(k >= ol);
                    }
                    for (class, &(n, w)) in per.iter().enumerate() {
                        if n > 0 {
                            add(&mut s.cells, class as u8, &|cell| {
                                cell.added += n;
                                cell.new_work += w;
                            });
                        }
                    }
                }
                po = os + ol;
            }
            if po < old.len() {
                out.extend_from_slice(&old[po..]);
            }
            out.resize(nn as usize, UNKNOWN);
            if cmask != 0 {
                for (pairs, moved) in [(&c.moved, true), (&c.copied, false)] {
                    for r in pairs.chunks(2) {
                        for &o in &out[(r[0] as usize).min(out.len())
                            ..((r[0] + r[1]) as usize).min(out.len())]
                        {
                            add(&mut s.cells, (o & 3) as u8, &|cell| {
                                if moved {
                                    cell.moved += 1;
                                } else {
                                    cell.copied += 1;
                                }
                            });
                        }
                    }
                }
            }
            if wanted {
                state.entry(nb).or_default().push((i as u32, out));
            }
        }
        if let (Some(w), Some(b)) = (dump.as_mut(), before) {
            use std::io::Write;
            let a = totals(&s);
            let _ = writeln!(w, "{}\t{}\t{}\t{}", st.id, a.0 - b.0, a.1 - b.1, a.2 - b.2);
        }
    }
    if let Some(w) = dump.as_mut() {
        use std::io::Write;
        let _ = w.flush();
    }
    let tip_start: Vec<u32> = steps
        .iter()
        .position(|st| st.id == r.tip_id)
        .map(|i| vec![i as u32])
        .unwrap_or_default();
    let at_tip = |b: &ObjectId| state.get(b).map(|v| &v[pick(v, &tip_start, steps)].1);
    if let Some(file) = std::env::var_os("TRACKIT_DUMP_ORIGINS") {
        dump_origins(&file, r, steps, &at_tip);
    }
    for (path, b) in r.tip {
        s.tip_paths.push(path.clone());
        let Some(v) = at_tip(b) else {
            continue;
        };
        for &o in v {
            s.tip_lines += 1;
            if o == UNKNOWN || !steps[(o >> 2) as usize].counted {
                s.tip_unknown += 1;
                continue;
            }
            for p in periods(period_mask(r.tip_time, steps[(o >> 2) as usize].time)) {
                s.cells[p][(o & 3) as usize].alive += 1;
            }
        }
    }
    s
}

/// Validation aid: write `path<TAB>line<TAB>origin commit` for every tip line ("-" when unknown).
fn dump_origins<'a>(
    file: &std::ffi::OsStr,
    r: &Replay,
    steps: &[Step],
    at_tip: &dyn Fn(&ObjectId) -> Option<&'a Vec<u32>>,
) {
    use std::io::Write;
    let Ok(f) = std::fs::File::create(file) else {
        return;
    };
    let mut w = std::io::BufWriter::new(f);
    for (path, b) in r.tip {
        for (j, &o) in at_tip(b)
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .enumerate()
        {
            let origin = if o == UNKNOWN {
                "-".to_string()
            } else {
                steps[(o >> 2) as usize].id.to_string()
            };
            let _ = writeln!(w, "{path}\t{}\t{origin}\t{}", j + 1, o & 3);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sides<'a>(v: &'a [(&'a str, &'a str, Vec<u32>)]) -> Vec<Side<'a>> {
        v.iter()
            .map(|(o, n, h)| Side {
                old: o.as_bytes(),
                new: n.as_bytes(),
                hunks: h,
            })
            .collect()
    }

    #[test]
    fn moved_between_files() {
        let body = "def helper(x):\n    y = x + 1\n    return y * 2\n";
        let old_a = format!("import os\n{body}def main():\n    pass\n");
        let new_a = "import os\ndef main():\n    pass\n".to_string();
        let new_b = body.to_string();
        let v = vec![
            (old_a.as_str(), new_a.as_str(), vec![1, 3, 1, 0]),
            ("", new_b.as_str(), vec![0, 0, 0, 3]),
        ];
        let r = moves_and_copies(&sides(&v));
        assert_eq!(r[1].0, vec![0, 3]);
        assert!(r[1].1.is_empty());
        assert!(r[0].0.is_empty());
    }

    #[test]
    fn short_or_partial_matches_are_not_moves() {
        let v = vec![
            (
                "keep\nreturn None\nx = compute()\n",
                "keep\n",
                vec![1, 2, 1, 0],
            ),
            (
                "",
                "return None\nx = compute()\nother = 1\n",
                vec![0, 0, 0, 3],
            ),
        ];
        let r = moves_and_copies(&sides(&v));
        assert!(r[1].0.is_empty());
    }

    #[test]
    fn reindent_is_not_a_move() {
        let v = vec![(
            "if a:\n    x = compute()\n    y = other(x)\n    z = third(y)\n",
            "if a:\n    with lock:\n        x = compute()\n        y = other(x)\n        z = third(y)\n",
            vec![1, 3, 1, 4],
        )];
        assert!(moves_and_copies(&sides(&v))[0].0.is_empty());
    }

    #[test]
    fn copy_of_existing_block() {
        let block = "a = load()\nb = parse(a)\nc = check(b)\nd = store(c)\ne = report(d)\n";
        let old = format!("def f():\n{block}");
        let new = format!("def f():\n{block}def g():\n{block}");
        let v = vec![(old.as_str(), new.as_str(), vec![6, 0, 6, 6])];
        let r = moves_and_copies(&sides(&v));
        assert_eq!(r[0].1, vec![7, 5]);
        assert!(r[0].0.is_empty());
        let short = "a = load()\nb = parse(a)\nc = check(b)\nd = store(c)\n";
        let old = format!("def f():\n{short}");
        let new = format!("def f():\n{short}def g():\n{short}");
        let v = vec![(old.as_str(), new.as_str(), vec![5, 0, 5, 5])];
        assert!(moves_and_copies(&sides(&v))[0].1.is_empty());
    }

    #[test]
    fn block_added_twice_counts_once() {
        let block = "a = load()\nb = parse(a)\nc = check(b)\nd = store(c)\ne = report(d)\n";
        let v = vec![("", block, vec![0, 0, 0, 5]), ("", block, vec![0, 0, 0, 5])];
        let r = moves_and_copies(&sides(&v));
        assert!(r[0].1.is_empty());
        assert_eq!(r[1].1, vec![0, 5]);
    }
}
