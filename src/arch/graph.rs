use std::collections::{HashMap, HashSet, VecDeque};

/// Strongly connected components of two or more members (self loops ignored), sorted, ordered by smallest member.
pub fn cycle_groups(adj: &[Vec<u32>]) -> Vec<Vec<u32>> {
    let mut groups = nontrivial_sccs(adj, None);
    groups.sort_unstable_by_key(|g| g[0]);
    groups
}

/// Components of two or more members, each sorted.
fn nontrivial_sccs(adj: &[Vec<u32>], keep: Option<&[bool]>) -> Vec<Vec<u32>> {
    let mut groups = scc(adj, keep);
    groups.retain(|g| g.len() > 1);
    for g in &mut groups {
        g.sort_unstable();
    }
    groups
}

/// Iterative Tarjan over `adj`, optionally restricted to vertices with `keep[v]`.
fn scc(adj: &[Vec<u32>], keep: Option<&[bool]>) -> Vec<Vec<u32>> {
    let n = adj.len();
    let ok = |v: usize| keep.is_none_or(|k| k[v]);
    let mut index = vec![u32::MAX; n];
    let mut low = vec![0u32; n];
    let mut on = vec![false; n];
    let mut stack: Vec<u32> = Vec::new();
    let mut out = Vec::new();
    let mut next = 0u32;
    let mut work: Vec<(u32, usize)> = Vec::new();
    for root in 0..n {
        if index[root] != u32::MAX || !ok(root) {
            continue;
        }
        work.push((root as u32, 0));
        while let Some(&mut (v, ref mut ei)) = work.last_mut() {
            let v = v as usize;
            if *ei == 0 && index[v] == u32::MAX {
                index[v] = next;
                low[v] = next;
                next += 1;
                stack.push(v as u32);
                on[v] = true;
            }
            if let Some(&w) = adj[v].get(*ei) {
                *ei += 1;
                let w = w as usize;
                if !ok(w) {
                    continue;
                }
                if index[w] == u32::MAX {
                    work.push((w as u32, 0));
                } else if on[w] {
                    low[v] = low[v].min(index[w]);
                }
                continue;
            }
            work.pop();
            if let Some(&(p, _)) = work.last() {
                low[p as usize] = low[p as usize].min(low[v]);
            }
            if low[v] == index[v] {
                let start = stack.iter().rposition(|&w| w as usize == v).unwrap();
                for &w in &stack[start..] {
                    on[w as usize] = false;
                }
                out.push(stack[start..].to_vec());
                stack.truncate(start);
            }
        }
    }
    out
}

pub struct Cut {
    pub cut: Vec<(u32, u32, usize)>,
    pub cycles: usize,
    pub complete: bool,
}

/// Elementary cycles on `members` (Johnson 1975) as edge lists, capped by `max` and a step budget, plus a completeness flag.
fn cycles(adj: &[Vec<u32>], members: &[u32], max: usize) -> (Vec<Vec<(u32, u32)>>, bool) {
    let local: HashMap<u32, usize> = members.iter().enumerate().map(|(i, &m)| (m, i)).collect();
    let n = members.len();
    let ladj: Vec<Vec<usize>> = members
        .iter()
        .map(|&u| {
            adj[u as usize]
                .iter()
                .filter_map(|v| local.get(v).copied())
                .collect()
        })
        .collect();
    struct J<'a> {
        adj: &'a [Vec<usize>],
        blocked: Vec<bool>,
        bmap: Vec<Vec<usize>>,
        path: Vec<usize>,
        out: Vec<Vec<usize>>,
        max: usize,
        steps: usize,
        budget: usize,
        s: usize,
    }
    impl J<'_> {
        fn unblock(&mut self, u: usize) {
            let mut st = vec![u];
            while let Some(x) = st.pop() {
                if self.blocked[x] {
                    self.blocked[x] = false;
                    st.append(&mut std::mem::take(&mut self.bmap[x]));
                }
            }
        }
        fn circuit(&mut self, v: usize) -> bool {
            let mut found = false;
            self.path.push(v);
            self.blocked[v] = true;
            for i in 0..self.adj[v].len() {
                let w = self.adj[v][i];
                if w < self.s {
                    continue;
                }
                self.steps += 1;
                if self.out.len() >= self.max || self.steps >= self.budget {
                    break;
                }
                if w == self.s {
                    self.out.push(self.path.clone());
                    found = true;
                } else if !self.blocked[w] && self.circuit(w) {
                    found = true;
                }
            }
            if found {
                self.unblock(v);
            } else {
                for &w in &self.adj[v] {
                    if w >= self.s && !self.bmap[w].contains(&v) {
                        self.bmap[w].push(v);
                    }
                }
            }
            self.path.pop();
            found
        }
    }
    let mut j = J {
        adj: &ladj,
        blocked: vec![false; n],
        bmap: vec![Vec::new(); n],
        path: Vec::new(),
        out: Vec::new(),
        max,
        steps: 0,
        budget: max.saturating_mul(200).max(100_000),
        s: 0,
    };
    for s in 0..n {
        if j.out.len() >= max || j.steps >= j.budget {
            break;
        }
        j.s = s;
        j.blocked[s..].fill(false);
        for b in &mut j.bmap[s..] {
            b.clear();
        }
        j.circuit(s);
    }
    let complete = j.out.len() < max && j.steps < j.budget;
    let out = j
        .out
        .into_iter()
        .map(|c| {
            (0..c.len())
                .map(|i| (members[c[i]], members[c[(i + 1) % c.len()]]))
                .collect()
        })
        .collect();
    (out, complete)
}

