use crate::model::*;
use rayon::prelude::*;
use std::collections::HashMap;
use std::hash::BuildHasherDefault;
use std::sync::Arc;

const NONE: u32 = u32::MAX;
const SHARD_BITS: u32 = 10;
const BASE: u64 = 0x100_0000_01b3;

type ShardLocal = (Vec<(u64, u32)>, Vec<usize>);

#[inline]
fn mix(t: u32) -> u64 {
    (t as u64 ^ 0x9E37_79B9).wrapping_mul(0xff51_afd7_ed55_8ccd) | 1
}

fn trivial_runs(toks: &[(u32, u32)]) -> Vec<u32> {
    let n = toks.len();
    let mut run = vec![0u32; n];
    for i in (0..n).rev() {
        run[i] = if i + 2 >= n {
            (n - i) as u32
        } else if toks[i].0 == toks[i + 2].0 {
            run[i + 1] + 1
        } else {
            2
        };
    }
    run
}

fn windows(toks: &[(u32, u32)], base: u32, m: usize, out: &mut Vec<(u64, u32)>) {
    let n = toks.len();
    if n < m {
        return;
    }
    let run = trivial_runs(toks);
    let pow = (1..m).fold(1u64, |p, _| p.wrapping_mul(BASE));
    let mut h = 0u64;
    for t in &toks[..m] {
        h = h.wrapping_mul(BASE).wrapping_add(mix(t.0));
    }
    for i in 0..=n - m {
        if (run[i] as usize) < m {
            out.push((
                h ^ (h >> 31).wrapping_mul(0x94d0_49bb_1331_11eb),
                base + i as u32,
            ));
        }
        if i + m < n {
            h = h
                .wrapping_sub(mix(toks[i].0).wrapping_mul(pow))
                .wrapping_mul(BASE)
                .wrapping_add(mix(toks[i + m].0));
        }
    }
}

type Raw = (usize, u32, usize, u32, u32);

/// Greedy left-to-right maximal matches of file `fb` against the earlier occurrence `source` names per position.
fn extend<'a>(
    tb: &[(u32, u32)],
    fb: usize,
    m: usize,
    source: impl Fn(usize) -> Option<(usize, usize, &'a [(u32, u32)])>,
    mut emit: impl FnMut(usize, u32, u32, u32),
) {
    let mut o = 0usize;
    while o + m <= tb.len() {
        let Some((fa, ca, ta)) = source(o) else {
            o += 1;
            continue;
        };
        let cap = if fa == fb { o - ca } else { usize::MAX };
        if cap < m {
            o += 1;
            continue;
        }
        let lim = cap.min(ta.len() - ca).min(tb.len() - o);
        let mut l = 0;
        while l < lim && ta[ca + l].0 == tb[o + l].0 {
            l += 1;
        }
        if l >= m {
            emit(fa, ca as u32, o as u32, l as u32);
            o += l;
        } else {
            o += 1;
        }
    }
}

fn file_pairs(
    toks: &[&[(u32, u32)]],
    offsets: &[u32],
    canon: &[u32],
    fb: usize,
    m: usize,
) -> Vec<Raw> {
    let base = offsets[fb] as usize;
    let mut out = Vec::new();
    let source = |o: usize| {
        let c = canon[base + o];
        (c != NONE).then(|| {
            let fa = offsets.partition_point(|&x| x as usize <= c as usize) - 1;
            (fa, c as usize - offsets[fa] as usize, toks[fa])
        })
    };
    extend(toks[fb], fb, m, source, |fa, ca, o, l| {
        out.push((fa, ca, fb, o, l))
    });
    out
}

