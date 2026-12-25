use crate::model::{Import, Lang};
use tree_sitter::{Node, Tree};

pub const TYPE_ONLY: u8 = 1;
pub const DYNAMIC: u8 = 2;
pub const REEXPORT: u8 = 4;
pub const LAZY: u8 = 8;
pub const TYPE_CHECKING: u8 = 16;
pub const RUST_MOD: u8 = 32;
pub const REQUIRE: u8 = 64;

fn ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

/// All imports of a file, in source order.
pub fn imports(lang: Lang, tree: &Tree, src: &[u8]) -> Vec<Import> {
    if let Some(s) = crate::langs::spec(lang) {
        return s.imports.map_or_else(Vec::new, |f| f(tree, src));
    }
    let needles: &[&str] = match lang {
        Lang::Python => &["import"],
        Lang::TypeScript | Lang::Tsx | Lang::JavaScript => &["import", "export", "require"],
        Lang::Rust => &["use", "mod", "extern"],
        _ => &[],
    };
    let mut cand = Vec::new();
    for (tag, needle) in needles.iter().enumerate() {
        for p in memchr::memmem::find_iter(src, needle.as_bytes()) {
            let bounded = (p == 0 || !ident_byte(src[p - 1]))
                && !src.get(p + needle.len()).is_some_and(|&b| ident_byte(b));
            if bounded {
                cand.push((p, tag));
            }
        }
    }
    if cand.is_empty() {
        return Vec::new();
    }
    cand.sort_unstable();
    let root = tree.root_node();
    let mut x = Ex {
        src,
        out: Vec::new(),
    };
    for (pos, tag) in cand {
        let len = needles[tag].len();
        let Some(leaf) = root.descendant_for_byte_range(pos, pos + len - 1) else {
            continue;
        };
        if leaf.start_byte() != pos || leaf.end_byte() != pos + len || leaf.child_count() != 0 {
            continue;
        }
        let Some(mut parent) = leaf.parent() else {
            continue;
        };
        let mut leaf = leaf;
        while parent.start_byte() == pos && parent.end_byte() == pos + len {
            leaf = parent;
            match parent.parent() {
                Some(p) => parent = p,
                None => break,
            }
        }
        match lang {
            Lang::Python => x.python(leaf, parent),
            Lang::Rust => x.rust(leaf, parent, tag),
            _ => x.script(leaf, parent, tag),
        }
    }
    x.out
}

struct Ex<'a> {
    src: &'a [u8],
    out: Vec<Import>,
}

