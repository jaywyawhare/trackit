use gix::hash::ObjectId;
use std::collections::HashMap;

pub const UNTRACKED: u8 = 0;
pub const AI: u8 = 1;
pub const HUMAN: u8 = 2;

const AGENT_NAMES: &[&str] = &[
    "claude",
    "claude code",
    "copilot",
    "github copilot",
    "copilot swe agent",
    "cursor",
    "cursor agent",
    "codex",
    "openai codex",
    "chatgpt",
    "devin",
    "devin ai",
    "aider",
    "gemini",
    "gemini code assist",
    "jules",
    "google jules",
    "windsurf",
    "codeium",
    "openhands",
    "sweep",
    "sweep ai",
    "amazon q",
    "amazon q developer",
    "codewhisperer",
    "cline",
    "roo code",
    "kiro",
    "factory droid",
    "amp",
];

const AGENT_PREFIXES: &[&str] = &[
    "claude opus",
    "claude sonnet",
    "claude haiku",
    "claude code",
    "aider (",
    "gpt-",
    "github copilot",
];

const AGENT_EMAILS: &[&str] = &[
    "noreply@anthropic.com",
    "claude@anthropic.com",
    "+copilot@users.noreply.github.com",
    "copilot@github.com",
    "cursoragent@cursor.com",
    "agent@cursor.com",
    "codex@openai.com",
    "noreply@openai.com",
    "devin-ai-integration",
    "devin@cognition",
    "aider@aider.chat",
    "noreply@aider.chat",
    "google-labs-jules",
    "jules@google.com",
    "gemini-code-assist",
    "openhands@all-hands.dev",
    "sweep-ai",
    "amazon-q-developer",
    "noreply@windsurf.com",
    "noreply@codeium.com",
    "factory-droid",
    "amp@ampcode.com",
];

const AGENT_BOTS: &[&str] = &[
    "copilot",
    "copilot-swe-agent",
    "devin-ai-integration",
    "claude",
    "cursor",
    "codex",
    "chatgpt-codex-connector",
    "google-labs-jules",
    "gemini-code-assist",
    "sweep-ai",
    "openhands-agent",
    "amazon-q-developer",
    "factory-droid",
];

/// Trimmed, lowercased text of an identity field.
fn folded(s: &[u8]) -> String {
    String::from_utf8_lossy(s).trim().to_lowercase()
}

/// True if the folded `email` is one only agents use.
fn agent_email(email: &str) -> bool {
    AGENT_EMAILS.iter().any(|e| email.contains(e))
}

/// True if `name` is `<agent login>[bot]`.
fn agent_bot(name: &str) -> bool {
    name.strip_suffix("[bot]")
        .is_some_and(|l| AGENT_BOTS.contains(&l))
}

/// True if this identity (a trailer value or a commit author) belongs to a coding agent.
pub fn agent_identity(name: &[u8], email: &[u8]) -> bool {
    let name = folded(name);
    if agent_email(&folded(email)) {
        return true;
    }
    if name.ends_with("[bot]") {
        return agent_bot(&name);
    }
    AGENT_NAMES.contains(&name.as_str()) || AGENT_PREFIXES.iter().any(|p| name.starts_with(p))
}

/// True if the author is an agent bot login or agent-only email, so a person named Claude is not flagged.
pub fn agent_author(name: &[u8], email: &[u8]) -> bool {
    let (n, e) = (folded(name), folded(email));
    agent_email(&e)
        || agent_bot(&n)
        || e.split('@')
            .next()
            .is_some_and(|local| local.rsplit('+').next().is_some_and(agent_bot))
        || n == "copilot" && e.ends_with("users.noreply.github.com")
}