fn acyclic_without(adj: &[Vec<u32>], members: &[u32], cut: &HashSet<(u32, u32)>) -> Vec<Vec<u32>> {
    let set: HashSet<u32> = members.iter().copied().collect();
    let mut sub = vec![Vec::new(); adj.len()];
    let mut keep = vec![false; adj.len()];
    for &u in members {
        keep[u as usize] = true;
        sub[u as usize] = adj[u as usize]
            .iter()
            .copied()
            .filter(|v| set.contains(v) && !cut.contains(&(u, *v)))
            .collect();
    }
    nontrivial_sccs(&sub, Some(&keep))
}

/// Greedy small set of edges that makes the group acyclic; ties go to the lighter edge, then the higher `key` churn.
pub fn cut_group(
    adj: &[Vec<u32>],
    members: &[u32],
    max: usize,
    key: impl Fn(u32, u32) -> (u32, u32),
) -> Cut {
    let mut cut: Vec<(u32, u32, usize)> = Vec::new();
    let mut cutset: HashSet<(u32, u32)> = HashSet::new();
    let mut total = 0;
    let mut complete = true;
    let mut pending = vec![members.to_vec()];
    while let Some(grp) = pending.pop() {
        let sub: Vec<Vec<u32>> = adj
            .iter()
            .enumerate()
            .map(|(u, a)| {
                a.iter()
                    .copied()
                    .filter(|&v| !cutset.contains(&(u as u32, v)))
                    .collect()
            })
            .collect();
        let (cyc, done) = cycles(&sub, &grp, max.max(1));
        total += cyc.len();
        complete &= done;
        let mut on: HashMap<(u32, u32), Vec<usize>> = HashMap::new();
        for (i, c) in cyc.iter().enumerate() {
            for &e in c {
                on.entry(e).or_default().push(i);
            }
        }
        let mut alive = vec![true; cyc.len()];
        let mut count: HashMap<(u32, u32), usize> = on.iter().map(|(e, v)| (*e, v.len())).collect();
        loop {
            let best = count
                .iter()
                .filter(|(_, c)| **c > 0)
                .max_by(|(a, ca), (b, cb)| {
                    let (ka, kb) = (key(a.0, a.1), key(b.0, b.1));
                    ca.cmp(cb)
                        .then(kb.0.cmp(&ka.0))
                        .then(ka.1.cmp(&kb.1))
                        .then(b.cmp(a))
                })
                .map(|(e, c)| (*e, *c));
            let Some((e, c)) = best else { break };
            cut.push((e.0, e.1, c));
            cutset.insert(e);
            for &ci in &on[&e] {
                if std::mem::replace(&mut alive[ci], false) {
                    for &f in &cyc[ci] {
                        *count.get_mut(&f).unwrap() -= 1;
                    }
                }
            }
        }
        let rest = acyclic_without(adj, &grp, &cutset);
        if !rest.is_empty() {
            complete = false;
            pending.extend(rest);
        }
    }
    if cut.len() <= 200 {
        for i in (0..cut.len()).rev() {
            let e = (cut[i].0, cut[i].1);
            cutset.remove(&e);
            if acyclic_without(adj, members, &cutset).is_empty() {
                cut.remove(i);
            } else {
                cutset.insert(e);
            }
        }
    }
    Cut {
        cut,
        cycles: total,
        complete,
    }
}

/// Shortest cycle through the first member, as a closed path (first vertex repeated last).
pub fn shortest_cycle(adj: &[Vec<u32>], members: &[u32]) -> Vec<u32> {
    let set: HashSet<u32> = members.iter().copied().collect();
    let s = members[0];
    let mut prev: HashMap<u32, u32> = HashMap::new();
    let mut q = VecDeque::from([s]);
    while let Some(u) = q.pop_front() {
        for &v in &adj[u as usize] {
            if !set.contains(&v) {
                continue;
            }
            if v == s {
                let mut path = vec![u];
                let mut x = u;
                while x != s {
                    x = prev[&x];
                    path.push(x);
                }
                path.reverse();
                path.push(s);
                return path;
            }
            if let std::collections::hash_map::Entry::Vacant(e) = prev.entry(v) {
                e.insert(u);
                q.push_back(v);
            }
        }
    }
    vec![s]
}

/// Vertices reachable from `s` (excluding `s` unless it is on a cycle).
pub fn reachable(adj: &[Vec<u32>], s: u32) -> Vec<bool> {
    let mut seen = vec![false; adj.len()];
    let mut st = vec![s];
    while let Some(u) = st.pop() {
        for &v in &adj[u as usize] {
            if !seen[v as usize] {
                seen[v as usize] = true;
                st.push(v);
            }
        }
    }
    seen
}