fn shard_local(wins: &[Vec<(u64, u32)>]) -> (Vec<(u64, u32)>, Vec<usize>) {
    let shard = |h: u64| (h >> (64 - SHARD_BITS)) as usize;
    let mut starts = vec![0usize; (1 << SHARD_BITS) + 1];
    for w in wins.iter().flatten() {
        starts[shard(w.0) + 1] += 1;
    }
    for i in 1..starts.len() {
        starts[i] += starts[i - 1];
    }
    let mut flat = vec![(0u64, 0u32); starts[1 << SHARD_BITS]];
    let mut fill = starts.clone();
    for &w in wins.iter().flatten() {
        let s = shard(w.0);
        flat[fill[s]] = w;
        fill[s] += 1;
    }
    (flat, starts)
}

fn canonical(wins: Vec<Vec<(u64, u32)>>, ntok: usize) -> Vec<u32> {
    let per = ntok.div_ceil(rayon::current_num_threads() * 4).max(1 << 14);
    let mut groups: Vec<&[Vec<(u64, u32)>]> = Vec::new();
    let (mut start, mut size) = (0, 0);
    for (i, v) in wins.iter().enumerate() {
        size += v.len();
        if size >= per {
            groups.push(&wins[start..=i]);
            (start, size) = (i + 1, 0);
        }
    }
    groups.push(&wins[start..]);
    let local: Vec<ShardLocal> = groups.into_par_iter().map(shard_local).collect();
    let links: Vec<Vec<(u32, u32)>> = (0..1usize << SHARD_BITS)
        .into_par_iter()
        .map(|s| {
            let mut p: Vec<(u64, u32)> =
                Vec::with_capacity(local.iter().map(|(_, st)| st[s + 1] - st[s]).sum());
            for (flat, st) in &local {
                p.extend_from_slice(&flat[st[s]..st[s + 1]]);
            }
            p.sort_unstable();
            let mut out = Vec::new();
            for g in p.chunk_by(|a, b| a.0 == b.0) {
                out.extend(g[1..].iter().map(|w| (w.1, g[0].1)));
            }
            out
        })
        .collect();
    let mut canon = vec![NONE; ntok];
    for (g, c) in links.into_iter().flatten() {
        canon[g as usize] = c;
    }
    canon
}

#[derive(Default)]
struct IdHasher(u64);

impl std::hash::Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, _: &[u8]) {
        unreachable!("only u64 keys")
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = n;
    }
}

type IdMap<V> = HashMap<u64, V, BuildHasherDefault<IdHasher>>;

fn overlaps(x: (u32, u32), y: (u32, u32)) -> bool {
    x.0 <= y.1 && y.0 <= x.1
}

fn drop_stacked(pairs: &mut Vec<ClonePair>) {
    let mut order: Vec<usize> = (0..pairs.len()).collect();
    let key = |p: &ClonePair| (p.a.path.clone(), p.b.path.clone());
    order.sort_by(|&x, &y| {
        let (p, q) = (&pairs[x], &pairs[y]);
        (key(p), std::cmp::Reverse(p.tokens), x).cmp(&(key(q), std::cmp::Reverse(q.tokens), y))
    });
    let mut keep = vec![false; pairs.len()];
    let mut kept: Vec<((u32, u32), (u32, u32))> = Vec::new();
    for (k, &i) in order.iter().enumerate() {
        let p = &pairs[i];
        if k > 0 && key(&pairs[order[k - 1]]) != key(p) {
            kept.clear();
        }
        let (a, b) = (
            (p.a.start_line, p.a.end_line),
            (p.b.start_line, p.b.end_line),
        );
        let same = p.a.path == p.b.path;
        let stacked = kept.iter().any(|&(x, y)| {
            (overlaps(a, x) && overlaps(b, y)) || (same && overlaps(a, y) && overlaps(b, x))
        });
        if !stacked {
            kept.push((a, b));
            keep[i] = true;
        }
    }
    let mut it = keep.into_iter();
    pairs.retain(|_| it.next().unwrap());
}

/// Window length for `min_tokens`; shorter than 3 would make every window a trivial run.
fn window(min_tokens: u32) -> usize {
    min_tokens.max(3) as usize
}

