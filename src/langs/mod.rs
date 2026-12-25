pub(crate) use crate::lang::Role;
pub(crate) use crate::lang::clock::Kind;
pub(crate) use crate::model::Import;
use crate::model::Lang;
pub(crate) use tree_sitter::{Node, Tree};

mod bash;
mod c;
mod cpp;
mod csharp;
mod dart;
mod elixir;
mod elm;
mod erlang;
mod fsharp;
mod go;
mod groovy;
mod haskell;
mod hcl;
mod java;
mod julia;
mod kotlin;
mod lua;
mod nix;
mod objc;
mod ocaml;
mod php;
mod powershell;
mod r;
mod ruby;
mod scala;
mod solidity;
mod swift;
mod zig;

pub(crate) struct Comment {
    pub line: &'static [&'static str],
    pub block: &'static [&'static str],
    pub preamble: &'static [&'static str],
}

pub(crate) const SLASH: Comment = Comment {
    line: &["//"],
    block: &["/*"],
    preamble: &["@", "[", "#["],
};
pub(crate) const HASH: Comment = Comment {
    line: &["#"],
    block: &[],
    preamble: &["@"],
};
pub(crate) const DASH: Comment = Comment {
    line: &["--"],
    block: &["{-", "--[["],
    preamble: &[],
};
pub(crate) const PERCENT: Comment = Comment {
    line: &["%"],
    block: &[],
    preamble: &["-spec", "-doc"],
};
pub(crate) const ML: Comment = Comment {
    line: &[],
    block: &["(*"],
    preamble: &["[@"],
};
pub(crate) const HCL: Comment = Comment {
    line: &["#", "//"],
    block: &["/*"],
    preamble: &[],
};
pub(crate) const PHP: Comment = Comment {
    line: &["//", "#"],
    block: &["/*"],
    preamble: &["#[", "@"],
};

pub(crate) type ImportFn = fn(&Tree, &[u8]) -> Vec<Import>;

pub(crate) struct Spec {
    pub language: tree_sitter_language::LanguageFn,
    pub roles: &'static [(&'static str, Role)],
    pub unnamed: &'static [(&'static str, Role)],
    pub ccn: &'static [&'static str],
    pub bool_ops: &'static [&'static str],
    pub fields: &'static [(&'static str, &'static str)],
    pub comment: Comment,
    pub clock: &'static [(&'static str, Kind)],
    pub fake: &'static [&'static str],
    pub imports: Option<ImportFn>,
    pub hooks: Hooks,
}

impl Spec {
    /// The kind of the first clock entry `callee` names.
    pub(crate) fn clock_kind(&self, callee: &[u8]) -> Option<Kind> {
        let mut clock = self.clock.iter();
        clock.find(|c| callee_matches(callee, c.0)).map(|c| c.1)
    }
}

pub(crate) struct Hooks {
    pub visit: Option<VisitFn>,
    pub hooked: &'static [&'static str],
    pub sig: Option<SigFn>,
    pub body: Option<fn(Node) -> bool>,
    pub name: Option<NameFn>,
    pub params: Option<ParamsFn>,
    pub name_line: bool,
    pub slot: Option<SlotFn>,
    pub nests: Option<NestsFn>,
    pub handler: Option<fn(Node) -> Option<bool>>,
    pub else_wrapper: Option<&'static str>,
    pub default_case: Option<fn(Node, &[u8]) -> bool>,
    pub jump: Option<fn(Node, &[u8]) -> bool>,
    pub ops: Ops,
    pub operator: Option<OperatorFn>,
    pub named_op: Option<NamedOpFn>,
    pub callee: Option<CalleeFn>,
    pub target: Option<TargetFn>,
    pub directives: bool,
    pub ccn_skip: &'static [&'static str],
    pub ccn_comma: &'static [&'static str],
    pub opaque_condition: &'static [&'static str],
    pub mask: Option<MaskFn>,
    pub functional: bool,
    pub module: Option<ModuleFn>,
    pub merge_clauses: bool,
    pub exact_imports: bool,
}