/// True if a commit message has an agent attribution trailer or the "Generated with Claude Code" footer.
pub fn agent_trailer(msg: &[u8]) -> bool {
    for line in msg.split(|&b| b == b'\n') {
        let line = line.trim_ascii();
        let lower = line.to_ascii_lowercase();
        let has = |n: &[u8]| lower.windows(n.len()).any(|w| w == n);
        if has(b"generated with [claude code") || has(b"generated with claude code") {
            return true;
        }
        let Some(colon) = lower.iter().position(|&b| b == b':') else {
            continue;
        };
        let key = &lower[..colon];
        if !matches!(
            key,
            b"co-authored-by"
                | b"assisted-by"
                | b"generated-by"
                | b"ai-assisted-by"
                | b"co-developed-by"
        ) {
            continue;
        }
        let value = line[colon + 1..].trim_ascii();
        let (name, email) = match value.iter().position(|&b| b == b'<') {
            Some(lt) => {
                let rest = &value[lt + 1..];
                let gt = rest.iter().position(|&b| b == b'>').unwrap_or(rest.len());
                (value[..lt].trim_ascii(), &rest[..gt])
            }
            None => (value, &b""[..]),
        };
        if agent_identity(name, email) {
            return true;
        }
    }
    false
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Note {
    pub files: HashMap<Vec<u8>, Vec<(u32, u32, u8)>>,
}

impl Note {
    /// Class of 1-based `line` of `path` at the noted commit; untracked when no range covers it.
    pub fn class(&self, path: &[u8], line: u32) -> u8 {
        let Some(r) = self.files.get(path) else {
            return UNTRACKED;
        };
        let i = r.partition_point(|x| x.1 < line);
        match r.get(i) {
            Some(&(a, _, c)) if a <= line => c,
            _ => UNTRACKED,
        }
    }
}

/// Unquote a C-style quoted path as git writes it.
fn unquote(s: &[u8]) -> Vec<u8> {
    let Some(inner) = s.strip_prefix(b"\"").and_then(|s| s.strip_suffix(b"\"")) else {
        return s.to_vec();
    };
    let mut out = Vec::with_capacity(inner.len());
    let mut i = 0;
    while i < inner.len() {
        let b = inner[i];
        i += 1;
        if b != b'\\' || i >= inner.len() {
            out.push(b);
            continue;
        }
        let e = inner[i];
        i += 1;
        match e {
            b'n' => out.push(b'\n'),
            b't' => out.push(b'\t'),
            b'r' => out.push(b'\r'),
            b'0'..=b'7' => {
                let mut v = u32::from(e - b'0');
                for _ in 0..2 {
                    if let Some(d) = inner.get(i).filter(|d| (b'0'..=b'7').contains(d)) {
                        v = v * 8 + u32::from(d - b'0');
                        i += 1;
                    }
                }
                out.push(v as u8);
            }
            other => out.push(other),
        }
    }
    out
}

/// Parse a v3 authorship note (`s_` and bare hex keys are AI, `h_` human); None if it is not a v3 note.
pub fn parse_note(text: &[u8]) -> Option<Note> {
    let text = String::from_utf8_lossy(text);
    let (head, json) = match text.find("\n---\n") {
        Some(i) => (&text[..i], &text[i + 5..]),
        None => text.strip_prefix("---\n").map(|j| ("", j))?,
    };
    let meta: serde_json::Value = serde_json::from_str(json.trim()).ok()?;
    let version = meta.get("schema_version")?.as_str()?;
    if !version.starts_with("authorship/3.") {
        return None;
    }
    let class_of = |key: &str| -> Option<u8> {
        if key.starts_with("h_") {
            Some(HUMAN)
        } else if key.starts_with("s_") || key.bytes().all(|b| b.is_ascii_hexdigit()) {
            Some(AI)
        } else {
            None
        }
    };
    let mut note = Note::default();
    let mut path: Option<Vec<u8>> = None;
    for line in head.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if !line.starts_with(' ') {
            path = Some(unquote(line.trim_end().as_bytes()));
            continue;
        }
        let Some(p) = &path else {
            continue;
        };
        let mut parts = line.split_whitespace();
        let (Some(key), Some(ranges)) = (parts.next(), parts.next()) else {
            continue;
        };
        let Some(c) = class_of(key) else {
            continue;
        };
        let list = note.files.entry(p.clone()).or_default();
        for r in ranges.split(',') {
            let (a, b) = r.split_once('-').unwrap_or((r, r));
            if let (Ok(a), Ok(b)) = (a.parse::<u32>(), b.parse::<u32>())
                && a >= 1
                && a <= b
            {
                list.push((a, b, c));
            }
        }
    }
    for r in note.files.values_mut() {
        r.sort_unstable();
    }
    Some(note)
}

#[derive(Default)]
pub struct Notes {
    pub tip: Option<ObjectId>,
    pub by_commit: HashMap<ObjectId, Note>,
}