/// Raw maximal clone matches, duplicated line count and total line count of `files`.
fn matches<'a>(
    files: impl Iterator<Item = &'a FileMetrics>,
    min_tokens: u32,
) -> (Vec<Raw>, u64, u64) {
    let m = window(min_tokens);
    let (toks, code): (Vec<_>, Vec<_>) = files.map(|f| (&f.tokens[..], f.lines.code)).unzip();
    let mut offsets = Vec::with_capacity(toks.len() + 1);
    let mut acc = 0u32;
    for t in &toks {
        offsets.push(acc);
        acc += t.len() as u32;
    }
    offsets.push(acc);

    let wins: Vec<Vec<(u64, u32)>> = toks
        .par_iter()
        .enumerate()
        .map(|(i, t)| {
            let mut v = Vec::with_capacity((t.len() + 1).saturating_sub(m));
            windows(t, offsets[i], m, &mut v);
            v
        })
        .collect();
    let canon = canonical(wins, acc as usize);

    let raw: Vec<Raw> = (0..toks.len())
        .into_par_iter()
        .flat_map_iter(|fb| file_pairs(&toks, &offsets, &canon, fb, m))
        .collect();
    drop(canon);

    let mut marks: Vec<Vec<(u32, u32)>> = vec![Vec::new(); toks.len()];
    for &(fa, ca, fb, o, l) in &raw {
        marks[fa].push((ca, l));
        marks[fb].push((o, l));
    }
    let duplicated_lines: u64 = marks
        .par_iter_mut()
        .enumerate()
        .map(|(f, ranges)| covered_lines(toks[f], ranges, code[f]))
        .sum();
    let total_lines: u64 = code.iter().map(|&c| c as u64).sum();
    (raw, duplicated_lines.min(total_lines), total_lines)
}

/// Distinct source lines covered by token ranges `(start, len)`, capped at `code`.
fn covered_lines(t: &[(u32, u32)], ranges: &mut [(u32, u32)], code: u32) -> u64 {
    if ranges.is_empty() {
        return 0;
    }
    ranges.sort_unstable();
    let mut seen: Vec<u32> = Vec::new();
    let mut end = 0usize;
    for &(s, l) in ranges.iter() {
        let (s, e) = (s as usize, (s + l) as usize);
        for tok in &t[s.max(end)..e.max(end)] {
            seen.push(tok.1);
        }
        end = end.max(e);
    }
    seen.sort_unstable();
    seen.dedup();
    (seen.len() as u64).min(code as u64)
}

fn percent_of(duplicated_lines: u64, total_lines: u64) -> f64 {
    if total_lines == 0 {
        0.0
    } else {
        (duplicated_lines as f64 * 100.0 / total_lines as f64).min(100.0)
    }
}

/// Duplicated-line percentage only, equal to `detect(..).percent`; skips building clone pairs.
pub fn percent(files: &[&FileMetrics], min_tokens: u32) -> f64 {
    let (_, dup, total_lines) = matches(files.iter().copied(), min_tokens);
    percent_of(dup, total_lines)
}

type SlotPair = (u32, u32, u32, u32);

enum Occ {
    One(u32, u32),
    Many(Vec<(u32, u32)>),
}

struct Slot<I> {
    id: I,
    fm: Arc<FileMetrics>,
    wins: Vec<(u64, u32)>,
    pairs: Vec<SlotPair>,
    order: u32,
    seen: u64,
    lines: u64,
}

pub struct Incremental<I> {
    m: usize,
    epoch: u64,
    paths: HashMap<String, u32>,
    slots: Vec<Option<Slot<I>>>,
    free: Vec<u32>,
    occ: IdMap<Occ>,
}

impl<I: PartialEq + Sync> Incremental<I> {
    pub fn new(min_tokens: u32) -> Self {
        Incremental {
            m: window(min_tokens),
            epoch: 0,
            paths: HashMap::new(),
            slots: Vec::new(),
            free: Vec::new(),
            occ: IdMap::default(),
        }
    }

