use crate::gate::{git_stdout, nul_names};
use crate::model::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

pub const DEFAULT_FILE: &str = ".trackit-baseline.json";
pub const VERSION: u32 = 2;
pub const FINGERPRINT_VERSION: u32 = 1;
pub const LEGACY_RULES: &[&str] = &[
    "complexity/ccn",
    "complexity/cognitive",
    "size/function-nloc",
    "size/params",
    "size/nesting",
    "size/file-nloc",
    "duplication/clone",
    "history/hotspot",
];
const RULE_VERSIONS: &[(&str, u32)] = &[];

/// Version of rule `id`; rules not listed are at version 1.
pub fn rule_version(id: &str) -> u32 {
    RULE_VERSIONS
        .iter()
        .find(|(r, _)| *r == id)
        .map_or(1, |(_, v)| *v)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BaselineState {
    New,
    Unchanged,
    Absent,
}

impl BaselineState {
    /// SARIF `baselineState` value.
    pub fn as_str(self) -> &'static str {
        match self {
            BaselineState::New => "new",
            BaselineState::Unchanged => "unchanged",
            BaselineState::Absent => "absent",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub fingerprint: String,
    pub rule: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    #[serde(default = "legacy_severity")]
    pub severity: Severity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sig: Option<String>,
}

fn legacy_severity() -> Severity {
    Severity::Error
}

impl From<&Finding> for Entry {
    fn from(f: &Finding) -> Self {
        Entry {
            fingerprint: f.fingerprint.clone(),
            rule: f.rule.clone(),
            path: f.path.clone(),
            symbol: f.symbol.clone(),
            severity: f.severity,
            value: Some(f.value),
            peer: f.related.first().map(|r| r.path.clone()),
            sig: None,
        }
    }
}

fn is_zero(v: &u32) -> bool {
    *v == 0
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Baseline {
    pub version: u32,
    pub tool_version: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub fingerprint_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<BTreeMap<String, u32>>,
    pub entries: Vec<Entry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum How {
    Exact,
    Renamed,
    Moved,
}

#[derive(Debug, Clone, Default)]
pub struct Carry {
    pub renames: HashMap<String, String>,
    pub sigs: Vec<Option<String>>,
}

impl Carry {
    fn is_empty(&self) -> bool {
        self.renames.is_empty() && self.sigs.iter().all(Option::is_none)
    }
}

#[derive(Debug, Clone, Default)]
pub struct Comparison {
    pub new: Vec<Finding>,
    pub unchanged: Vec<Finding>,
    pub absent: Vec<Entry>,
    pub states: Vec<BaselineState>,
    pub matched: Vec<Option<Matched>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Matched {
    pub how: How,
    pub value: Option<f64>,
    pub old: Option<Entry>,
}

impl Comparison {
    /// Treat absent entries matching `keep` as still present so they are not resolved.
    pub fn keep_absent(&mut self, keep: impl Fn(&Entry) -> bool) {
        self.absent.retain(|e| !keep(e));
    }

    /// Baselined value and current value of finding `i` when both are known.
    pub fn delta(&self, i: usize, findings: &[Finding]) -> Option<(f64, f64)> {
        let m = self.matched.get(i)?.as_ref()?;
        Some((m.value?, findings.get(i)?.value))
    }
}

fn entry_order(a: &Entry, b: &Entry) -> std::cmp::Ordering {
    (&a.path, &a.rule, &a.fingerprint).cmp(&(&b.path, &b.rule, &b.fingerprint))
}

impl Baseline {
    /// Build a baseline covering every given finding, sorted for stable diffs.
    pub fn from_findings(findings: &[Finding]) -> Self {
        let mut entries: Vec<Entry> = findings.iter().map(Entry::from).collect();
        entries.sort_by(entry_order);
        Baseline {
            version: VERSION,
            tool_version: env!("CARGO_PKG_VERSION").into(),
            fingerprint_version: FINGERPRINT_VERSION,
            entries,
            ..Default::default()
        }
    }

    /// Parse baseline JSON and migrate it to the current identity scheme.
    pub fn parse(bytes: &[u8]) -> anyhow::Result<Self> {
        let mut b: Baseline = serde_json::from_slice(bytes)?;
        b.migrate()?;
        Ok(b)
    }

    /// Bring fingerprints to `FINGERPRINT_VERSION` (no field means v1), refusing files from a newer scheme.
    pub fn migrate(&mut self) -> anyhow::Result<()> {
        match self.fingerprint_version {
            0 | FINGERPRINT_VERSION => {
                self.fingerprint_version = FINGERPRINT_VERSION;
                Ok(())
            }
            v => anyhow::bail!(
                "fingerprint version {v} is newer than this trackit supports ({FINGERPRINT_VERSION})"
            ),
        }
    }

    /// Read a baseline file; Ok(None) when it does not exist.
    pub fn load(path: &Path) -> anyhow::Result<Option<Self>> {
        match std::fs::read(path) {
            Ok(b) => Ok(Some(
                Self::parse(&b).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?,
            )),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Write the baseline as pretty JSON.
    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        let mut s = serde_json::to_string_pretty(self)?;
        s.push('\n');
        std::fs::write(path, s)?;
        Ok(())
    }

    /// True if this baseline has seen rule `id` at its current version; one without rule sets has seen the original rules.
    pub fn knows_rule(&self, id: &str) -> bool {
        match &self.rules {
            Some(m) => m.get(id) == Some(&rule_version(id)),
            None => LEGACY_RULES.contains(&id),
        }
    }

    /// True if the baseline recorded rule `id` at a different version than this build's.
    pub fn rule_changed(&self, id: &str) -> bool {
        self.rules
            .as_ref()
            .and_then(|m| m.get(id))
            .is_some_and(|v| *v != rule_version(id))
    }

    /// Classify findings against this baseline, matching fingerprints as a multiset.
    pub fn compare(&self, findings: &[Finding]) -> Comparison {
        self.compare_with(findings, &Carry::default())
    }

    /// Like `compare`, then match leftovers of the same rule by symbol in a renamed file, then by content key.
    pub fn compare_with(&self, findings: &[Finding], carry: &Carry) -> Comparison {
        let mut left: HashMap<&str, Vec<usize>> = HashMap::new();
        for (i, e) in self.entries.iter().enumerate() {
            left.entry(e.fingerprint.as_str()).or_default().push(i);
        }
        for v in left.values_mut() {
            v.sort_by_key(|&i| self.entries[i].severity);
        }
        let mut taken = vec![false; self.entries.len()];
        let mut matched: Vec<Option<(usize, How)>> = vec![None; findings.len()];
        let mut leftover = Vec::new();
        for (i, f) in findings.iter().enumerate() {
            match left.get_mut(f.fingerprint.as_str()).and_then(Vec::pop) {
                Some(ei) => {
                    taken[ei] = true;
                    if self.entries[ei].severity >= f.severity {
                        matched[i] = Some((ei, How::Exact));
                    }
                }
                None => leftover.push(i),
            }
        }
        if !carry.is_empty() && !leftover.is_empty() && taken.contains(&false) {
            self.carry(findings, carry, &leftover, &mut taken, &mut matched);
        }
        let mut cmp = Comparison::default();
        for (f, m) in findings.iter().zip(&matched) {
            match m {
                Some((ei, how)) => {
                    cmp.unchanged.push(f.clone());
                    cmp.states.push(BaselineState::Unchanged);
                    let e = &self.entries[*ei];
                    cmp.matched.push(Some(Matched {
                        how: *how,
                        value: e.value,
                        old: (*how != How::Exact).then(|| e.clone()),
                    }));
                }
                None => {
                    cmp.new.push(f.clone());
                    cmp.states.push(BaselineState::New);
                    cmp.matched.push(None);
                }
            }
        }
        cmp.absent = self
            .entries
            .iter()
            .zip(&taken)
            .filter(|(_, t)| !**t)
            .map(|(e, _)| e.clone())
            .collect();
        cmp.absent.sort_by(entry_order);
        cmp
    }

    fn carry(
        &self,
        findings: &[Finding],
        carry: &Carry,
        leftover: &[usize],
        taken: &mut [bool],
        matched: &mut [Option<(usize, How)>],
    ) {
        let mut by_rule: HashMap<&str, Vec<usize>> = HashMap::new();
        for (i, e) in self.entries.iter().enumerate() {
            if !taken[i] {
                by_rule.entry(e.rule.as_str()).or_default().push(i);
            }
        }
        let renamed = |p: &str| carry.renames.get(p).map_or(p, String::as_str).to_string();
        let peer_ok = |e: &Entry, f: &Finding| match f.related.first() {
            None => true,
            Some(r) => e.peer.as_deref().is_some_and(|p| renamed(p) == r.path),
        };
        for &i in leftover {
            let f = &findings[i];
            let Some(cands) = by_rule.get(f.rule.as_str()) else {
                continue;
            };
            let sig = carry.sigs.get(i).and_then(Option::as_ref);
            let free = |ei: &&usize| !taken[**ei] && self.entries[**ei].severity >= f.severity;
            let by_rename = cands.iter().filter(free).find(|&&ei| {
                let e = &self.entries[ei];
                carry.renames.get(&e.path) == Some(&f.path) && e.symbol == f.symbol && peer_ok(e, f)
            });
            let by_sig = || {
                let same = |ei: &&usize, same_symbol: bool| {
                    let e = &self.entries[**ei];
                    sig.is_some() && e.sig.as_ref() == sig && (!same_symbol || e.symbol == f.symbol)
                };
                cands
                    .iter()
                    .filter(free)
                    .find(|ei| same(ei, true))
                    .or_else(|| cands.iter().filter(free).find(|ei| same(ei, false)))
            };
            let hit = by_rename
                .map(|&ei| (ei, How::Renamed))
                .or_else(|| by_sig().map(|&ei| (ei, How::Moved)));
            if let Some((ei, how)) = hit {
                taken[ei] = true;
                matched[i] = Some((ei, how));
            }
        }
    }

    /// Drop absent entries without adding new ones, carry renames and tighten improved values; true if anything changed.
    pub fn ratchet(&mut self, cmp: &Comparison) -> bool {
        let mut drop: HashMap<&str, usize> = HashMap::new();
        for e in &cmp.absent {
            *drop.entry(e.fingerprint.as_str()).or_default() += 1;
        }
        let before = self.entries.len();
        self.entries
            .retain(|e| match drop.get_mut(e.fingerprint.as_str()) {
                Some(n) if *n > 0 => {
                    *n -= 1;
                    false
                }
                _ => true,
            });
        let mut changed = self.entries.len() != before;
        let pairs = || cmp.unchanged.iter().zip(cmp.matched.iter().flatten());
        let improved = |f: &Finding, m: &Matched| m.value.is_some_and(|v| f.value < v);
        if !pairs().any(|(f, m)| m.old.is_some() || improved(f, m)) {
            return changed;
        }
        let mut at: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, e) in self.entries.iter().enumerate() {
            at.entry(e.fingerprint.clone()).or_default().push(i);
        }
        let mut moved = false;
        for (f, m) in pairs().filter(|(f, m)| m.old.is_some() || improved(f, m)) {
            let fp = m.old.as_ref().map_or(&f.fingerprint, |o| &o.fingerprint);
            let slots = at.get(fp).map_or(&[][..], Vec::as_slice);
            let hit = slots.iter().find(|&&i| match &m.old {
                Some(o) => self.entries[i] == *o,
                None => self.entries[i].value.is_some_and(|v| f.value < v),
            });
            let Some(&i) = hit else {
                continue;
            };
            let e = &mut self.entries[i];
            if m.old.is_some() {
                let mut next = Entry::from(f);
                next.severity = e.severity;
                next.value = e.value;
                next.sig = e.sig.take();
                *e = next;
                moved = true;
            }
            if e.value.is_some_and(|v| f.value < v) {
                e.value = Some(f.value);
                changed = true;
            }
        }
        if moved {
            self.entries.sort_by(entry_order);
        }
        changed || moved
    }

    /// Diff mode: keep entries in changed `paths` or matching a current finding.
    pub fn restrict(&mut self, paths: &HashSet<String>, findings: &[Finding]) {
        let fps: HashSet<&str> = findings.iter().map(|f| f.fingerprint.as_str()).collect();
        self.entries
            .retain(|e| paths.contains(&e.path) || fps.contains(e.fingerprint.as_str()));
    }
}

/// Files changed between `base` and HEAD plus uncommitted changes, relative to `root`.
pub fn changed_files(root: &Path, base: &str) -> anyhow::Result<HashSet<String>> {
    let range = format!("{base}...HEAD");
    let diff = ["diff", "-z", "--name-only", "--relative", "--no-renames"];
    let mut set = HashSet::new();
    for args in [
        [&diff[..], &[&range]].concat(),
        [&diff[..], &["HEAD"]].concat(),
        vec!["ls-files", "-z", "--others", "--exclude-standard"],
    ] {
        set.extend(nul_names(&git_stdout(root, &args)?));
    }
    Ok(set)
}

/// Keep only findings touching changed files, including related locations.
pub fn restrict_findings(findings: &mut Vec<Finding>, changed: &HashSet<String>) {
    findings.retain(|f| {
        changed.contains(&f.path) || f.related.iter().any(|r| changed.contains(&r.path))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::rules::tests::{git, span};

    fn finding(fp: &str, severity: Severity, path: &str) -> Finding {
        Finding {
            severity,
            fingerprint: fp.into(),
            ..crate::rules::tests::finding("complexity/ccn", path, Some("f"), 1, 1.0)
        }
    }

    #[test]
    fn compare_new_unchanged_absent() {
        let base = Baseline::from_findings(&[
            finding("a", Severity::Error, "x"),
            finding("b", Severity::Warning, "x"),
        ]);
        let cur = [
            finding("a", Severity::Error, "x"),
            finding("c", Severity::Error, "y"),
        ];
        let cmp = base.compare(&cur);
        assert_eq!(cmp.unchanged.len(), 1);
        assert_eq!(cmp.new[0].fingerprint, "c");
        assert_eq!(cmp.absent[0].fingerprint, "b");
        assert_eq!(cmp.states, [BaselineState::Unchanged, BaselineState::New]);
    }

    #[test]
    fn multiset_duplicates() {
        let base = Baseline::from_findings(&[finding("a", Severity::Error, "x")]);
        let cmp = base.compare(&[
            finding("a", Severity::Error, "x"),
            finding("a", Severity::Error, "x"),
        ]);
        assert_eq!(cmp.unchanged.len(), 1);
        assert_eq!(cmp.new.len(), 1);
        let base2 = Baseline::from_findings(&[
            finding("a", Severity::Error, "x"),
            finding("a", Severity::Error, "x"),
        ]);
        let cmp2 = base2.compare(&[finding("a", Severity::Error, "x")]);
        assert_eq!(cmp2.absent.len(), 1);
    }

    #[test]
    fn duplicate_fingerprint_states_per_index() {
        let base = Baseline::from_findings(&[finding("a", Severity::Error, "x")]);
        let cmp = base.compare(&[
            finding("a", Severity::Error, "x"),
            finding("a", Severity::Error, "x"),
        ]);
        assert_eq!(cmp.states, [BaselineState::Unchanged, BaselineState::New]);
        assert_eq!(cmp.states.len(), cmp.new.len() + cmp.unchanged.len());
    }

    #[test]
    fn severity_escalation_is_new() {
        let base = Baseline::from_findings(&[finding("a", Severity::Warning, "x")]);
        let cmp = base.compare(&[finding("a", Severity::Error, "x")]);
        assert_eq!(cmp.new.len(), 1);
        assert!(cmp.absent.is_empty());
        let cmp = base.compare(&[finding("a", Severity::Note, "x")]);
        assert_eq!(cmp.unchanged.len(), 1);
    }

    #[test]
    fn legacy_entry_without_severity_loads() {
        let b: Baseline = serde_json::from_str(
            r#"{"version":1,"tool_version":"0","entries":[{"fingerprint":"a","rule":"r","path":"x"}]}"#,
        )
        .unwrap();
        assert_eq!(b.entries[0].severity, Severity::Error);
        assert!(
            b.compare(&[finding("a", Severity::Error, "x")])
                .new
                .is_empty()
        );
    }

    #[test]
    fn keep_absent_blocks_ratchet() {
        let mut base = Baseline::from_findings(&[finding("a", Severity::Error, "big.py")]);
        let mut cmp = base.compare(&[]);
        cmp.keep_absent(|e| e.path == "big.py");
        assert!(cmp.absent.is_empty());
        assert!(!base.ratchet(&cmp));
    }

    #[test]
    fn changed_files_non_ascii() {
        let dir = std::env::temp_dir().join(format!("trackit-nz-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q"]);
        std::fs::write(dir.join("a.py"), "x = 1\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-qm", "a"]);
        std::fs::write(dir.join("caf\u{e9}.py"), "y = 1\n").unwrap();
        std::fs::write(dir.join("\u{fc}ber.py"), "z = 1\n").unwrap();
        git(&dir, &["add", "\u{fc}ber.py"]);
        git(&dir, &["commit", "-qm", "b"]);
        let set = changed_files(&dir, "HEAD~1").unwrap();
        assert!(set.contains("caf\u{e9}.py"), "{set:?}");
        assert!(set.contains("\u{fc}ber.py"), "{set:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ratchet_only_removes() {
        let mut base = Baseline::from_findings(&[
            finding("a", Severity::Error, "x"),
            finding("b", Severity::Warning, "x"),
        ]);
        let cmp = base.compare(&[
            finding("a", Severity::Error, "x"),
            finding("c", Severity::Error, "y"),
        ]);
        assert!(base.ratchet(&cmp));
        let fps: Vec<_> = base
            .entries
            .iter()
            .map(|e| e.fingerprint.as_str())
            .collect();
        assert_eq!(fps, ["a"]);
        let cmp = base.compare(&[finding("a", Severity::Error, "x")]);
        assert!(!base.ratchet(&cmp));
    }

    #[test]
    fn save_load_roundtrip() {
        let dir = std::env::temp_dir().join(format!("trackit-bl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(DEFAULT_FILE);
        assert!(Baseline::load(&p).unwrap().is_none());
        let b = Baseline::from_findings(&[finding("a", Severity::Error, "x")]);
        b.save(&p).unwrap();
        assert_eq!(Baseline::load(&p).unwrap().unwrap(), b);
        std::fs::remove_file(&p).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }

    fn val(fp: &str, path: &str, sym: &str, v: f64) -> Finding {
        let mut f = finding(fp, Severity::Warning, path);
        f.symbol = Some(sym.into());
        f.value = v;
        f
    }

    #[test]
    fn values_stored_and_delta() {
        let base = Baseline::from_findings(&[val("a", "x", "f", 16.0)]);
        assert_eq!(base.entries[0].value, Some(16.0));
        let cur = [val("a", "x", "f", 17.0)];
        let cmp = base.compare(&cur);
        assert_eq!(cmp.unchanged.len(), 1);
        assert!(cmp.absent.is_empty());
        assert_eq!(cmp.delta(0, &cur), Some((16.0, 17.0)));
    }

    #[test]
    fn carry_by_rename_and_content() {
        let mut base = Baseline::from_findings(&[
            val("a", "old.py", "f", 20.0),
            val("b", "x.py", "g", 20.0),
            val("c", "y.py", "h", 20.0),
        ]);
        base.entries[1].sig = Some("k1".into());
        base.entries[2].sig = Some("k2".into());
        let cur = [
            val("a2", "new.py", "f", 20.0),
            val("b2", "z.py", "g", 21.0),
            val("c2", "y.py", "h", 20.0),
        ];
        let plain = base.compare(&cur);
        assert_eq!((plain.new.len(), plain.absent.len()), (3, 3));
        let carry = Carry {
            renames: [("old.py".to_string(), "new.py".to_string())].into(),
            sigs: vec![None, Some("k1".into()), Some("other".into())],
        };
        let cmp = base.compare_with(&cur, &carry);
        assert_eq!(cmp.new.len(), 1);
        assert_eq!(cmp.new[0].fingerprint, "c2");
        assert_eq!(cmp.absent.len(), 1);
        assert_eq!(cmp.absent[0].fingerprint, "c");
        assert_eq!(cmp.matched[0].as_ref().unwrap().how, How::Renamed);
        assert_eq!(cmp.matched[1].as_ref().unwrap().how, How::Moved);
        assert_eq!(cmp.delta(1, &cur), Some((20.0, 21.0)));
        assert!(base.ratchet(&cmp));
        let fps: Vec<_> = base
            .entries
            .iter()
            .map(|e| e.fingerprint.as_str())
            .collect();
        assert_eq!(fps, ["a2", "b2"]);
        assert_eq!(
            base.entries[1].value,
            Some(20.0),
            "ratchet never accepts worse"
        );
        assert_eq!(base.entries[1].sig.as_deref(), Some("k1"));
        assert!(base.compare(&cur[..2]).new.is_empty());
    }

    #[test]
    fn rename_needs_same_symbol_and_clone_peer() {
        let base = Baseline::from_findings(&[val("a", "old.py", "f", 20.0)]);
        let carry = Carry {
            renames: [("old.py".to_string(), "new.py".to_string())].into(),
            sigs: vec![],
        };
        let cmp = base.compare_with(&[val("a2", "new.py", "other", 20.0)], &carry);
        assert_eq!(cmp.new.len(), 1);
        let mut clone = finding("k", Severity::Warning, "old.py");
        clone.rule = "duplication/clone".into();
        clone.related = vec![span("peer.py", 1, 9)];
        let base = Baseline::from_findings(&[clone.clone()]);
        assert_eq!(base.entries[0].peer.as_deref(), Some("peer.py"));
        clone.fingerprint = "k2".into();
        clone.path = "new.py".into();
        assert!(base.compare_with(&[clone.clone()], &carry).new.is_empty());
        clone.related[0].path = "elsewhere.py".into();
        assert_eq!(base.compare_with(&[clone], &carry).new.len(), 1);
    }

    #[test]
    fn ratchet_tightens_improved_values() {
        let mut base = Baseline::from_findings(&[val("a", "x", "f", 20.0)]);
        let cmp = base.compare(&[val("a", "x", "f", 18.0)]);
        assert!(base.ratchet(&cmp));
        assert_eq!(base.entries[0].value, Some(18.0));
        let cmp = base.compare(&[val("a", "x", "f", 19.0)]);
        assert!(!base.ratchet(&cmp));
        assert_eq!(base.entries[0].value, Some(18.0));
    }

    #[test]
    fn rule_sets_and_fingerprint_versions() {
        let legacy = Baseline::parse(
            br#"{"version":1,"tool_version":"0","entries":[{"fingerprint":"a","rule":"r","path":"x"}]}"#,
        )
        .unwrap();
        assert_eq!(legacy.fingerprint_version, FINGERPRINT_VERSION);
        assert_eq!(legacy.entries[0].value, None);
        assert!(legacy.knows_rule("complexity/ccn"));
        assert!(!legacy.knows_rule("smell/bumpy-road"));
        let mut b = Baseline::from_findings(&[]);
        b.rules = Some(
            [
                ("complexity/ccn".to_string(), 1),
                ("size/params".to_string(), 7),
            ]
            .into(),
        );
        assert!(b.knows_rule("complexity/ccn"));
        assert!(!b.knows_rule("size/nesting"));
        assert!(!b.knows_rule("size/params"));
        assert!(b.rule_changed("size/params"));
        assert!(!b.rule_changed("size/nesting"));
        let newer = br#"{"version":9,"tool_version":"9","fingerprint_version":2,"entries":[]}"#;
        assert!(Baseline::parse(newer).is_err());
        let s =
            serde_json::to_string(&Baseline::from_findings(&[val("a", "x", "f", 3.0)])).unwrap();
        assert!(
            s.contains(r#""fingerprint_version":1"#) && s.contains(r#""value":3.0"#),
            "{s}"
        );
    }

    #[test]
    fn restrict_to_changed() {
        let mut f = vec![
            finding("a", Severity::Error, "x.py"),
            finding("b", Severity::Error, "y.py"),
        ];
        let mut clone = finding("c", Severity::Warning, "z.py");
        clone.rule = "duplication/clone".into();
        clone.related = vec![span("x.py", 3, 11)];
        f.push(clone);
        let changed: HashSet<String> = ["x.py".to_string()].into();
        restrict_findings(&mut f, &changed);
        let fps: Vec<_> = f.iter().map(|x| x.fingerprint.as_str()).collect();
        assert_eq!(fps, ["a", "c"]);
        let mut base = Baseline::from_findings(&[
            finding("a", Severity::Error, "x.py"),
            finding("b", Severity::Error, "y.py"),
            finding("c", Severity::Warning, "z.py"),
        ]);
        base.restrict(&changed, &f);
        let cmp = base.compare(&f);
        assert!(cmp.new.is_empty() && cmp.absent.is_empty());
    }
}