pub(crate) const NO_HOOKS: Hooks = Hooks {
    visit: None,
    hooked: &[],
    sig: None,
    body: None,
    name: None,
    params: None,
    name_line: false,
    slot: None,
    nests: None,
    handler: None,
    else_wrapper: None,
    default_case: None,
    jump: None,
    ops: Ops::Field,
    operator: None,
    named_op: None,
    callee: None,
    target: None,
    directives: false,
    ccn_skip: &[],
    ccn_comma: &[],
    opaque_condition: &[],
    mask: None,
    functional: false,
    module: None,
    merge_clauses: false,
    exact_imports: false,
};

pub(crate) const FUNCTIONAL: Hooks = Hooks {
    functional: true,
    exact_imports: true,
    ..NO_HOOKS
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ops {
    Field,
    Loose,
    Bare,
    Text,
}

#[derive(Clone, Copy)]
pub(crate) enum Slot {
    Consequence,
    Alternative,
    Body,
}

#[derive(Default)]
pub(crate) struct Visit {
    pub role: Option<Role>,
    pub ccn: bool,
    pub cog: Option<bool>,
}

pub(crate) struct Sig<'t> {
    pub name: Option<Node<'t>>,
    pub params: u32,
    pub start: Node<'t>,
}

impl<'t> Sig<'t> {
    /// A signature starting at its own node.
    pub(crate) fn new(start: Node<'t>, name: Option<Node<'t>>, params: u32) -> Self {
        Sig {
            name,
            params,
            start,
        }
    }
}

pub(crate) enum Args<'t, 'a> {
    List(Option<Node<'t>>),
    First(Option<&'a [u8]>),
}

pub(crate) type Callee<'t, 'a> = (&'a [u8], Args<'t, 'a>);
pub(crate) type CalleeFn = for<'t, 'a> fn(Node<'t>, &'a [u8]) -> Option<Callee<'t, 'a>>;
pub(crate) type SlotFn = fn(Node, Role, Node) -> Option<Slot>;
pub(crate) type NestsFn = fn(Node, Role, Node) -> Option<bool>;
pub(crate) type OperatorFn = for<'t> fn(Node<'t>) -> Option<Node<'t>>;
pub(crate) type NamedOpFn = fn(Node, Ancestors, &[u8]) -> Option<u16>;
pub(crate) type ParamsFn = fn(Node, &[u8]) -> Option<u32>;
pub(crate) type MaskFn = fn(&[u8]) -> Option<Vec<u8>>;
pub(crate) type ModuleFn = fn(Node, &[u8]) -> Option<String>;
pub(crate) type VisitFn = fn(Node, Role, Option<Node>, &[u8]) -> Visit;
pub(crate) type SigFn = for<'t> fn(Node<'t>, &[u8]) -> Option<Sig<'t>>;
pub(crate) type NameFn = for<'t> fn(Node<'t>, &[u8]) -> Option<Option<Node<'t>>>;
pub(crate) type Ancestors<'t> = [Option<Node<'t>>; 2];
pub(crate) type TargetFn =
    for<'t> fn(Node<'t>, Ancestors<'t>, bool, &[u8]) -> Option<(bool, Node<'t>)>;

/// The spec of `l`, or `None` for the hand-tuned languages in `lang.rs`.
pub(crate) fn spec(l: Lang) -> Option<&'static Spec> {
    Some(match l {
        Lang::Python | Lang::TypeScript | Lang::Tsx | Lang::JavaScript | Lang::Rust => return None,
        Lang::Go => &go::SPEC,
        Lang::Java => &java::SPEC,
        Lang::Kotlin => &kotlin::SPEC,
        Lang::Scala => &scala::SPEC,
        Lang::C => &c::SPEC,
        Lang::Cpp => &cpp::SPEC,
        Lang::CSharp => &csharp::SPEC,
        Lang::ObjC => &objc::SPEC,
        Lang::Ruby => &ruby::SPEC,
        Lang::Php => &php::SPEC,
        Lang::Lua => &lua::SPEC,
        Lang::Bash => &bash::SPEC,
        Lang::Swift => &swift::SPEC,
        Lang::Dart => &dart::SPEC,
        Lang::Zig => &zig::SPEC,
        Lang::Elixir => &elixir::SPEC,
        Lang::Erlang => &erlang::SPEC,
        Lang::Haskell => &haskell::SPEC,
        Lang::OCaml => &ocaml::SPEC,
        Lang::R => &r::SPEC,
        Lang::Julia => &julia::SPEC,
        Lang::Groovy => &groovy::SPEC,
        Lang::Solidity => &solidity::SPEC,
        Lang::PowerShell => &powershell::SPEC,
        Lang::Hcl => &hcl::SPEC,
        Lang::Nix => &nix::SPEC,
        Lang::Elm => &elm::SPEC,
        Lang::FSharp => &fsharp::SPEC,
    })
}