impl Ex<'_> {
    fn text(&self, n: Node) -> &str {
        std::str::from_utf8(&self.src[n.start_byte()..n.end_byte()]).unwrap_or("")
    }

    /// Node text with all whitespace and line continuations removed.
    fn compact(&self, n: Node) -> String {
        self.text(n)
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '\\')
            .collect()
    }

    fn push(&mut self, spec: String, names: Vec<String>, line: usize, flags: u8) {
        if spec.is_empty() {
            return;
        }
        self.out.push(Import {
            spec,
            names: names.join(","),
            line: line as u32 + 1,
            flags,
        });
    }

    fn python(&mut self, leaf: Node, stmt: Node) {
        if leaf.kind() != "import" {
            return;
        }
        let line = stmt.start_position().row;
        let flags = python_flags(self, stmt);
        let mut c = stmt.walk();
        match stmt.kind() {
            "import_statement" => {
                let names: Vec<Node> = stmt.children_by_field_name("name", &mut c).collect();
                for n in names.into_iter().filter_map(unaliased) {
                    let spec = self.compact(n);
                    self.push(spec, Vec::new(), line, flags);
                }
            }
            "import_from_statement" => {
                let Some(m) = stmt.child_by_field_name("module_name") else {
                    return;
                };
                let spec = self.compact(m);
                let mut names: Vec<String> = stmt
                    .children_by_field_name("name", &mut c)
                    .filter_map(unaliased)
                    .map(|n| self.compact(n))
                    .collect();
                if named_child(stmt, "wildcard_import").is_some() {
                    names.push("*".into());
                }
                self.push(spec, names, line, flags);
            }
            _ => {}
        }
    }

    /// String literal contents without quotes, or None for non-literal / interpolated strings.
    fn literal(&self, n: Node) -> Option<String> {
        match n.kind() {
            "string" => {}
            "template_string" if named_child(n, "template_substitution").is_none() => {}
            _ => return None,
        }
        let t = self.text(n);
        (t.len() >= 2).then(|| t[1..t.len() - 1].to_string())
    }

    fn script(&mut self, leaf: Node, parent: Node, tag: usize) {
        let line = parent.start_position().row;
        match (tag, parent.kind()) {
            (0, "import_statement") if leaf.kind() == "import" => {
                let mut flags = 0;
                let src = match parent.child_by_field_name("source") {
                    Some(s) => s,
                    None => {
                        let Some(req) = named_child(parent, "import_require_clause") else {
                            return;
                        };
                        flags |= REQUIRE;
                        match req.child_by_field_name("source") {
                            Some(s) => s,
                            None => return,
                        }
                    }
                };
                if type_keyword(parent) || all_specifiers_typed(parent) {
                    flags |= TYPE_ONLY;
                }
                if let Some(s) = self.literal(src) {
                    self.push(s, Vec::new(), line, flags);
                }
            }
            (0, "call_expression") if leaf.kind() == "import" => {
                if let Some(s) = first_arg(parent).and_then(|a| self.literal(a)) {
                    self.push(s, Vec::new(), line, DYNAMIC);
                }
            }
            (1, "export_statement") if leaf.kind() == "export" => {
                let Some(src) = parent.child_by_field_name("source") else {
                    return;
                };
                let mut flags = REEXPORT;
                if type_keyword(parent) {
                    flags |= TYPE_ONLY;
                }
                if let Some(s) = self.literal(src) {
                    self.push(s, Vec::new(), line, flags);
                }
            }
            (2, "call_expression") if leaf.kind() == "identifier" => {
                if parent.child_by_field_name("function") != Some(leaf) {
                    return;
                }
                if let Some(s) = first_arg(parent).and_then(|a| self.literal(a)) {
                    self.push(s, Vec::new(), line, REQUIRE);
                }
            }
            _ => {}
        }
    }

    fn rust(&mut self, leaf: Node, parent: Node, tag: usize) {
        let line = parent.start_position().row;
        match (tag, parent.kind()) {
            (0, "use_declaration") if leaf.kind() == "use" => {
                let Some(arg) = parent.child_by_field_name("argument") else {
                    return;
                };
                let inline = inline_mods(self, parent);
                let mut paths = Vec::new();
                expand_use(&use_tree_text(self.text(arg)), "", &mut paths);
                for p in paths {
                    self.push(p, inline.clone(), line, 0);
                }
            }
            (1, "mod_item") if leaf.kind() == "mod" => {
                if parent.child_by_field_name("body").is_some() {
                    return;
                }
                let Some(name) = parent.child_by_field_name("name") else {
                    return;
                };
                let inline = inline_mods(self, parent);
                let spec = self.compact(name);
                self.push(spec, inline, line, RUST_MOD);
            }
            (2, "extern_crate_declaration") if leaf.kind() == "extern" => {
                if let Some(name) = parent.child_by_field_name("name") {
                    let spec = self.compact(name);
                    self.push(spec, Vec::new(), line, 0);
                }
            }
            _ => {}
        }
    }
}

/// The imported name of a Python `x as y` clause, or `n` itself.
fn unaliased(n: Node) -> Option<Node> {
    if n.kind() == "aliased_import" {
        n.child_by_field_name("name")
    } else {
        Some(n)
    }
}

/// First named child of `n` of the given kind.
fn named_child<'t>(n: Node<'t>, kind: &str) -> Option<Node<'t>> {
    let mut c = n.walk();
    n.named_children(&mut c).find(|k| k.kind() == kind)
}

