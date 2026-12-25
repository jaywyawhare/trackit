use gix::diff::blob::{Algorithm, Diff, IndentHeuristic, IndentLevel, Token};
use hashbrown::HashTable;

/// True if the first 8000 bytes contain a NUL, like git's binary detection.
pub fn is_binary(d: &[u8]) -> bool {
    memchr::memchr(0, &d[..d.len().min(8000)]).is_some()
}

/// Number of lines, counting a final line without a newline; 0 for binary data.
pub fn count_lines(d: &[u8]) -> u32 {
    if is_binary(d) {
        return 0;
    }
    lines(d) as u32
}

pub fn lines(d: &[u8]) -> usize {
    let mut n = 0usize;
    for c in d.chunks(4096) {
        n += c.iter().filter(|&&b| b == b'\n').count();
    }
    n + usize::from(d.last().is_some_and(|&b| b != b'\n'))
}

fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    let mut i = 0;
    while i + 64 <= n && a[i..i + 64] == b[i..i + 64] {
        i += 64;
    }
    while i < n && a[i] == b[i] {
        i += 1;
    }
    i
}

fn common_suffix(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    let (la, lb) = (a.len(), b.len());
    let mut i = 0;
    while i + 64 <= n && a[la - i - 64..la - i] == b[lb - i - 64..lb - i] {
        i += 64;
    }
    while i < n && a[la - i - 1] == b[lb - i - 1] {
        i += 1;
    }
    i
}

/// Line `k` counted back from the end of `d` (0 is the last line), with its terminator.
fn nth_line_back(d: &[u8], k: usize) -> &[u8] {
    let mut end = d.len();
    for _ in 0..k {
        match memchr::memrchr(b'\n', &d[..end.saturating_sub(1)]) {
            Some(i) => end = i + 1,
            None => return &[],
        }
    }
    let start = memchr::memrchr(b'\n', &d[..end.saturating_sub(1)]).map_or(0, |i| i + 1);
    &d[start..end]
}

/// Lines of `d`, each with its terminator.
pub fn split(d: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut start = 0;
    let mut nl = memchr::memchr_iter(b'\n', d);
    std::iter::from_fn(move || {
        let end = match nl.next() {
            Some(i) => i + 1,
            None if start < d.len() => d.len(),
            None => return None,
        };
        let line = &d[start..end];
        start = end;
        Some(line)
    })
}

/// Fast word-wise line hash; collisions are resolved by comparing the lines.
fn hash(l: &[u8]) -> u64 {
    const K: u64 = 0xf135_7aea_2e62_a9c5;
    let mut h = l.len() as u64;
    let mut words = l.chunks_exact(8);
    for w in &mut words {
        h = (h ^ u64::from_le_bytes(w.try_into().expect("8 bytes")))
            .wrapping_mul(K)
            .rotate_left(26);
    }
    let r = words.remainder();
    if !r.is_empty() {
        let mut t = [0u8; 8];
        t[..r.len()].copy_from_slice(r);
        h = (h ^ u64::from_le_bytes(t)).wrapping_mul(K).rotate_left(26);
    }
    h.wrapping_mul(K)
}

/// Bitset over line buckets, a cheap "might be present" prefilter.
pub struct Bits(Box<[u64; 1024]>);

impl Default for Bits {
    /// An empty set.
    fn default() -> Self {
        Self(Box::new([0; 1024]))
    }
}

impl Bits {
    /// Mark the bucket of line `l`.
    pub fn add(&mut self, l: &[u8]) {
        let k = bucket(l);
        self.0[k >> 6] |= 1 << (k & 63);
    }

    /// False only if no added line shares the bucket of `l`.
    pub fn has(&self, l: &[u8]) -> bool {
        let k = bucket(l);
        self.0[k >> 6] & (1 << (k & 63)) != 0
    }
}