/// The hooks of `l` if it is a functional language.
pub(crate) fn fn_hooks(l: Lang) -> Option<&'static Hooks> {
    spec(l).map(|s| &s.hooks).filter(|h| h.functional)
}

/// Named children of `n`.
pub(crate) fn named<'t>(n: Node<'t>) -> impl Iterator<Item = Node<'t>> {
    let mut c = n.walk();
    let mut more = c.goto_first_child();
    std::iter::from_fn(move || {
        while more {
            let k = c.node();
            more = c.goto_next_sibling();
            if k.is_named() {
                return Some(k);
            }
        }
        None
    })
}

/// First named child of `n` of kind `kind`.
pub(crate) fn child_of<'t>(n: Node<'t>, kind: &str) -> Option<Node<'t>> {
    named(n).find(|k| k.kind() == kind)
}

/// First direct child of `n` of kind `kind`, named or not.
pub(crate) fn child_of_kind<'t>(n: Node<'t>, kind: &str) -> Option<Node<'t>> {
    let mut c = n.walk();
    n.children(&mut c).find(|k| k.kind() == kind)
}

/// Number of named children of `n` of kind `kind`.
pub(crate) fn count_kind(n: Node, kind: &str) -> u32 {
    named(n).filter(|k| k.kind() == kind).count() as u32
}

/// Number of named children of `n` that are not comments.
pub(crate) fn named_count(n: Node) -> u32 {
    named(n).filter(|k| !k.kind().ends_with("comment")).count() as u32
}

/// Source text of `n`, empty if not UTF-8.
pub(crate) fn text<'a>(n: Node, src: &'a [u8]) -> &'a str {
    n.utf8_text(src).unwrap_or("")
}

/// 1-based start line of `n`.
pub(crate) fn line(n: Node) -> u32 {
    n.start_position().row as u32 + 1
}

/// Kind of `n`, empty if absent.
pub(crate) fn kind_of<'t>(n: Option<Node<'t>>) -> &'t str {
    n.map_or("", |p| p.kind())
}

/// Whether `child` is the `name` field of `parent`.
pub(crate) fn is_field(parent: Node, name: &str, child: Node) -> bool {
    parent.child_by_field_name(name) == Some(child)
}

/// Every node of the tree, in source order.
pub(crate) fn each<'t>(tree: &'t Tree, mut f: impl FnMut(Node<'t>)) {
    let mut c = tree.walk();
    loop {
        f(c.node());
        if c.goto_first_child() {
            continue;
        }
        while !c.goto_next_sibling() {
            if !c.goto_parent() {
                return;
            }
        }
    }
}

/// Imports of every node reached while `f` asks to descend, sorted by line.
pub(crate) fn scan(tree: &Tree, mut f: impl FnMut(Node, &mut Vec<Import>) -> bool) -> Vec<Import> {
    let mut out = Vec::new();
    let mut stack = vec![tree.root_node()];
    while let Some(n) = stack.pop() {
        if f(n, &mut out) {
            stack.extend(named(n));
        }
    }
    out.sort_by_key(|i| i.line);
    out
}

/// One import with spec text `spec` at 1-based `line`.
pub(crate) fn import(spec: &str, line: u32) -> Import {
    Import {
        spec: spec.to_string(),
        line,
        ..Default::default()
    }
}

