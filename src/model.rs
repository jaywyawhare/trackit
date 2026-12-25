use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    Python,
    TypeScript,
    Tsx,
    JavaScript,
    Rust,
    Go,
    Java,
    Kotlin,
    Scala,
    C,
    Cpp,
    CSharp,
    ObjC,
    Ruby,
    Php,
    Lua,
    Bash,
    Swift,
    Dart,
    Zig,
    Elixir,
    Erlang,
    Haskell,
    OCaml,
    R,
    Julia,
    Groovy,
    Solidity,
    PowerShell,
    Hcl,
    Nix,
    Elm,
    FSharp,
}

impl Lang {
    pub const COUNT: usize = Lang::FSharp as usize + 1;
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LineCounts {
    pub code: u32,
    pub comment: u32,
    pub blank: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FunctionMetrics {
    pub name: String,
    pub start_line: u32,
    pub end_line: u32,
    pub nloc: u32,
    pub ccn: u32,
    pub cognitive: u32,
    pub params: u32,
    pub max_nesting: u32,
    #[serde(default)]
    pub bumps: u32,
    #[serde(default)]
    pub cond_ops: u32,
    #[serde(default)]
    pub distinct_names: u32,
    #[serde(default)]
    pub sleeps: u32,
    #[serde(default)]
    pub clock_reads: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileMetrics {
    pub path: String,
    pub lang: Lang,
    pub content_hash: u64,
    pub lines: LineCounts,
    pub functions: Vec<FunctionMetrics>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub tokens: Vec<(u32, u32)>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub imports: Vec<Import>,
}

impl FileMetrics {
    /// The function a finding names, matched by symbol and start line.
    pub(crate) fn function_of(&self, f: &Finding) -> Option<&FunctionMetrics> {
        let name = f.symbol.as_deref()?;
        self.functions
            .iter()
            .find(|x| x.start_line == f.line && x.name == name)
    }
}

/// Files indexed by their path.
pub(crate) fn by_path(files: &[FileMetrics]) -> HashMap<&str, &FileMetrics> {
    files.iter().map(|f| (f.path.as_str(), f)).collect()
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Import {
    pub spec: String,
    pub names: String,
    pub line: u32,
    pub flags: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloneSpan {
    pub path: String,
    pub start_line: u32,
    pub end_line: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClonePair {
    pub a: CloneSpan,
    pub b: CloneSpan,
    pub tokens: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DupReport {
    pub duplicated_lines: u64,
    pub total_lines: u64,
    pub percent: f64,
    pub pairs: Vec<ClonePair>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FileHistory {
    pub path: String,
    pub commits: u32,
    pub fix_commits: u32,
    pub authors: u32,
    pub lines_added: u64,
    pub lines_removed: u64,
    pub first_seen: i64,
    pub last_seen: i64,
    pub entropy: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Coupling {
    pub a: String,
    pub b: String,
    pub shared: u32,
    pub degree: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HistoryReport {
    pub commits_scanned: u32,
    pub files: Vec<FileHistory>,
    pub coupling: Vec<Coupling>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<LineMetrics>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ownership: Option<Ownership>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hotspot {
    pub path: String,
    pub score: f64,
    pub commits: u32,
    pub complexity: u32,
    pub nloc: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub commit: String,
    pub time: i64,
    pub files: u32,
    pub nloc: u64,
    pub functions: u32,
    pub avg_ccn: f64,
    pub max_ccn: u32,
    pub ccn_over_20: u32,
    pub avg_cognitive: f64,
    pub dup_percent: f64,
    pub cache_hits: u32,
    pub cache_misses: u32,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Note,
    Warning,
    Error,
}

impl Severity {
    /// Lowercase name used in reports.
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Note => "note",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Finding {
    pub rule: String,
    pub severity: Severity,
    pub path: String,
    pub line: u32,
    pub symbol: Option<String>,
    pub message: String,
    pub value: f64,
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related: Vec<CloneSpan>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Report {
    pub tool_version: String,
    pub commit: Option<String>,
    pub files: Vec<FileMetrics>,
    pub dup: Option<DupReport>,
    pub history: Option<HistoryReport>,
    pub hotspots: Vec<Hotspot>,
    pub trend: Vec<Snapshot>,
    pub findings: Vec<Finding>,
    pub timings_ms: Vec<(String, u64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub architecture: Option<crate::arch::ArchSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<crate::health::HealthReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub targets: Option<crate::targets::TargetsReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<crate::coverage::CoverageReport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suppressed: Vec<SuppressedFinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suppressions: Vec<Suppression>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuppressedFinding {
    #[serde(flatten)]
    pub finding: Finding,
    pub suppression: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Suppression {
    pub kind: String,
    pub source: String,
    pub rule: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub expired: bool,
    pub hides: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct LineStats {
    pub added: u64,
    pub removed: u64,
    pub new_work: u64,
    pub rework: u64,
    pub refactor: u64,
    pub rework_rate: f64,
    pub alive: u64,
    pub survivorship: f64,
    pub moved: u64,
    pub copied: u64,
    pub moved_pct: f64,
    pub copied_pct: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct LinePeriod {
    pub period: String,
    pub days: u32,
    pub commits: u32,
    pub all: LineStats,
    pub ai: LineStats,
    pub human: LineStats,
    pub untracked: LineStats,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct LineMetrics {
    pub rework_days: u32,
    pub definitions: Vec<(String, String)>,
    pub periods: Vec<LinePeriod>,
    pub note_commits: u32,
    pub trailer_commits: u32,
    pub tip_lines: u64,
    pub tip_unknown: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct OwnerRow {
    pub path: String,
    pub main_author: String,
    pub added: u64,
    pub total_added: u64,
    pub ownership: f64,
    pub authors: u32,
    pub revisions: u32,
    pub fragmentation: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ModuleOwnership {
    pub module: String,
    pub files: u32,
    pub truck_factor: u32,
    pub knowledge_islands: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub former_share: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knowledge_loss_files: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truck_factor_after: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Ownership {
    pub island_threshold: f64,
    pub definitions: Vec<(String, String)>,
    pub files: Vec<OwnerRow>,
    pub dirs: Vec<OwnerRow>,
    pub knowledge_islands: Vec<String>,
    pub modules: Vec<ModuleOwnership>,
    pub truck_factor: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub former: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub former_share: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knowledge_loss_files: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truck_factor_after: Option<u32>,
}