    fn add_occ(&mut self, h: u64, s: u32, p: u32) {
        match self.occ.entry(h) {
            std::collections::hash_map::Entry::Vacant(v) => {
                v.insert(Occ::One(s, p));
            }
            std::collections::hash_map::Entry::Occupied(mut o) => match o.get_mut() {
                Occ::One(a, b) => {
                    let first = (*a, *b);
                    o.insert(Occ::Many(vec![first, (s, p)]));
                }
                Occ::Many(v) => v.push((s, p)),
            },
        }
    }

    fn del_occ(&mut self, h: u64, s: u32) {
        let std::collections::hash_map::Entry::Occupied(mut o) = self.occ.entry(h) else {
            return;
        };
        match o.get_mut() {
            Occ::One(a, _) if *a == s => {
                o.remove();
            }
            Occ::One(..) => {}
            Occ::Many(v) => {
                v.retain(|x| x.0 != s);
                match v[..] {
                    [] => {
                        o.remove();
                    }
                    [(a, b)] => {
                        o.insert(Occ::One(a, b));
                    }
                    _ => {}
                }
            }
        }
    }

    /// Remove slot `s` from the window index, marking the targets of its matches dirty.
    fn drop_slot(&mut self, s: u32, dirty: &mut [bool]) {
        let Some(old) = self.slots[s as usize].take() else {
            return;
        };
        for &(h, _) in &old.wins {
            self.del_occ(h, s);
        }
        for &(fa, ..) in &old.pairs {
            dirty[fa as usize] = true;
        }
    }

    fn holders(&self, h: u64, out: &mut Vec<u32>) {
        match self.occ.get(&h) {
            Some(Occ::One(s, _)) => out.push(*s),
            Some(Occ::Many(v)) => out.extend(v.iter().map(|x| x.0)),
            None => {}
        }
    }

    /// First occurrence of `h` in current file order.
    fn first(&self, h: u64) -> (u32, u32) {
        let order = |&(s, p): &(u32, u32)| (self.slots[s as usize].as_ref().unwrap().order, p);
        match &self.occ[&h] {
            Occ::One(s, p) => (*s, *p),
            Occ::Many(v) => *v.iter().min_by_key(|x| order(x)).unwrap(),
        }
    }

    fn pairs_of(&self, fb: u32) -> Vec<SlotPair> {
        let m = self.m;
        let b = self.slots[fb as usize].as_ref().unwrap();
        let tb = &b.fm.tokens;
        let mut canon = vec![(u32::MAX, 0u32); tb.len()];
        for &(h, p) in &b.wins {
            let c = self.first(h);
            if c != (fb, p) {
                canon[p as usize] = c;
            }
        }
        let mut out = Vec::new();
        let source = |o: usize| {
            let (fa, ca) = canon[o];
            (fa != u32::MAX).then(|| {
                let ta = &self.slots[fa as usize].as_ref().unwrap().fm.tokens;
                (fa as usize, ca as usize, &ta[..])
            })
        };
        extend(tb, fb as usize, m, source, |fa, ca, o, l| {
            out.push((fa as u32, ca, o, l))
        });
        out
    }