/// Cheap fingerprint bucket of a line (length, first and last 8 bytes) for the prefilter bitset.
fn bucket(l: &[u8]) -> usize {
    let word = |s: &[u8]| {
        let mut t = [0u8; 8];
        t[..s.len()].copy_from_slice(s);
        u64::from_le_bytes(t)
    };
    let n = l.len();
    let (head, tail) = if n >= 8 {
        (word(&l[..8]), word(&l[n - 8..]))
    } else {
        (word(l), 0)
    };
    let h = (head ^ tail.rotate_left(29) ^ n as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (h >> 48) as usize
}

#[derive(Default)]
pub struct Differ {
    before: Vec<Token>,
    after: Vec<Token>,
    shared: Vec<Token>,
    seen: Bits,
    diff: Diff,
}

impl Differ {
    /// (added, removed) lines from `a` to `b`, hashing only the changed middle while keeping git's Myers counts.
    pub fn numstat(&mut self, a: &[u8], b: &[u8]) -> (u32, u32) {
        self.run(a, b, None)
    }

    /// Like `numstat`, also appending 0-based (old start, old len, new start, new len) hunks; binary data gives none.
    pub fn hunks(&mut self, a: &[u8], b: &[u8], out: &mut Vec<u32>) -> (u32, u32) {
        self.run(a, b, Some(out))
    }

    fn run<'x>(&mut self, a: &'x [u8], b: &'x [u8], out: Option<&mut Vec<u32>>) -> (u32, u32) {
        if is_binary(a) || is_binary(b) {
            return (0, 0);
        }
        let whole = |out: Option<&mut Vec<u32>>, start: usize, old: usize, new: usize| {
            if let Some(o) = out.filter(|_| old + new > 0) {
                o.extend_from_slice(&[start as u32, old as u32, start as u32, new as u32]);
            }
            (new as u32, old as u32)
        };
        if a.is_empty() || b.is_empty() {
            return whole(out, 0, lines(a), lines(b));
        }
        let p = common_prefix(a, b);
        let pre = memchr::memrchr(b'\n', &a[..p]).map_or(0, |i| i + 1);
        let (ra, rb) = (&a[pre..], &b[pre..]);
        let s = common_suffix(ra, rb);
        let suf = memchr::memchr(b'\n', &ra[ra.len() - s..]).map_or(0, |q| s - q - 1);
        let (ma, mb) = (&ra[..ra.len() - suf], &rb[..rb.len() - suf]);
        if ma.is_empty() || mb.is_empty() {
            let start = if out.is_some() { lines(&a[..pre]) } else { 0 };
            return whole(out, start, lines(ma), lines(mb));
        }
        let mut ids: HashTable<(u64, u32, &'x [u8])> =
            HashTable::with_capacity((ma.len() + mb.len()) / 32);
        let seen = &mut self.seen;
        seen.0.fill(0);
        let mut intern = |l: &'x [u8]| -> Token {
            let next = ids.len() as u32;
            seen.add(l);
            let h = hash(l);
            let e = ids
                .entry(h, |e| e.0 == h && e.2 == l, |e| e.0)
                .or_insert((h, next, l));
            Token(e.get().1)
        };
        let mid_a: Vec<Token> = split(ma).map(&mut intern).collect();
        let only_a = mid_a.iter().map(|t| t.0 + 1).max().unwrap_or(0);
        let mid_b: Vec<Token> = split(mb).map(&mut intern).collect();
        if mid_b.iter().all(|t| t.0 >= only_a) {
            let start = if out.is_some() { lines(&a[..pre]) } else { 0 };
            return whole(out, start, mid_a.len(), mid_b.len());
        }
        let filler = Token(ids.len() as u32);
        let tok = |l: &[u8]| -> Token {
            if !seen.has(l) {
                return filler;
            }
            let h = hash(l);
            ids.find(h, |e| e.0 == h && e.2 == l)
                .map_or(filler, |e| Token(e.1))
        };
        self.shared.clear();
        self.shared.extend(split(&a[..pre]).map(tok));
        let head = self.shared.len();
        self.shared.extend(split(&ra[ra.len() - suf..]).map(tok));
        for (out, mid) in [(&mut self.before, &mid_a), (&mut self.after, &mid_b)] {
            out.clear();
            out.extend_from_slice(&self.shared[..head]);
            out.extend_from_slice(mid);
            out.extend_from_slice(&self.shared[head..]);
        }
        self.diff
            .compute_with(Algorithm::Myers, &self.before, &self.after, filler.0 + 1);
        if let Some(o) = out {
            let mut content: Vec<&[u8]> = vec![&[]; filler.0 as usize];
            for e in ids.iter() {
                content[e.1 as usize] = e.2;
            }
            let base = filler.0 + 1;
            let n_before = self.before.len() as u32;
            for (toks, off) in [(&mut self.before, base), (&mut self.after, base + n_before)] {
                for (i, t) in toks.iter_mut().enumerate() {
                    if *t == filler {
                        *t = Token(off + i as u32);
                    }
                }
            }
            let (prefix, suffix) = (&a[..pre], &ra[ra.len() - suf..]);
            let (mid_a, mid_b) = (mid_a.len(), mid_b.len());
            let line_of = |t: Token| -> &[u8] {
                if t.0 < filler.0 {
                    return content[t.0 as usize];
                }
                let (i, mid) = if t.0 >= base + n_before {
                    ((t.0 - base - n_before) as usize, mid_b)
                } else {
                    ((t.0 - base) as usize, mid_a)
                };
                if i < head {
                    nth_line_back(prefix, head - 1 - i)
                } else {
                    split(suffix).nth(i - head - mid).unwrap_or_default()
                }
            };
            self.diff.postprocess_with(
                &self.before,
                &self.after,
                IndentHeuristic::new(|t: Token| {
                    IndentLevel::for_ascii_line(line_of(t).iter().copied(), 8)
                }),
            );
            for h in self.diff.hunks() {
                o.extend_from_slice(&[
                    h.before.start,
                    h.before.end - h.before.start,
                    h.after.start,
                    h.after.end - h.after.start,
                ]);
            }
        }
        (self.diff.count_additions(), self.diff.count_removals())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(a: &[u8], b: &[u8]) -> (u32, u32) {
        if is_binary(a) || is_binary(b) {
            return (0, 0);
        }
        let input = gix::diff::blob::InternedInput::new(a, b);
        let diff = Diff::compute(Algorithm::Myers, &input);
        (diff.count_additions(), diff.count_removals())
    }

    #[test]
    fn matches_full_interning() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut rnd = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let pool: Vec<&[u8]> = vec![b"", b"}", b"a", b"bb", b"{", b"x = 1", b"    return y"];
        let mut d = Differ::default();
        for _ in 0..3000 {
            let make = |rnd: &mut dyn FnMut(u64) -> u64| {
                let n = rnd(40);
                let mut v = Vec::new();
                for _ in 0..n {
                    v.extend_from_slice(pool[rnd(pool.len() as u64) as usize]);
                    v.push(b'\n');
                }
                if rnd(3) == 0 {
                    v.pop();
                }
                v
            };
            let a = make(&mut rnd);
            let mut b = a.clone();
            for _ in 0..rnd(4) {
                let at = rnd(b.len() as u64 + 1) as usize;
                let other = make(&mut rnd);
                let cut = rnd(4) as usize;
                let end = (at + cut * 3).min(b.len());
                b.splice(at..end, other.into_iter().take(rnd(12) as usize));
            }
            assert_eq!(d.numstat(&a, &b), reference(&a, &b), "{a:?} -> {b:?}");
            check_hunks(&mut d, &a, &b);
            assert_eq!(d.numstat(&b, &a), reference(&b, &a));
        }
    }

    /// Hunks must be a valid edit script: lines outside them pair up equal, and they sum to the counts.
    fn check_hunks(d: &mut Differ, a: &[u8], b: &[u8]) {
        let mut h = Vec::new();
        let (add, rem) = d.hunks(a, b, &mut h);
        assert_eq!((add, rem), d.numstat(a, b));
        let la: Vec<&[u8]> = split(a).collect();
        let lb: Vec<&[u8]> = split(b).collect();
        if is_binary(a) || is_binary(b) {
            assert!(h.is_empty());
            return;
        }
        let (mut i, mut j, mut sa, mut sb) = (0usize, 0usize, 0u32, 0u32);
        for c in h.chunks(4) {
            let (os, ol, ns, nl) = (c[0] as usize, c[1] as usize, c[2] as usize, c[3] as usize);
            assert!(os >= i && ns >= j && os - i == ns - j, "{a:?} {b:?} {h:?}");
            while i < os {
                assert_eq!(la[i], lb[j], "{a:?} {b:?} {h:?}");
                i += 1;
                j += 1;
            }
            i += ol;
            j += nl;
            sa += nl as u32;
            sb += ol as u32;
        }
        assert_eq!(la.len() - i, lb.len() - j, "{a:?} {b:?} {h:?}");
        while i < la.len() {
            assert_eq!(la[i], lb[j]);
            i += 1;
            j += 1;
        }
        assert_eq!((sa, sb), (add, rem));
    }

    #[test]
    fn edges() {
        let mut d = Differ::default();
        for (a, b) in [
            (&b"foo"[..], &b"foo\n"[..]),
            (b"x\nfoo", b"y\nfoo"),
            (b"a\nb\n", b"a\nb\nc"),
            (b"a\nb", b"a\nbc"),
            (b"x\n", b"x\nx\n"),
            (b"\n\n\n", b"\n\n"),
            (b"a\0", b"b"),
        ] {
            assert_eq!(d.numstat(a, b), reference(a, b), "{a:?} {b:?}");
            assert_eq!(d.numstat(b, a), reference(b, a), "{b:?} {a:?}");
            check_hunks(&mut d, a, b);
            check_hunks(&mut d, b, a);
        }
    }
}