/// Read every note under `refs/notes/ai`; empty when the ref is absent.
pub fn read_notes(repo: &gix::Repository) -> Notes {
    let mut out = Notes::default();
    let Ok(id) = repo.rev_parse_single("refs/notes/ai") else {
        return out;
    };
    let Some(tree) = id
        .object()
        .ok()
        .and_then(|o| o.peel_to_commit().ok())
        .and_then(|c| c.tree().ok())
    else {
        return out;
    };
    out.tip = Some(id.detach());
    let mut rec = gix::traverse::tree::Recorder::default();
    if tree.traverse().breadthfirst(&mut rec).is_err() {
        return out;
    }
    for e in rec.records {
        if !e.mode.is_blob() {
            continue;
        }
        let hex: Vec<u8> = e.filepath.iter().copied().filter(|&b| b != b'/').collect();
        let Ok(commit) = ObjectId::from_hex(&hex) else {
            continue;
        };
        let Ok(blob) = repo.find_object(e.oid) else {
            continue;
        };
        if let Some(n) = parse_note(&blob.data) {
            out.by_commit.insert(commit, n);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSIONS: &str = include_str!("testdata/gitai_sessions.txt");
    const LEGACY: &str = include_str!("testdata/gitai_legacy.txt");
    const MIXED: &str = include_str!("testdata/gitai_mixed.txt");

    /// Classes of lines 1..=60 of `path`, run-length encoded as (first, last, class).
    fn runs(n: &Note, path: &str) -> Vec<(u32, u32, u8)> {
        let mut out: Vec<(u32, u32, u8)> = Vec::new();
        for l in 1..=60 {
            let c = n.class(path.as_bytes(), l);
            match out.last_mut() {
                Some(r) if r.2 == c => r.1 = l,
                _ => out.push((l, l, c)),
            }
        }
        out
    }

    #[test]
    fn parses_spec_examples() {
        let (u, a, h) = (UNTRACKED, AI, HUMAN);
        let n = parse_note(SESSIONS.as_bytes()).unwrap();
        assert_eq!(
            runs(&n, "src/main.rs"),
            [
                (1, 10, a),
                (11, 14, u),
                (15, 20, a),
                (21, 24, u),
                (25, 25, a),
                (26, 29, u),
                (30, 35, a),
                (36, 41, u),
                (42, 50, h),
                (51, 60, u)
            ]
        );
        assert_eq!(runs(&n, "src/lib.rs"), [(1, 50, a), (51, 60, u)]);
        let n = parse_note(LEGACY.as_bytes()).unwrap();
        assert_eq!(
            runs(&n, "src/main.rs"),
            [
                (1, 10, a),
                (11, 14, u),
                (15, 20, a),
                (21, 24, u),
                (25, 25, a),
                (26, 29, u),
                (30, 35, a),
                (36, 60, u)
            ]
        );
        assert_eq!(runs(&n, "src/lib.rs"), [(1, 50, a), (51, 60, u)]);
        let n = parse_note(MIXED.as_bytes()).unwrap();
        assert_eq!(
            runs(&n, "src/main.rs"),
            [(1, 10, a), (11, 14, u), (15, 20, h), (21, 60, u)]
        );
        assert_eq!(runs(&n, "src/lib.rs"), [(1, 50, a), (51, 60, u)]);
        assert_eq!(runs(&n, "README.md"), [(1, 60, u)]);
        let quoted = SESSIONS.replace("src/lib.rs", "\"src/my file.rs\"");
        let n = parse_note(quoted.as_bytes()).unwrap();
        assert_eq!(runs(&n, "src/my file.rs"), [(1, 50, a), (51, 60, u)]);
    }

    #[test]
    fn parses_legacy_and_rejects_other_versions() {
        let v2 = LEGACY.replace("authorship/3.0.0", "authorship/2.0.0");
        assert!(parse_note(v2.as_bytes()).is_none());
        assert!(parse_note(b"not a note").is_none());
        assert_eq!(unquote(br#""a\tb\303\251""#), b"a\tb\xc3\xa9".to_vec());
    }

    #[test]
    fn trailers_and_authors() {
        let yes: &[&[u8]] = &[
            b"feat: x\n\nCo-Authored-By: Claude <noreply@anthropic.com>",
            b"x\n\nCo-authored-by: Claude Opus 4.5 <noreply@anthropic.com>",
            b"x\n\nco-authored-by: Copilot <175728472+Copilot@users.noreply.github.com>",
            b"x\n\nCo-authored-by: Cursor Agent <cursoragent@cursor.com>",
            b"x\n\nCo-authored-by: aider (gpt-4o) <noreply@aider.chat>",
            b"x\n\n\xf0\x9f\xa4\x96 Generated with [Claude Code](https://claude.com/claude-code)",
            b"x\n\nAssisted-by: Codex",
        ];
        for m in yes {
            assert!(agent_trailer(m), "{}", String::from_utf8_lossy(m));
        }
        let no: &[&[u8]] = &[
            b"fix claude integration",
            b"x\n\nCo-authored-by: Jane <jane@openai.com>",
            b"x\n\nCo-authored-by: Claude Dupont <claude@example.fr>",
            b"x\n\nSigned-off-by: Copilot Fan <fan@x.com>",
        ];
        for m in no {
            assert!(!agent_trailer(m), "{}", String::from_utf8_lossy(m));
        }
        assert!(agent_author(
            b"Copilot",
            b"198982749+Copilot@users.noreply.github.com"
        ));
        assert!(agent_author(
            b"devin-ai-integration[bot]",
            b"158243242+devin-ai-integration[bot]@users.noreply.github.com"
        ));
        assert!(!agent_author(
            b"dependabot[bot]",
            b"49699333+dependabot[bot]@users.noreply.github.com"
        ));
        assert!(!agent_author(b"Claude", b"claude@example.fr"));
    }
}