    /// Duplicated-line percentage of `files` (path, content id, metrics with tokens), in scan order.
    pub fn update(&mut self, files: Vec<(String, I, Arc<FileMetrics>)>) -> f64 {
        self.epoch += 1;
        let epoch = self.epoch;
        let mut present: Vec<u32> = Vec::with_capacity(files.len());
        let mut keep: Vec<(u32, u32)> = Vec::new();
        let mut incoming = Vec::new();
        for (i, (path, id, fm)) in files.into_iter().enumerate() {
            let s = match self.paths.get(&path) {
                Some(&s) => s,
                None => {
                    let s = self.free.pop().unwrap_or_else(|| {
                        self.slots.push(None);
                        self.slots.len() as u32 - 1
                    });
                    self.paths.insert(path, s);
                    s
                }
            };
            present.push(s);
            if let Some(sl) = self.slots[s as usize].as_mut() {
                sl.seen = epoch;
                if sl.id == id {
                    keep.push((s, i as u32));
                    continue;
                }
            }
            let mut wins = Vec::with_capacity((fm.tokens.len() + 1).saturating_sub(self.m));
            windows(&fm.tokens, 0, self.m, &mut wins);
            incoming.push((s, i as u32, id, fm, wins));
        }
        let gone: Vec<(String, u32)> = self
            .paths
            .iter()
            .filter(|(_, s)| {
                self.slots[**s as usize]
                    .as_ref()
                    .is_some_and(|x| x.seen != epoch)
            })
            .map(|(p, s)| (p.clone(), *s))
            .collect();

        let n = self.slots.len();
        let mut dead = vec![false; n];
        let mut changed: Vec<u64> = Vec::new();
        let olds = incoming.iter().map(|x| x.0).chain(gone.iter().map(|x| x.1));
        for s in olds {
            dead[s as usize] = true;
            if let Some(sl) = &self.slots[s as usize] {
                changed.extend(sl.wins.iter().map(|w| w.0));
            }
        }
        for x in &incoming {
            changed.extend(x.4.iter().map(|w| w.0));
        }
        changed.sort_unstable();
        changed.dedup();
        let before: Vec<Option<(u32, u32)>> = changed
            .iter()
            .map(|h| self.occ.contains_key(h).then(|| self.first(*h)))
            .collect();

        let mut dirty = vec![false; n];
        for (p, s) in gone {
            self.drop_slot(s, &mut dirty);
            self.paths.remove(&p);
            self.free.push(s);
        }
        for &(s, i) in &keep {
            self.slots[s as usize].as_mut().unwrap().order = i;
        }
        let mut redo: Vec<u32> = Vec::with_capacity(incoming.len());
        for (s, i, id, fm, wins) in incoming {
            self.drop_slot(s, &mut dirty);
            for &(h, p) in &wins {
                self.add_occ(h, s, p);
            }
            self.slots[s as usize] = Some(Slot {
                id,
                fm,
                wins,
                pairs: Vec::new(),
                order: i,
                seen: epoch,
                lines: 0,
            });
            redo.push(s);
        }
        for (h, b) in changed.iter().zip(before) {
            if !self.occ.contains_key(h) {
                continue;
            }
            let now = self.first(*h);
            if b != Some(now) || dead[now.0 as usize] {
                self.holders(*h, &mut redo);
            }
        }
        redo.sort_unstable();
        redo.dedup();
        let new_pairs: Vec<(u32, Vec<SlotPair>)> =
            redo.par_iter().map(|&s| (s, self.pairs_of(s))).collect();
        for (s, p) in new_pairs {
            dirty[s as usize] = true;
            let sl = self.slots[s as usize].as_mut().unwrap();
            for &(fa, ..) in sl.pairs.iter().chain(&p) {
                dirty[fa as usize] = true;
            }
            sl.pairs = p;
        }

        let mut marks: Vec<Vec<(u32, u32)>> = vec![Vec::new(); n];
        for &s in &present {
            for &(fa, ca, o, l) in &self.slots[s as usize].as_ref().unwrap().pairs {
                if dirty[fa as usize] {
                    marks[fa as usize].push((ca, l));
                }
                if dirty[s as usize] {
                    marks[s as usize].push((o, l));
                }
            }
        }
        let (mut dup, mut total_lines) = (0u64, 0u64);
        for &s in &present {
            let sl = self.slots[s as usize].as_mut().unwrap();
            if dirty[s as usize] {
                sl.lines = covered_lines(&sl.fm.tokens, &mut marks[s as usize], sl.fm.lines.code);
            }
            dup += sl.lines;
            total_lines += sl.fm.lines.code as u64;
        }
        percent_of(dup.min(total_lines), total_lines)
    }
}