/// Whether the last segment of `callee`, split on `.`, `:`, `>` or `\`, ends it with `pat`.
fn callee_matches(callee: &[u8], pat: &str) -> bool {
    let p = pat.as_bytes();
    callee.ends_with(p)
        && (callee.len() == p.len() || {
            let b = callee[callee.len() - p.len() - 1];
            matches!(b, b'.' | b':' | b'>' | b'\\')
        })
}

/// A callee spanning bytes `start..end`, with its argument list node.
pub(crate) fn callee_span<'t, 'a>(
    src: &'a [u8],
    start: usize,
    end: usize,
    args: Option<Node<'t>>,
) -> Option<Callee<'t, 'a>> {
    Some((src[start..end].trim_ascii(), Args::List(args)))
}

/// A labeled `break` or `continue`, whose label is a plain identifier child.
pub(crate) fn labeled_jump(n: Node, _: &[u8]) -> bool {
    child_of(n, "identifier").is_some()
}

/// Every named child of a lambda nests.
pub(crate) fn bare_lambda(_: Node, role: Role, c: Node) -> Option<bool> {
    (role == Role::Lambda).then(|| c.is_named())
}

/// A visit that only assigns role `r`.
pub(crate) fn role(r: Role) -> Visit {
    Visit {
        role: Some(r),
        ..Default::default()
    }
}

/// One decision: CCN, plus a cognitive increment when `cog` says so.
pub(crate) fn decision(cog: Option<bool>) -> Visit {
    Visit {
        ccn: true,
        cog,
        ..Default::default()
    }
}

/// Cognitive increment of boolean `op` in `expr`: one per run of like operators, through parentheses.
pub(crate) fn sequence<'a>(
    expr: Node,
    op: &str,
    op_of: fn(Node, &'a [u8]) -> Option<&'a str>,
    src: &'a [u8],
) -> Option<bool> {
    let mut p = expr.parent();
    while let Some(n) = p {
        if let Some(o) = op_of(n, src) {
            return (o != op).then_some(false);
        }
        let k = n.kind();
        if !(k.contains("paren")
            || k.contains("infix")
            || k.contains("binary")
            || k == "operation"
            || k == "expression")
        {
            break;
        }
        p = n.parent();
    }
    Some(false)
}

/// `A.B.C` as the module path `A/B/C`.
pub(crate) fn slashed(module: &str) -> String {
    module
        .split_whitespace()
        .collect::<String>()
        .replace('.', "/")
}

#[cfg(test)]
pub(crate) mod test {
    use crate::model::{FileMetrics, FunctionMetrics, Lang};

    /// Analyzes `src` as a file at `path`.
    pub fn file(path: &str, lang: Lang, src: &str) -> FileMetrics {
        crate::lang::analyze(path, lang, src.as_bytes(), true).unwrap()
    }

    /// The function called `name`.
    pub fn func<'a>(m: &'a FileMetrics, name: &str) -> &'a FunctionMetrics {
        m.functions
            .iter()
            .find(|f| f.name == name)
            .unwrap_or_else(|| {
                let all: Vec<_> = m.functions.iter().map(|f| &f.name).collect();
                panic!("no function {name} in {all:?}")
            })
    }

    /// (name, params) of every function.
    pub fn arities(m: &FileMetrics) -> Vec<(&str, u32)> {
        let f = m.functions.iter();
        f.map(|f| (f.name.as_str(), f.params)).collect()
    }

    /// (ccn, cognitive, params, max_nesting) of `name`.
    pub fn scores(m: &FileMetrics, name: &str) -> (u32, u32, u32, u32) {
        let f = func(m, name);
        (f.ccn, f.cognitive, f.params, f.max_nesting)
    }

    /// Import specs in order.
    pub fn specs(m: &FileMetrics) -> Vec<&str> {
        m.imports.iter().map(|i| i.spec.as_str()).collect()
    }

    /// Asserts that `comment` opens a suppression in `path`.
    pub fn ignores(path: &str, comment: &str) {
        let src = format!("{comment} trackit-ignore: complexity/ccn table\nx\n");
        let d = crate::suppress::parse_inline(path, src.as_bytes());
        assert_eq!(d.len(), 1, "{path}: {comment}");
    }
}