fn python_flags(x: &Ex, stmt: Node) -> u8 {
    let mut flags = 0;
    let mut prev = stmt;
    let mut cur = stmt.parent();
    while let Some(n) = cur {
        match n.kind() {
            "function_definition" => flags |= LAZY,
            "if_statement" => {
                let in_body = n.child_by_field_name("consequence") == Some(prev);
                if in_body
                    && n.child_by_field_name("condition")
                        .is_some_and(|c| x.text(c).contains("TYPE_CHECKING"))
                {
                    flags |= TYPE_CHECKING;
                }
            }
            _ => {}
        }
        prev = n;
        cur = n.parent();
    }
    flags
}

fn first_arg(call: Node) -> Option<Node> {
    let args = call.child_by_field_name("arguments")?;
    if args.kind() == "template_string" {
        return None;
    }
    if args.named_child_count() != 1 {
        return None;
    }
    args.named_child(0)
}

/// `import type ...` / `export type ... from`: a `type` keyword directly under the statement.
fn type_keyword(stmt: Node) -> bool {
    let mut c = stmt.walk();
    stmt.children(&mut c)
        .any(|k| !k.is_named() && k.kind() == "type")
}

/// `import { type A, type B } from` with no default or namespace import.
fn all_specifiers_typed(stmt: Node) -> bool {
    let Some(clause) = named_child(stmt, "import_clause") else {
        return false;
    };
    let mut c = clause.walk();
    let kids: Vec<Node> = clause.named_children(&mut c).collect();
    if kids.len() != 1 || kids[0].kind() != "named_imports" {
        return false;
    }
    let mut c2 = kids[0].walk();
    let specs: Vec<Node> = kids[0]
        .named_children(&mut c2)
        .filter(|k| k.kind() == "import_specifier")
        .collect();
    !specs.is_empty() && specs.into_iter().all(type_keyword)
}

/// Names of the inline `mod name { ... }` blocks enclosing `n`, outermost first.
fn inline_mods(x: &Ex, n: Node) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = n.parent();
    while let Some(p) = cur {
        if p.kind() == "mod_item"
            && let Some(name) = p.child_by_field_name("name")
        {
            out.push(x.compact(name));
        }
        cur = p.parent();
    }
    out.reverse();
    out
}

fn strip_rust_comments(s: &str) -> String {
    if !s.contains("//") && !s.contains("/*") {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i..].starts_with(b"/*") {
            i = s[i..].find("*/").map_or(b.len(), |e| i + e + 2);
        } else if b[i..].starts_with(b"//") {
            i = s[i..].find('\n').map_or(b.len(), |e| i + e);
        } else {
            out.push(b[i] as char);
            i += 1;
        }
    }
    out
}

/// Flattens a whitespace-free use tree (`a::{b,c::{d,e as f},self}`) into full paths.
fn expand_use(s: &str, prefix: &str, out: &mut Vec<String>) {
    let join = |p: &str, q: &str| {
        if p.is_empty() {
            q.to_string()
        } else if q == "self" {
            p.to_string()
        } else {
            format!("{p}::{q}")
        }
    };
    let s = s.trim_start_matches("::");
    match s.find('{') {
        None => {
            let s = s.split('@').next().unwrap_or("");
            if !s.is_empty() {
                out.push(join(prefix, s));
            }
        }
        Some(open) => {
            let head = s[..open].trim_end_matches("::");
            let base = join(prefix, head);
            let inner = s[open + 1..].strip_suffix('}').unwrap_or(&s[open + 1..]);
            let mut depth = 0;
            let mut start = 0;
            for (i, ch) in inner.char_indices() {
                match ch {
                    '{' => depth += 1,
                    '}' => depth -= 1,
                    ',' if depth == 0 => {
                        expand_use(&inner[start..i], &base, out);
                        start = i + 1;
                    }
                    _ => {}
                }
            }
            if start < inner.len() {
                expand_use(&inner[start..], &base, out);
            }
        }
    }
}

/// Use tree text without comments or whitespace, with each ` as ` alias marked by `@`.
fn use_tree_text(raw: &str) -> String {
    let raw = strip_rust_comments(raw);
    let mut out = String::with_capacity(raw.len());
    let words: Vec<&str> = raw.split_whitespace().collect();
    for (i, w) in words.iter().enumerate() {
        if *w == "as" && i > 0 {
            out.push('@');
        } else {
            out.push_str(w);
        }
    }
    out
}