/// Find maximal token clones of at least `min_tokens` tokens (clamped to >= 3) within and across files; pairs whose spans both overlap a longer reported pair are dropped.
pub fn detect(files: &[FileMetrics], min_tokens: u32) -> DupReport {
    let (mut raw, duplicated_lines, total_lines) = matches(files.iter(), min_tokens);

    let span = |f: usize, s: u32, l: u32| {
        let t = &files[f].tokens;
        CloneSpan {
            path: files[f].path.clone(),
            start_line: t[s as usize].1,
            end_line: t[(s + l - 1) as usize].1,
        }
    };

    raw.sort_unstable_by(|x, y| {
        (&files[x.0].path, x.1, &files[x.2].path, x.3).cmp(&(
            &files[y.0].path,
            y.1,
            &files[y.2].path,
            y.3,
        ))
    });
    let mut pairs: Vec<ClonePair> = raw
        .into_iter()
        .map(|(fa, ca, fb, o, l)| ClonePair {
            a: span(fa, ca, l),
            b: span(fb, o, l),
            tokens: l,
        })
        .collect();
    drop_stacked(&mut pairs);

    DupReport {
        percent: percent_of(duplicated_lines, total_lines),
        duplicated_lines,
        total_lines,
        pairs,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fm(path: &str, toks: &[u32]) -> FileMetrics {
        FileMetrics {
            imports: Vec::new(),
            path: path.into(),
            lang: Lang::Python,
            content_hash: 0,
            lines: LineCounts {
                code: (toks.len() as u32).div_ceil(4),
                comment: 0,
                blank: 0,
            },
            functions: vec![],
            tokens: toks
                .iter()
                .enumerate()
                .map(|(i, &t)| (t, i as u32 / 4 + 1))
                .collect(),
        }
    }

    fn prefixed(seed: u32, n: usize, body: &[u32]) -> Vec<u32> {
        [&seq(seed, n)[..], body].concat()
    }

    fn seq(seed: u32, n: usize) -> Vec<u32> {
        let mut x = seed.wrapping_mul(2654435761) | 1;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x % 1000
            })
            .collect()
    }

    #[test]
    fn dup_exact_cross_file() {
        let body = seq(1, 80);
        let a = [prefixed(2, 20, &body), seq(3, 20)].concat();
        let b = prefixed(4, 40, &body);
        let r = detect(&[fm("a", &a), fm("b", &b)], 30);
        assert_eq!(r.pairs.len(), 1);
        let p = &r.pairs[0];
        assert_eq!(p.tokens, 80);
        assert_eq!(
            (p.a.path.as_str(), p.a.start_line, p.a.end_line),
            ("a", 6, 25)
        );
        assert_eq!(
            (p.b.path.as_str(), p.b.start_line, p.b.end_line),
            ("b", 11, 30)
        );
        assert_eq!(r.duplicated_lines, 40);
        assert_eq!(r.total_lines, 30 + 30);
    }

    #[test]
    fn dup_renamed_identifiers_match_after_normalization() {
        let norm = |s: &[u32]| {
            s.iter()
                .map(|&t| if t % 3 == 0 { 7 } else { t })
                .collect::<Vec<_>>()
        };
        let a = seq(5, 60);
        let mut b = a.clone();
        for t in b.iter_mut() {
            if *t % 3 == 0 {
                *t += 3000;
            }
        }
        let raw = detect(&[fm("a", &a), fm("b", &b)], 20);
        assert!(raw.pairs.is_empty());
        let r = detect(&[fm("a", &norm(&a)), fm("b", &norm(&b))], 20);
        assert_eq!(r.pairs.len(), 1);
        assert_eq!(r.pairs[0].tokens, 60);
    }

    #[test]
    fn dup_below_min_tokens_is_ignored() {
        let body = seq(6, 29);
        let a = prefixed(7, 10, &body);
        let b = prefixed(8, 10, &body);
        assert!(detect(&[fm("a", &a), fm("b", &b)], 30).pairs.is_empty());
        assert_eq!(detect(&[fm("a", &a), fm("b", &b)], 29).pairs.len(), 1);
    }

    #[test]
    fn dup_same_file_non_overlapping() {
        let body = seq(9, 50);
        let a = [&body[..], &seq(10, 15), &body].concat();
        let r = detect(&[fm("a", &a)], 25);
        assert_eq!(r.pairs.len(), 1);
        let p = &r.pairs[0];
        assert_eq!(p.tokens, 50);
        assert_eq!(p.a.start_line, 1);
        assert_eq!(p.b.start_line, 65 / 4 + 1);
    }

    #[test]
    fn dup_overlapping_repeat_is_split_not_overlapped() {
        let unit = seq(11, 10);
        let a: Vec<u32> = unit.iter().cycle().take(100).copied().collect();
        let r = detect(&[fm("a", &a)], 20);
        assert_eq!(r.pairs.len(), 3);
        for p in &r.pairs {
            assert!(p.a.end_line < p.b.start_line);
        }
    }

    #[test]
    fn dup_trivial_runs_skipped() {
        let a = vec![5u32; 200];
        let b: Vec<u32> = (0..200).map(|i| if i % 2 == 0 { 1 } else { 2 }).collect();
        assert!(
            detect(&[fm("a", &a), fm("b", &b), fm("c", &a), fm("d", &b)], 20)
                .pairs
                .is_empty()
        );
    }

    #[test]
    fn dup_triplicate_reports_against_first_and_is_deterministic() {
        let body = seq(12, 40);
        let mk = |s| prefixed(s, 8, &body);
        let fs = vec![fm("z", &mk(13)), fm("a", &mk(14)), fm("m", &mk(15))];
        let r1 = detect(&fs, 20);
        let r2 = detect(&fs, 20);
        assert_eq!(r1.pairs.len(), 2);
        let k = |r: &DupReport| {
            r.pairs
                .iter()
                .map(|p| (p.a.path.clone(), p.b.path.clone(), p.tokens))
                .collect::<Vec<_>>()
        };
        assert_eq!(k(&r1), k(&r2));
        assert_eq!(r1.duplicated_lines, 30);
    }

    #[test]
    fn dup_tiny_min_tokens_is_clamped() {
        let body = seq(20, 12);
        let a = prefixed(21, 5, &body);
        let b = prefixed(22, 5, &body);
        for m in [1, 2, 3] {
            let r = detect(&[fm("a", &a), fm("b", &b)], m);
            assert!(r.pairs.iter().any(|p| p.tokens >= 12), "m={m}");
        }
    }

    #[test]
    fn dup_stacked_self_similar_pairs_collapse() {
        let unit = seq(23, 10);
        let toks: Vec<u32> = unit.iter().cycle().take(1000).copied().collect();
        let mut f = fm("a", &toks);
        for t in f.tokens.iter_mut() {
            t.1 = 1;
        }
        f.lines.code = 1;
        let r = detect(std::slice::from_ref(&f), 50);
        assert_eq!(r.pairs.len(), 1);
        assert!(r.percent <= 100.0 && r.duplicated_lines <= r.total_lines);
    }

    #[test]
    fn dup_percent_never_exceeds_hundred() {
        let body = seq(24, 80);
        let mut a = fm("a", &body);
        let mut b = fm("b", &body);
        a.lines.code = 2;
        b.lines.code = 2;
        let r = detect(&[a, b], 20);
        assert_eq!(r.duplicated_lines, 4);
        assert_eq!(r.percent, 100.0);
    }

    #[test]
    fn dup_incremental_matches_full() {
        let body = seq(30, 60);
        let mk = |seed: u32, with: bool| {
            let shared: &[u32] = if with { &body } else { &[] };
            [prefixed(seed, 25, shared), seq(seed + 1000, 15)].concat()
        };
        let unit = seq(31, 12);
        let rep: Vec<u32> = unit.iter().cycle().take(120).copied().collect();
        let mut files: Vec<(String, u32, Vec<u32>)> = (0..8)
            .map(|i| (format!("f{i}"), i, mk(i, i % 3 == 0)))
            .collect();
        files.push(("r".into(), 99, rep));
        let mut inc = Incremental::new(20);
        for step in 0..40u32 {
            let fms: Vec<FileMetrics> = files.iter().map(|(p, _, t)| fm(p, t)).collect();
            let full = detect(&fms, 20).percent;
            let refs: Vec<&FileMetrics> = fms.iter().collect();
            assert_eq!(percent(&refs, 20), full, "step {step}");
            let got = inc.update(
                files
                    .iter()
                    .zip(&fms)
                    .map(|((p, id, _), f)| (p.clone(), *id, Arc::new(f.clone())))
                    .collect(),
            );
            assert_eq!(got, full, "step {step}");
            let k = (step as usize * 5) % files.len();
            match step % 4 {
                0 => {
                    files[k].1 += 100;
                    files[k].2 = mk(step + 50, true);
                }
                1 => {
                    files.remove(k);
                }
                2 => files.insert(k, (format!("n{step}"), 200 + step, mk(step + 70, true))),
                _ => {
                    let t = files[k].2.clone();
                    files.push((format!("c{step}"), 300 + step, t));
                }
            }
        }
    }

    #[test]
    fn dup_large_input_is_fast() {
        let mut fs = Vec::new();
        for i in 0..400 {
            let mut v = seq(100 + i, 2500);
            if i % 2 == 1 {
                v.extend(seq(99, 500));
            }
            fs.push(fm(&format!("f{i}"), &v));
        }
        let mut dt = std::time::Duration::MAX;
        let mut r = DupReport::default();
        for _ in 0..7 {
            let t = std::time::Instant::now();
            r = detect(&fs, 50);
            dt = dt.min(t.elapsed());
        }
        eprintln!(
            "1M tokens: {:?} pairs={} pct={:.2}",
            dt,
            r.pairs.len(),
            r.percent
        );
        assert_eq!(r.pairs.len(), 199);
    }

    #[test]
    #[ignore]
    fn dup_validate_dir() {
        let dir = std::env::var("TRACKIT_DUP_DIR").expect("TRACKIT_DUP_DIR");
        let t0 = std::time::Instant::now();
        let fs: Vec<FileMetrics> = ignore::Walk::new(&dir)
            .flatten()
            .filter_map(|e| {
                let path = e.path().to_string_lossy();
                let lang = crate::lang::detect(&path)?;
                let src = std::fs::read(e.path()).ok()?;
                crate::lang::analyze(&path, lang, &src, true).ok()
            })
            .collect();
        let ntok: usize = fs.iter().map(|f| f.tokens.len()).sum();
        let t1 = std::time::Instant::now();
        let mut r = detect(&fs, 50);
        let mut best = t1.elapsed();
        for _ in 0..5 {
            let t = std::time::Instant::now();
            r = detect(&fs, 50);
            best = best.min(t.elapsed());
        }
        eprintln!(
            "files={} tokens={ntok} tokenize={:?} detect={best:?} pairs={} dup_lines={} total={} pct={:.2}",
            fs.len(),
            t1 - t0,
            r.pairs.len(),
            r.duplicated_lines,
            r.total_lines,
            r.percent
        );
        if let Ok(out) = std::env::var("TRACKIT_DUP_OUT") {
            std::fs::write(out, serde_json::to_string_pretty(&r).unwrap()).unwrap();
        }
    }
}
