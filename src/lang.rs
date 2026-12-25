use crate::langs::{Args, Hooks, NO_HOOKS, Ops, Sig, Slot, named};
use crate::model::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;
use tree_sitter::{Language, Node, Parser, TreeCursor};

/// Detect the language of a path from its extension.
pub fn detect(path: &str) -> Option<Lang> {
    let ext = path.rsplit_once('.')?.1;
    if ext.len() > 6 || ext.contains('/') {
        return None;
    }
    let mut buf = [0u8; 6];
    for (d, s) in buf.iter_mut().zip(ext.bytes()) {
        *d = s.to_ascii_lowercase();
    }
    Some(match &buf[..ext.len()] {
        b"py" | b"pyi" => Lang::Python,
        b"ts" | b"mts" | b"cts" => Lang::TypeScript,
        b"tsx" => Lang::Tsx,
        b"js" | b"mjs" | b"cjs" | b"jsx" => Lang::JavaScript,
        b"rs" => Lang::Rust,
        b"go" => Lang::Go,
        b"java" => Lang::Java,
        b"kt" | b"kts" => Lang::Kotlin,
        b"scala" | b"sc" => Lang::Scala,
        b"c" | b"h" => Lang::C,
        b"cc" | b"cpp" | b"cxx" | b"c++" | b"hh" | b"hpp" | b"hxx" | b"h++" | b"ipp" | b"tpp" => {
            Lang::Cpp
        }
        b"cs" => Lang::CSharp,
        b"m" | b"mm" => Lang::ObjC,
        b"rb" | b"rake" | b"gemspec" => Lang::Ruby,
        b"php" | b"phtml" => Lang::Php,
        b"lua" => Lang::Lua,
        b"sh" | b"bash" | b"zsh" | b"ksh" => Lang::Bash,
        b"swift" => Lang::Swift,
        b"dart" => Lang::Dart,
        b"zig" => Lang::Zig,
        b"ex" | b"exs" => Lang::Elixir,
        b"erl" | b"hrl" => Lang::Erlang,
        b"hs" => Lang::Haskell,
        b"ml" => Lang::OCaml,
        b"r" => Lang::R,
        b"jl" => Lang::Julia,
        b"groovy" | b"gradle" | b"gvy" => Lang::Groovy,
        b"sol" => Lang::Solidity,
        b"ps1" | b"psm1" | b"psd1" => Lang::PowerShell,
        b"tf" | b"hcl" | b"tfvars" => Lang::Hcl,
        b"nix" => Lang::Nix,
        b"elm" => Lang::Elm,
        b"fs" | b"fsi" | b"fsx" => Lang::FSharp,
        _ => return None,
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Role {
    None,
    Comment,
    Ident,
    Lit,
    Tmpl,
    StrPart,
    Func,
    Class,
    Lambda,
    If,
    Elif,
    Else,
    Loop,
    Switch,
    Catch,
    Ternary,
    BinOp,
    Call,
    Jump,
    ExprStmt,
    Block,
    Arm,
    Question,
    Param,
    ParamDecl,
    Paren,
    New,
    Wrap,
    Case,
}

const NO_FIELD: u16 = u16::MAX;
const CODE: u8 = 1;
const COMMENT: u8 = 2;
const DIRECTIVE: u8 = 4;

struct Tables {
    lang: Language,
    python: bool,
    alt_else: bool,
    generic: bool,
    hooks: &'static Hooks,
    ccn_skip: Vec<bool>,
    ccn_comma: Vec<bool>,
    opaque: Vec<bool>,
    comma: u16,
    hooked: Vec<bool>,
    role: Vec<Role>,
    ccn: Vec<bool>,
    bool_op: Vec<bool>,
    label: Vec<bool>,
    param_skip: Vec<bool>,
    tok: Vec<u32>,
    generic_type: u16,
    else_wrapper: u16,
    f_consequence: u16,
    f_alternative: u16,
    f_body: u16,
    f_name: u16,
    f_parameters: u16,
    f_parameter: u16,
    f_operator: u16,
    f_function: u16,
    f_left: u16,
    f_key: u16,
    f_type: u16,
    f_object: u16,
    f_attr: u16,
    f_value: u16,
    f_path: u16,
    f_arguments: u16,
    f_condition: u16,
    f_constructor: u16,
}

impl Tables {
    fn ix(&self, id: u16) -> usize {
        if (id as usize) < self.role.len() {
            id as usize
        } else {
            0
        }
    }
}

fn h32(s: &[u8]) -> u32 {
    let h = xxhash_rust::xxh3::xxh3_64(s);
    (h ^ (h >> 32)) as u32
}

fn role_of(l: Lang, name: &str, named: bool) -> Role {
    use Role::*;
    if let Some(s) = crate::langs::spec(l) {
        let list = if named { s.roles } else { s.unnamed };
        return list.iter().find(|r| r.0 == name).map_or(None, |r| r.1);
    }
    if !named {
        return match (l, name) {
            (Lang::TypeScript | Lang::Tsx | Lang::JavaScript, "?") => Question,
            (Lang::TypeScript | Lang::Tsx | Lang::JavaScript, "`") => StrPart,
            _ => None,
        };
    }
    match l {
        Lang::Python => match name {
            "comment" => Comment,
            "identifier" => Ident,
            "integer" | "float" => Lit,
            "string" => Tmpl,
            "string_start" | "string_content" | "string_end" | "escape_sequence" => StrPart,
            "function_definition" => Func,
            "class_definition" => Class,
            "lambda" => Lambda,
            "if_statement" => If,
            "elif_clause" => Elif,
            "else_clause" => Else,
            "for_statement" | "while_statement" => Loop,
            "match_statement" => Switch,
            "except_clause" | "except_group_clause" => Catch,
            "conditional_expression" => Ternary,
            "boolean_operator" => BinOp,
            "call" => Call,
            "expression_statement" => ExprStmt,
            "block" => Block,
            "parenthesized_expression" => Paren,
            _ => None,
        },
        Lang::TypeScript | Lang::Tsx | Lang::JavaScript => match name {
            "comment" | "html_comment" => Comment,
            "identifier"
            | "property_identifier"
            | "type_identifier"
            | "shorthand_property_identifier"
            | "shorthand_property_identifier_pattern"
            | "private_property_identifier"
            | "statement_identifier" => Ident,
            "string" | "regex" | "number" | "jsx_text" => Lit,
            "template_string" => Tmpl,
            "string_fragment" | "escape_sequence" => StrPart,
            "function_declaration"
            | "generator_function_declaration"
            | "function_expression"
            | "function"
            | "generator_function"
            | "arrow_function"
            | "method_definition" => Func,
            "class_declaration" | "class" | "abstract_class_declaration" => Class,
            "if_statement" => If,
            "else_clause" => Else,
            "for_statement" | "for_in_statement" | "while_statement" | "do_statement" => Loop,
            "switch_statement" => Switch,
            "catch_clause" => Catch,
            "ternary_expression" => Ternary,
            "binary_expression" => BinOp,
            "call_expression" => Call,
            "break_statement" | "continue_statement" => Jump,
            "required_parameter" | "optional_parameter" => ParamDecl,
            "assignment_pattern" | "object_assignment_pattern" => Param,
            "parenthesized_expression" => Paren,
            "new_expression" => New,
            _ => None,
        },
        Lang::Rust => match name {
            "line_comment" | "block_comment" => Comment,
            "identifier"
            | "field_identifier"
            | "type_identifier"
            | "shorthand_field_identifier" => Ident,
            "string_literal" | "raw_string_literal" | "char_literal" | "integer_literal"
            | "float_literal" => Lit,
            "function_item" => Func,
            "impl_item" | "trait_item" => Class,
            "closure_expression" => Lambda,
            "if_expression" => If,
            "else_clause" => Else,
            "for_expression" | "while_expression" | "loop_expression" => Loop,
            "match_expression" => Switch,
            "binary_expression" => BinOp,
            "call_expression" => Call,
            "break_expression" | "continue_expression" => Jump,
            "match_arm" => Arm,
            "parenthesized_expression" => Paren,
            _ => None,
        },
        _ => None,
    }
}

fn ccn_token(l: Lang, name: &str) -> bool {
    if let Some(s) = crate::langs::spec(l) {
        return s.ccn.contains(&name);
    }
    match l {
        Lang::Python => matches!(
            name,
            "if" | "elif" | "for" | "while" | "except" | "finally" | "and" | "or" | "case"
        ),
        Lang::TypeScript | Lang::Tsx | Lang::JavaScript => matches!(
            name,
            "if" | "for" | "while" | "catch" | "case" | "&&" | "||" | "??" | "&&=" | "||=" | "??="
        ),
        Lang::Rust => matches!(name, "if" | "for" | "while" | "where" | "&&" | "||" | "?"),
        _ => false,
    }
}

fn build(l: Lang) -> Tables {
    let lang: Language = match l {
        Lang::Python => tree_sitter_python::LANGUAGE.into(),
        Lang::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        Lang::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        Lang::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        Lang::Rust => tree_sitter_rust::LANGUAGE.into(),
        _ => crate::langs::spec(l).expect("spec").language.into(),
    };
    let spec = crate::langs::spec(l);
    let hooks = spec.map_or(&NO_HOOKS, |s| &s.hooks);
    let n = lang.node_kind_count();
    let mut t = Tables {
        python: l == Lang::Python,
        alt_else: false,
        generic: spec.is_some(),
        hooks,
        ccn_skip: vec![false; n],
        ccn_comma: vec![false; n],
        opaque: vec![false; n],
        comma: lang.id_for_node_kind(",", false),
        hooked: vec![false; n],
        role: vec![Role::None; n],
        ccn: vec![false; n],
        bool_op: vec![false; n],
        label: vec![false; n],
        param_skip: vec![false; n],
        tok: vec![0; n],
        generic_type: u16::MAX,
        else_wrapper: u16::MAX,
        f_consequence: NO_FIELD,
        f_alternative: NO_FIELD,
        f_body: NO_FIELD,
        f_name: NO_FIELD,
        f_parameters: NO_FIELD,
        f_parameter: NO_FIELD,
        f_operator: NO_FIELD,
        f_function: NO_FIELD,
        f_left: NO_FIELD,
        f_key: NO_FIELD,
        f_type: NO_FIELD,
        f_object: NO_FIELD,
        f_attr: NO_FIELD,
        f_value: NO_FIELD,
        f_path: NO_FIELD,
        f_arguments: NO_FIELD,
        f_condition: NO_FIELD,
        f_constructor: NO_FIELD,
        lang: lang.clone(),
    };
    for id in 0..n as u16 {
        let Some(name) = lang.node_kind_for_id(id) else {
            continue;
        };
        let named = lang.node_kind_is_named(id);
        let i = id as usize;
        t.role[i] = role_of(l, name, named);
        t.hooked[i] = hooks.visit.is_some()
            && if hooks.hooked.is_empty() {
                t.role[i] != Role::None
            } else {
                hooks.hooked.contains(&name)
            };
        if !named {
            t.ccn[i] = ccn_token(l, name);
            t.bool_op[i] = match spec {
                Some(s) => s.bool_ops.contains(&name),
                None => matches!(name, "&&" | "||" | "??" | "and" | "or"),
            };
        } else {
            t.ccn[i] = spec.is_some_and(|s| s.ccn.contains(&name));
            t.ccn_skip[i] = hooks.ccn_skip.contains(&name);
            t.ccn_comma[i] = hooks.ccn_comma.contains(&name);
            t.opaque[i] = hooks.opaque_condition.contains(&name);
            t.label[i] = matches!(
                name,
                "label" | "statement_identifier" | "label_name" | "break_label"
            );
            t.param_skip[i] = matches!(
                name,
                "comment"
                    | "line_comment"
                    | "block_comment"
                    | "attribute_item"
                    | "keyword_separator"
                    | "positional_separator"
            );
            if name == "generic_type" {
                t.generic_type = id;
            }
        }
        let mut key = Vec::with_capacity(name.len() + 1);
        key.push(named as u8);
        key.extend_from_slice(name.as_bytes());
        t.tok[i] = h32(&key);
    }
    let f = |s: &str| lang.field_id_for_name(s).map_or(NO_FIELD, |f| f.get());
    t.f_consequence = f("consequence");
    t.f_alternative = f("alternative");
    t.f_body = f("body");
    t.f_name = f("name");
    t.f_parameters = f("parameters");
    t.f_parameter = f("parameter");
    t.f_operator = f("operator");
    t.f_function = f("function");
    t.f_left = f("left");
    t.f_key = f("key");
    t.f_type = f("type");
    t.f_value = f("value");
    t.f_path = f("path");
    t.f_arguments = f("arguments");
    t.f_condition = f("condition");
    t.f_constructor = f("constructor");
    match l {
        Lang::Python => {
            t.f_object = f("object");
            t.f_attr = f("attribute");
        }
        Lang::Rust => {
            t.f_object = f("value");
            t.f_attr = f("field");
        }
        _ => {
            t.f_object = f("object");
            t.f_attr = f("property");
        }
    }
    if let Some(s) = spec {
        t.f_object = f("object");
        t.f_attr = f("attribute");
        for &(canon, field) in s.fields {
            let id = f(field);
            match canon {
                "object" => t.f_object = id,
                "attr" => t.f_attr = id,
                "function" => t.f_function = id,
                "arguments" => t.f_arguments = id,
                "body" => t.f_body = id,
                "name" => t.f_name = id,
                "parameters" => t.f_parameters = id,
                "parameter" => t.f_parameter = id,
                "condition" => t.f_condition = id,
                "consequence" => t.f_consequence = id,
                "alternative" => t.f_alternative = id,
                "operator" => t.f_operator = id,
                "left" => t.f_left = id,
                "key" => t.f_key = id,
                "type" => t.f_type = id,
                "value" => t.f_value = id,
                "path" => t.f_path = id,
                "constructor" => t.f_constructor = id,
                _ => panic!("unknown canonical field {canon}"),
            }
        }
        t.alt_else = !t.role.contains(&Role::Else) && hooks.else_wrapper.is_none();
        if let Some(k) = hooks.else_wrapper {
            t.else_wrapper = lang.id_for_node_kind(k, true);
        }
        if hooks.slot.is_some() {
            if t.f_consequence == NO_FIELD {
                t.f_consequence = NO_FIELD - 1;
            }
            if t.f_alternative == NO_FIELD {
                t.f_alternative = NO_FIELD - 2;
            }
            if t.f_body == NO_FIELD {
                t.f_body = NO_FIELD - 3;
            }
        }
    }
    t
}

fn tables(l: Lang) -> &'static Tables {
    static T: [OnceLock<Tables>; Lang::COUNT] = [const { OnceLock::new() }; Lang::COUNT];
    T[l as usize].get_or_init(|| build(l))
}

unsafe extern "C" fn ts_calloc(n: usize, size: usize) -> *mut std::ffi::c_void {
    match n.checked_mul(size) {
        Some(b) => unsafe { libmimalloc_sys::mi_zalloc(b) },
        None => std::ptr::null_mut(),
    }
}

/// One-time setup before the first parse: tree-sitter allocates through mimalloc.
fn init_alloc() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        tree_sitter::set_allocator(Some(tree_sitter::Allocator {
            malloc: libmimalloc_sys::mi_malloc,
            calloc: ts_calloc,
            realloc: libmimalloc_sys::mi_realloc,
            free: libmimalloc_sys::mi_free,
        }));
    });
}

thread_local! {
    static PARSERS: RefCell<[Option<Parser>; Lang::COUNT]> = const { RefCell::new([const { None }; Lang::COUNT]) };
}

struct Frame<'t> {
    node: Node<'t>,
    role: Role,
    aux: u16,
    func: bool,
    qlen: u32,
    qual: bool,
    cog_nest: bool,
    nest: bool,
    tgt_nest: bool,
    root: bool,
    saved: u16,
    scoped: bool,
    scope: u32,
    class: u32,
    piece: u32,
    row0: u8,
    cond: bool,
    wrap: bool,
    field: u16,
}

struct FState {
    out: usize,
    ccn: u32,
    cog: u32,
    target: usize,
    cog_nest: u32,
    nest: u32,
    max_nest: u32,
    nloc: u32,
    last_row: u32,
    smell: SmellState,
}

#[derive(Default)]
struct SmellState {
    bumps: u32,
    bump_root: usize,
    bump_depth: u32,
    cond_ops: u32,
    names0: usize,
    sleeps: u32,
    reads: u32,
    faked: bool,
}

#[derive(Clone, Copy)]
struct FDef {
    scope: u32,
    parent: u32,
    cls: u32,
    name: (u32, u32),
    up: usize,
}

const BUMP_DEPTH: u32 = 2;

const MIN_PIECE: usize = 48;

#[derive(Clone)]
struct Piece {
    key: usize,
    kind: u16,
    len: u32,
    desc: u32,
    end: u32,
    byte0: u32,
    row0: u32,
    rows: u32,
    qual: Box<str>,
    fname: Option<Box<[u8]>>,
    scope: u32,
    class: u32,
    base: u32,
    nscopes: u32,
    tok: [u32; 2],
    out: [u32; 2],
    call: [u32; 2],
    arena: [u32; 2],
}

#[derive(Default)]
pub(crate) struct Memo {
    pieces: Vec<Piece>,
    ix: HashMap<usize, u32>,
    arena: Vec<u8>,
    out: Vec<FunctionMetrics>,
    fdefs: Vec<FDef>,
    calls: Vec<(u32, bool, u32, u32)>,
    scopes: Vec<(u32, bool)>,
    #[cfg(test)]
    pub replayed: usize,
}

pub(crate) struct Prev<'p> {
    pub tree: &'p tree_sitter::Tree,
    pub src: &'p [u8],
    pub tokens: &'p [(u32, u32)],
    pub memo: &'p Memo,
}

struct Walk<'a, 't> {
    src: &'a [u8],
    t: &'static Tables,
    rows: Vec<u8>,
    tokens: Vec<(u32, u32)>,
    want_tokens: bool,
    lit: u32,
    funcs: Vec<FState>,
    out: Vec<FunctionMetrics>,
    frames: Vec<Frame<'t>>,
    qual: String,
    bool_last: u16,
    scopes: Vec<(u32, bool)>,
    scope: u32,
    class: u32,
    fdefs: Vec<FDef>,
    calls: Vec<(u32, bool, u32, u32)>,
    prev: Option<Prev<'a>>,
    rec: bool,
    pieces: Vec<Piece>,
    pix: HashMap<usize, u32>,
    arena: Vec<u8>,
    conds: Vec<(u32, u32)>,
    names: Vec<u32>,
    clock: clock::Ctx,
    #[cfg(test)]
    replayed: usize,
}

impl<'a, 't> Walk<'a, 't> {
    /// Reuse key (subtree heap address) for nodes whose walk depends only on state compared at replay.
    fn piece_key(&self, node: &Node, role: Role) -> Option<usize> {
        if self.t.hooks.functional
            || node.end_byte() - node.start_byte() < MIN_PIECE
            || node.child_count() == 0
        {
            return None;
        }
        let top = self.funcs.is_empty();
        let ok = match role {
            Role::Func if top => true,
            Role::Func => !self.t.python && node.child_by_field_id(self.t.f_body).is_some(),
            Role::Class => top,
            Role::Arm => false,
            _ => top && self.frames.len() == 1,
        };
        if !ok {
            return None;
        }
        // SAFETY: a node id points at the tree's `Subtree` slot, a union whose heap variant is an aligned pointer.
        let v = unsafe { *(node.id() as *const usize) };
        (v & 1 == 0).then_some(v)
    }

    /// Function name `node` takes from its parent frame, the one input of a piece outside its subtree besides entry state.
    fn piece_name(&self, node: &Node<'t>) -> Option<Box<[u8]>> {
        if self.t.role[self.t.ix(node.kind_id())] != Role::Func {
            return None;
        }
        self.func_name(*node).map(|n| self.text(n).into())
    }

    fn start_piece(&mut self, key: usize, node: &Node<'t>) -> (u32, u8) {
        let row0 = node.start_position().row;
        let saved = std::mem::take(&mut self.rows[row0]);
        let i = self.pieces.len() as u32;
        self.pieces.push(Piece {
            key,
            kind: node.kind_id(),
            len: (node.end_byte() - node.start_byte()) as u32,
            desc: node.descendant_count() as u32,
            end: 0,
            byte0: node.start_byte() as u32,
            row0: row0 as u32,
            rows: 0,
            qual: self.qual.as_str().into(),
            fname: self.piece_name(node),
            scope: self.scope,
            class: self.class,
            base: self.scopes.len() as u32,
            nscopes: 0,
            tok: [self.tokens.len() as u32, 0],
            out: [self.out.len() as u32, 0],
            call: [self.calls.len() as u32, 0],
            arena: [self.arena.len() as u32, 0],
        });
        self.pix.insert(key, i);
        (i, saved)
    }

    fn finish_piece(&mut self, i: u32, node: &Node, saved: u8) {
        let r1 = node.end_position().row.min(self.rows.len() - 1);
        let n = self.pieces.len() as u32;
        let p = &mut self.pieces[i as usize];
        let r0 = p.row0 as usize;
        p.tok[1] = self.tokens.len() as u32;
        p.out[1] = self.out.len() as u32;
        p.call[1] = self.calls.len() as u32;
        p.nscopes = self.scopes.len() as u32 - p.base;
        self.arena.extend_from_slice(&self.rows[r0..=r1]);
        p.rows = (r1 - r0 + 1) as u32;
        p.arena[1] = self.arena.len() as u32;
        p.end = n;
        self.rows[r0] |= saved;
    }

    /// Append the previous version's results for `node` if its subtree was reused unchanged.
    fn replay(&mut self, key: usize, node: &Node<'t>) -> bool {
        let Some(prev) = &self.prev else {
            return false;
        };
        let (m, ptoks, psrc) = (prev.memo, prev.tokens, prev.src);
        let Some(&pi) = m.ix.get(&key) else {
            return false;
        };
        let p = &m.pieces[pi as usize];
        let (b0, b1) = (node.start_byte(), node.end_byte());
        let o0 = p.byte0 as usize;
        if p.kind != node.kind_id()
            || p.len as usize != b1 - b0
            || p.desc as usize != node.descendant_count()
            || *p.qual != *self.qual
            || p.fname.as_deref() != self.piece_name(node).as_deref()
            || (p.scope == p.class) != (self.scope == self.class)
            || (p.class == u32::MAX) != (self.class == u32::MAX)
            || psrc.get(o0..o0 + p.len as usize) != Some(&self.src[b0..b1])
        {
            return false;
        }
        let row0 = node.start_position().row as u32;
        let dr = row0.wrapping_sub(p.row0);
        let db = (b0 as u32).wrapping_sub(p.byte0);
        let base = self.scopes.len() as u32;
        let (os, oc, ns, nc) = (p.scope, p.class, self.scope, self.class);
        let map = |v: u32| {
            if v == u32::MAX {
                v
            } else if v >= p.base {
                v - p.base + base
            } else if v == os {
                ns
            } else {
                debug_assert_eq!(v, oc);
                nc
            }
        };
        let tok0 = self.tokens.len() as u32;
        self.tokens.extend(
            ptoks[p.tok[0] as usize..p.tok[1] as usize]
                .iter()
                .map(|&(h, r)| (h, r.wrapping_add(dr))),
        );
        let out0 = self.out.len() as u32;
        let (fo, fe) = (p.out[0] as usize, p.out[1] as usize);
        self.out
            .extend(m.out[fo..fe].iter().map(|f| FunctionMetrics {
                name: f.name.clone(),
                start_line: f.start_line.wrapping_add(dr),
                end_line: f.end_line.wrapping_add(dr),
                ..*f
            }));
        if fe > fo
            && self.t.role[self.t.ix(p.kind)] == Role::Func
            && let Some(par) = self.funcs.last_mut()
        {
            par.smell.sleeps += m.out[fo].sleeps;
            par.smell.reads += m.out[fo].clock_reads;
        }
        let dout = out0.wrapping_sub(p.out[0]);
        self.fdefs.extend(m.fdefs[fo..fe].iter().map(|d| FDef {
            scope: map(d.scope),
            parent: map(d.parent),
            cls: map(d.cls),
            name: if d.name == (0, 0) {
                d.name
            } else {
                (d.name.0.wrapping_add(db), d.name.1.wrapping_add(db))
            },
            up: (d.up as u32).wrapping_add(dout) as usize,
        }));
        let call0 = self.calls.len() as u32;
        self.calls
            .extend(
                m.calls[p.call[0] as usize..p.call[1] as usize]
                    .iter()
                    .map(|&(c, r, a, b)| {
                        (
                            c.wrapping_add(dout),
                            r,
                            a.wrapping_add(db),
                            b.wrapping_add(db),
                        )
                    }),
            );
        self.scopes.extend(
            m.scopes[p.base as usize..(p.base + p.nscopes) as usize]
                .iter()
                .map(|&(par, cls)| (map(par), cls)),
        );
        if self.t.role[self.t.ix(p.kind)] == Role::Func {
            self.own(row0, row0);
        }
        let own = &m.arena[(p.arena[1] - p.rows) as usize..p.arena[1] as usize];
        for (r, &b) in self.rows[row0 as usize..].iter_mut().zip(own) {
            *r |= b;
        }
        if self.rec {
            let i0 = self.pieces.len() as u32;
            let a0 = self.arena.len() as u32;
            self.arena
                .extend_from_slice(&m.arena[p.arena[0] as usize..p.arena[1] as usize]);
            let dt = tok0.wrapping_sub(p.tok[0]);
            let dc = call0.wrapping_sub(p.call[0]);
            let da = a0.wrapping_sub(p.arena[0]);
            for (j, q) in m.pieces[pi as usize..p.end as usize].iter().enumerate() {
                let sh = |x: [u32; 2], d: u32| [x[0].wrapping_add(d), x[1].wrapping_add(d)];
                self.pix.insert(q.key, i0 + j as u32);
                self.pieces.push(Piece {
                    end: q.end - pi + i0,
                    byte0: q.byte0.wrapping_add(db),
                    row0: q.row0.wrapping_add(dr),
                    scope: map(q.scope),
                    class: map(q.class),
                    base: q.base - p.base + base,
                    tok: sh(q.tok, dt),
                    out: sh(q.out, dout),
                    call: sh(q.call, dc),
                    arena: sh(q.arena, da),
                    qual: q.qual.clone(),
                    fname: q.fname.clone(),
                    ..*q
                });
            }
        }
        true
    }

    fn mark(&mut self, node: &Node, bit: u8) {
        let s = node.start_position().row;
        let e = node.end_position().row.min(self.rows.len() - 1);
        for r in &mut self.rows[s..=e] {
            *r |= bit;
        }
        if bit == CODE {
            self.own(s as u32, e as u32);
        }
    }

    fn own(&mut self, s: u32, e: u32) {
        if let Some(f) = self.funcs.last_mut() {
            let from = s.max(f.last_row.wrapping_add(1));
            if f.last_row == u32::MAX || e >= from {
                let from = if f.last_row == u32::MAX { s } else { from };
                f.nloc += match self.t.hooks.directives {
                    true => self.rows[from as usize..=e as usize]
                        .iter()
                        .filter(|&&b| b & DIRECTIVE == 0)
                        .count() as u32,
                    false => e - from + 1,
                };
                f.last_row = e;
            }
        }
    }

    fn token(&mut self, node: &Node, h: u32) {
        if self.want_tokens {
            self.tokens.push((h, node.start_position().row as u32 + 1));
        }
    }

    fn text(&self, node: Node) -> &'a [u8] {
        &self.src[node.start_byte()..node.end_byte()]
    }

    fn cog(&mut self, nested: bool) {
        let Some(i) = self.funcs.len().checked_sub(1) else {
            return;
        };
        let t = self.funcs[i].target;
        for f in &mut self.funcs[t..=i] {
            let inc = 1u32.saturating_add(if nested { f.cog_nest } else { 0 });
            f.cog = f.cog.saturating_add(inc);
        }
    }

    fn shift_nest(&mut self, end: usize, up: bool) {
        let Some(i) = end.checked_sub(1) else {
            return;
        };
        let t = self.funcs[i].target;
        for f in &mut self.funcs[t..=i] {
            f.cog_nest = if up {
                f.cog_nest.saturating_add(1)
            } else {
                f.cog_nest.saturating_sub(1)
            };
        }
    }

    fn ccn(&mut self) {
        if let Some(f) = self.funcs.last_mut() {
            f.ccn = f.ccn.saturating_add(1);
        }
    }

    fn nests(&self, p: &Frame, node: Node, field: u16, role: Role) -> bool {
        let t = self.t;
        if let Some(nested) = t.hooks.nests.and_then(|f| f(p.node, p.role, node)) {
            return nested;
        }
        if p.role == Role::Switch && role == Role::Case {
            return true;
        }
        match p.role {
            Role::If | Role::Elif => {
                field == t.f_consequence
                    || (t.alt_else && field == t.f_alternative && role != Role::If)
            }
            Role::Else => role != Role::If,
            Role::Loop | Role::Switch => field == t.f_body,
            Role::Lambda => field == t.f_body || (t.generic && role == Role::Block),
            Role::Catch => field == t.f_body || role == Role::Block,
            Role::Ternary => {
                if t.python {
                    node.is_named() && p.node.named_child(1) != Some(node)
                } else {
                    field == t.f_consequence || field == t.f_alternative
                }
            }
            _ => false,
        }
    }

    fn func_name(&self, node: Node<'t>) -> Option<Node<'t>> {
        let t = self.t;
        if let Some(sig) = t.hooks.sig {
            return sig(node, self.src)?.name;
        }
        if let Some(n) = t.hooks.name.and_then(|f| f(node, self.src)) {
            return n;
        }
        if let Some(n) = node.child_by_field_id(t.f_name) {
            return Some(n);
        }
        let p = self.frames.last()?;
        let pn = p.node;
        match pn.kind() {
            "variable_declarator" | "public_field_definition" | "field_definition" => {
                pn.child_by_field_id(t.f_name)
            }
            "pair" => pn.child_by_field_id(t.f_key),
            "assignment_expression" => {
                let l = pn.child_by_field_id(t.f_left)?;
                l.child_by_field_id(t.f_attr).or(Some(l))
            }
            _ => None,
        }
    }

    /// Appends a segment to the qualified name until `fr` is left.
    fn push_qual(&mut self, fr: &mut Frame<'t>, name: Option<Node>) {
        fr.qlen = self.qual.len() as u32;
        if !self.qual.is_empty() {
            self.qual.push('.');
        }
        match name {
            Some(n) => self.qual.push_str(&String::from_utf8_lossy(self.text(n))),
            None => self.qual.push_str("(anonymous)"),
        }
        fr.qual = true;
    }

    fn start_func(&mut self, node: Node<'t>, fr: &mut Frame<'t>, sig: Option<Sig<'t>>) {
        let t = self.t;
        let name = match &sig {
            Some(s) => s.name,
            None => self.func_name(node),
        };
        self.push_qual(fr, name);
        let first = sig.as_ref().map_or(node, |s| s.start);
        let had_sig = sig.is_some();
        let params = match sig {
            Some(s) => s.params,
            None => t
                .hooks
                .params
                .and_then(|f| f(node, self.src))
                .unwrap_or_else(|| self.param_count(node)),
        };
        let first = match name {
            Some(n) if t.hooks.name_line => n,
            _ => first,
        };
        let row = first.start_position().row as u32;
        let last_row = if first == node || (!had_sig && row <= node.start_position().row as u32) {
            u32::MAX
        } else {
            row.wrapping_sub(1)
        };
        self.own(row, row);
        let out = self.out.len();
        self.out.push(FunctionMetrics {
            name: self.qual.clone(),
            start_line: row + 1,
            end_line: node.end_position().row as u32 + 1,
            nloc: 0,
            ccn: 1,
            cognitive: 0,
            params,
            max_nesting: 0,
            ..Default::default()
        });
        let target = match self.funcs.last() {
            Some(f) if t.python => f.target,
            _ => self.funcs.len(),
        };
        if target != self.funcs.len() && !self.decorator_body(node) {
            self.shift_nest(self.funcs.len(), true);
            fr.tgt_nest = true;
        }
        let up = match self.funcs.last() {
            Some(f) if target != self.funcs.len() => f.out,
            _ => out,
        };
        let name = name.map_or((0, 0), |n| (n.start_byte() as u32, n.end_byte() as u32));
        let scope = self.scopes.len() as u32;
        self.scopes.push((self.scope, false));
        self.fdefs.push(FDef {
            scope,
            parent: self.scope,
            cls: self.class,
            name,
            up,
        });
        fr.scope = self.scope;
        fr.scoped = true;
        self.scope = scope;
        self.funcs.push(FState {
            out,
            ccn: 1,
            cog: 0,
            target,
            cog_nest: 0,
            nest: 0,
            max_nest: 0,
            nloc: 0,
            last_row,
            smell: SmellState {
                bump_root: usize::MAX,
                names0: self.names.len(),
                faked: t.python && self.clock.py_fakes && self.python_faked(node),
                ..Default::default()
            },
        });
        fr.func = true;
        if first != node {
            self.own(row, row);
        }
    }

    /// Parameters in the `parameters` or `parameter` field.
    fn param_count(&self, node: Node) -> u32 {
        let t = self.t;
        let Some(list) = node.child_by_field_id(t.f_parameters) else {
            return node.child_by_field_id(t.f_parameter).is_some() as u32;
        };
        named(list)
            .filter(|k| {
                !t.param_skip[t.ix(k.kind_id())]
                    && (k.kind() != "required_parameter"
                        || k.named_child(0).is_none_or(|n| n.kind() != "this"))
            })
            .count() as u32
    }

    fn decorator_body(&self, inner: Node) -> bool {
        let f = &self.frames;
        let mut i = f.len() - 1;
        if f[i].node.kind() == "decorated_definition" {
            i -= 1;
        }
        if i == 0 || f[i].role != Role::Block || f[i - 1].role != Role::Func {
            return false;
        }
        let block = f[i].node;
        let mut kids = named(block).filter(|k| k.kind() != "comment").peekable();
        if kids.peek().is_some_and(|k| {
            k.kind() == "expression_statement"
                && k.named_child(0).is_some_and(|s| s.kind() == "string")
        }) {
            kids.next();
        }
        let (Some(def), Some(ret), None) = (kids.next(), kids.next(), kids.next()) else {
            return false;
        };
        if def
            != (if i + 1 == f.len() {
                inner
            } else {
                f[f.len() - 1].node
            })
            || ret.kind() != "return_statement"
        {
            return false;
        }
        let Some(name) = inner.child_by_field_id(self.t.f_name).map(|n| self.text(n)) else {
            return false;
        };
        let is_inner = |e: Node| e.kind() == "identifier" && self.text(e) == name;
        match ret.named_child(0) {
            Some(v) if v.kind() == "call" => {
                let args = v.child_by_field_id(self.t.f_arguments);
                !v.child_by_field_id(self.t.f_function).is_some_and(is_inner)
                    && args.is_some_and(|a| {
                        named(a).any(|x| {
                            is_inner(x)
                                || (x.kind() == "keyword_argument"
                                    && x.child_by_field_id(self.t.f_value).is_some_and(is_inner))
                        })
                    })
            }
            Some(v) => is_inner(v),
            None => false,
        }
    }

    fn end_func(&mut self) {
        let f = self.funcs.pop().unwrap();
        let o = &mut self.out[f.out];
        o.ccn = f.ccn;
        o.cognitive = f.cog;
        o.max_nesting = f.max_nest;
        o.nloc = f.nloc;
        let sm = f.smell;
        o.bumps = sm.bumps + u32::from(sm.bump_depth >= BUMP_DEPTH);
        o.cond_ops = sm.cond_ops;
        let names = &mut self.names[sm.names0..];
        names.sort_unstable();
        o.distinct_names =
            names.len() as u32 - names.windows(2).filter(|w| w[0] == w[1]).count() as u32;
        self.names.truncate(sm.names0);
        if !sm.faked {
            o.sleeps = sm.sleeps;
            o.clock_reads = sm.reads;
            if let Some(p) = self.funcs.last_mut() {
                p.smell.sleeps += sm.sleeps;
                p.smell.reads += sm.reads;
            }
        }
    }

    /// A Python function run under freezegun or time-machine: by decorator or fixture parameter.
    fn python_faked(&self, node: Node) -> bool {
        let has = |n: Node, pats: &[&[u8]]| {
            let txt = self.text(n);
            pats.iter().any(|p| memchr::memmem::find(txt, p).is_some())
        };
        let decorated = self.frames.last().is_some_and(|p| {
            p.node.kind() == "decorated_definition"
                && named(p.node)
                    .any(|d| d.kind() == "decorator" && has(d, &[b"freeze_time", b"time_machine"]))
        });
        decorated
            || node
                .child_by_field_id(self.t.f_parameters)
                .is_some_and(|ps| has(ps, &[b"freezer", b"time_machine", b"frozen_time"]))
    }

    /// Counts a call (or `new Date()`) that sleeps on or reads the real clock in the innermost function.
    fn clock_call(&mut self, node: Node, role: Role) {
        if self.funcs.is_empty() || self.clock.off {
            return;
        }
        let t = self.t;
        let new = role == Role::New;
        let (callee, args) = match t.hooks.callee.and_then(|f| f(node, self.src)) {
            Some(found) => found,
            None => {
                let field = if new { t.f_constructor } else { t.f_function };
                let args = node.child_by_field_id(t.f_arguments);
                let text = match (node.child_by_field_id(field), args) {
                    (Some(c), _) => self.text(c),
                    (None, Some(a)) if t.generic => {
                        self.src[node.start_byte()..a.start_byte()].trim_ascii()
                    }
                    _ => return,
                };
                (text, Args::List(args))
            }
        };
        if !self.clock.maybe(callee, new) {
            return;
        }
        let argv: Vec<&[u8]> = match args {
            Args::First(first) => first.into_iter().collect(),
            Args::List(list) => list.map_or_else(Vec::new, |a| {
                named(a)
                    .filter(|k| !t.param_skip[t.ix(k.kind_id())])
                    .map(|k| self.text(k))
                    .collect()
            }),
        };
        let kind = self.clock.classify(callee, &argv, new);
        let f = self.funcs.last_mut().unwrap();
        match kind {
            clock::Kind::Sleep => f.smell.sleeps += 1,
            clock::Kind::Read => f.smell.reads += 1,
            clock::Kind::Fake => f.smell.faked = true,
            clock::Kind::None => {}
        }
    }

    /// Start byte of the outermost control statement enclosing the current node inside the innermost function.
    fn bump_root(&self) -> usize {
        let mut root = usize::MAX;
        for fr in self.frames.iter().rev() {
            if fr.func {
                break;
            }
            if matches!(
                fr.role,
                Role::If
                    | Role::Elif
                    | Role::Else
                    | Role::Loop
                    | Role::Switch
                    | Role::Catch
                    | Role::Ternary
            ) {
                root = fr.node.start_byte();
            }
        }
        root
    }

    /// True when `node` is the condition of the branch in frame `p`.
    fn is_cond(&self, p: &Frame, node: Node, field: u16) -> bool {
        let t = self.t;
        match p.role {
            Role::If | Role::Elif | Role::Loop => field != 0 && field == t.f_condition,
            Role::Ternary if t.python => node.is_named() && p.node.named_child(1) == Some(node),
            Role::Ternary => field != 0 && field == t.f_condition,
            _ => false,
        }
    }

    fn ancestors(&self) -> crate::langs::Ancestors<'t> {
        let mut up = self.frames.iter().rev().map(|f| f.node);
        [up.next(), up.next()]
    }

    fn call(&mut self, node: Node<'t>) {
        let Some(f) = self.funcs.last() else {
            return;
        };
        let caller = f.out as u32;
        let t = self.t;
        let in_class = self.class != u32::MAX;
        if let Some(target) = t.hooks.target {
            if let Some((recv, name)) = target(node, self.ancestors(), in_class, self.src) {
                self.calls.push((
                    caller,
                    recv,
                    name.start_byte() as u32,
                    name.end_byte() as u32,
                ));
            }
            return;
        }
        let Some(mut callee) = node.child_by_field_id(t.f_function) else {
            return;
        };
        if t.hooks.functional && callee.named_child_count() == 1 && callee.child_count() == 1 {
            callee = callee.child(0).unwrap_or(callee);
        }
        let (recv, name) = if callee.child_count() == 0 {
            (false, callee)
        } else {
            let (o, a) = match callee.child_by_field_id(t.f_attr) {
                Some(a) => (callee.child_by_field_id(t.f_object), a),
                None => match callee.child_by_field_id(t.f_path) {
                    Some(p) => match callee.child_by_field_id(t.f_name) {
                        Some(a) => (Some(p), a),
                        None => return,
                    },
                    None => return,
                },
            };
            match o {
                Some(o) if matches!(self.text(o), b"self" | b"this" | b"cls" | b"Self") => {
                    (true, a)
                }
                _ => return,
            }
        };
        self.calls.push((
            caller,
            recv,
            name.start_byte() as u32,
            name.end_byte() as u32,
        ));
    }

    fn recursion(&mut self) {
        if self.calls.is_empty() {
            return;
        }
        let src = self.src;
        let mut by_name: HashMap<(u32, &[u8]), Vec<u32>> = HashMap::new();
        for (i, d) in self.fdefs.iter().enumerate() {
            if d.name.0 != d.name.1 {
                by_name
                    .entry((d.parent, &src[d.name.0 as usize..d.name.1 as usize]))
                    .or_default()
                    .push(i as u32);
            }
        }
        let mut adj: Vec<Vec<u32>> = vec![Vec::new(); self.fdefs.len()];
        for &(caller, recv, a, b) in &self.calls {
            let name = &src[a as usize..b as usize];
            let d = &self.fdefs[caller as usize];
            let hit = if recv {
                by_name.get(&(d.cls, name))
            } else {
                let mut sc = d.scope;
                loop {
                    let (parent, class) = self.scopes[sc as usize];
                    if let (false, Some(h)) = (class, by_name.get(&(sc, name))) {
                        break Some(h);
                    }
                    if sc == 0 {
                        break None;
                    }
                    sc = parent;
                }
            };
            if let Some(h) = hit {
                adj[caller as usize].extend_from_slice(h);
            }
        }
        for (f, c) in cyclic(&adj).into_iter().enumerate() {
            if c {
                let mut g = f;
                loop {
                    self.out[g].cognitive = self.out[g].cognitive.saturating_add(1);
                    let up = self.fdefs[g].up;
                    if up == g {
                        break;
                    }
                    g = up;
                }
            }
        }
    }

    fn enter(&mut self, cursor: &TreeCursor<'t>) -> bool {
        let node = cursor.node();
        let t = self.t;
        let kid = t.ix(node.kind_id());
        let mut role = t.role[kid];
        let mut visit = None;
        if let Some(f) = t.hooks.visit
            && t.hooked[kid]
        {
            let parent = self.frames.last().map(|f| f.node);
            let v = f(node, role, parent, self.src);
            role = v.role.unwrap_or(role);
            visit = Some(v);
        }
        let mut field = match self.frames.last().map(|p| p.role) {
            Some(
                Role::If
                | Role::Elif
                | Role::Loop
                | Role::Switch
                | Role::Lambda
                | Role::Catch
                | Role::Ternary
                | Role::BinOp,
            ) => cursor.field_id().map_or(0, |f| f.get()),
            _ => 0,
        };
        if node.kind_id() == t.else_wrapper && field == t.f_alternative && field != 0 {
            role = Role::Else;
        }
        if t.generic
            && let Some(p) = self.frames.last()
        {
            if p.wrap {
                field = p.field;
            } else if let Some(slot) = t.hooks.slot
                && matches!(
                    p.role,
                    Role::If
                        | Role::Elif
                        | Role::Loop
                        | Role::Switch
                        | Role::Lambda
                        | Role::Catch
                        | Role::Ternary
                )
                && let Some(s) = slot(p.node, p.role, node)
            {
                field = match s {
                    Slot::Consequence => t.f_consequence,
                    Slot::Alternative => t.f_alternative,
                    Slot::Body => t.f_body,
                };
            }
        }
        let mut fr = Frame {
            node,
            role,
            aux: 0,
            func: false,
            qlen: 0,
            qual: false,
            cog_nest: false,
            nest: false,
            tgt_nest: false,
            root: false,
            saved: 0,
            scoped: false,
            scope: 0,
            class: 0,
            piece: u32::MAX,
            row0: 0,
            cond: false,
            wrap: false,
            field: 0,
        };
        if role == Role::Wrap {
            fr.wrap = true;
            fr.field = field;
            (fr.role, fr.aux) = (Role::None, 0);
            if let Some(p) = self.frames.last() {
                (fr.role, fr.aux, fr.node) = (p.role, p.aux, p.node);
            }
            self.frames.push(fr);
            return true;
        }
        let mut descend = true;
        if t.generic
            && self.frames.last().is_some_and(|p| {
                t.opaque[t.ix(p.node.kind_id())]
                    && cursor.field_id().map_or(0, |f| f.get()) == t.f_condition
            })
        {
            self.mark(&node, CODE);
            self.frames.push(fr);
            return false;
        }
        if let Some(p) = self.frames.last()
            && !self.funcs.is_empty()
            && let handler = t
                .hooks
                .handler
                .filter(|_| role == Role::Block)
                .and_then(|f| f(node))
            && (handler.is_some() || self.nests(p, node, field, role))
        {
            let lambda = p.role == Role::Lambda;
            if handler == Some(true) {
                self.cog(true);
                self.ccn();
            }
            let i = self.funcs.len() - 1;
            self.shift_nest(self.funcs.len(), true);
            fr.cog_nest = true;
            if !lambda {
                let root = if self.funcs[i].nest == 0 {
                    self.bump_root()
                } else {
                    usize::MAX
                };
                let f = &mut self.funcs[i];
                f.nest = f.nest.saturating_add(1);
                f.max_nest = f.max_nest.max(f.nest);
                fr.nest = true;
                let sm = &mut f.smell;
                if f.nest == 1 && root != sm.bump_root {
                    sm.bumps += u32::from(sm.bump_depth >= BUMP_DEPTH);
                    sm.bump_root = root;
                    sm.bump_depth = 0;
                }
                sm.bump_depth = sm.bump_depth.max(f.nest);
            }
        }
        if let Some(p) = self.frames.last()
            && !self.funcs.is_empty()
            && self.is_cond(p, node, field)
        {
            self.conds.push((self.funcs.len() as u32, 0));
            fr.cond = true;
        }
        if (self.rec || self.prev.is_some())
            && let Some(key) = self.piece_key(&node, role)
        {
            if self.replay(key, &node) {
                #[cfg(test)]
                {
                    self.replayed += node.end_byte() - node.start_byte();
                }
                self.frames.push(fr);
                return false;
            }
            if self.rec {
                (fr.piece, fr.row0) = self.start_piece(key, &node);
            }
        }
        let parent_role = self.frames.last().map_or(Role::None, |p| p.role);
        let parent_aux = self.frames.last().map_or(0, |p| p.aux);
        if t.alt_else && parent_role == Role::If && field == t.f_alternative && role != Role::If {
            self.cog(false);
        }
        if let Some(v) = visit {
            if v.ccn {
                self.ccn();
            }
            if let Some(nested) = v.cog {
                self.cog(nested);
            }
        }
        match role {
            Role::Comment => {
                self.mark(&node, COMMENT);
                descend = false;
            }
            Role::ExprStmt => {
                if node.named_child_count() == 1
                    && node
                        .named_child(0)
                        .is_some_and(|c| matches!(c.kind(), "string" | "concatenated_string"))
                {
                    self.mark(&node, COMMENT);
                    descend = false;
                }
            }
            Role::Lit => {
                self.mark(&node, CODE);
                self.token(&node, self.lit);
                descend = false;
            }
            Role::Tmpl => {
                self.mark(&node, CODE);
                self.token(&node, self.lit);
            }
            Role::StrPart => {
                self.mark(&node, CODE);
                descend = false;
            }
            Role::Ident => {
                if node.start_byte() != node.end_byte() {
                    self.mark(&node, CODE);
                    let in_fn = !self.funcs.is_empty();
                    if self.want_tokens || in_fn {
                        let h = h32(self.text(node));
                        self.token(&node, h);
                        if in_fn {
                            self.names.push(h);
                        }
                    }
                }
                descend = false;
            }
            Role::Func => {
                if let Some(f) = t.hooks.sig {
                    if let Some(sig) = f(node, self.src) {
                        self.start_func(node, &mut fr, Some(sig));
                    }
                } else if node.child_by_field_id(t.f_body).is_some()
                    || t.hooks.body.is_some_and(|f| f(node))
                {
                    self.start_func(node, &mut fr, None);
                }
            }
            Role::Class => {
                let n = if t.hooks.functional {
                    t.hooks.sig.and_then(|f| f(node, self.src)?.name)
                } else if t.python || node.kind() != "impl_item" {
                    node.child_by_field_id(t.f_name)
                        .or_else(|| t.hooks.name.and_then(|f| f(node, self.src))?)
                } else {
                    node.child_by_field_id(t.f_type).map(|ty| {
                        if ty.kind_id() == t.generic_type {
                            ty.child_by_field_id(t.f_type).unwrap_or(ty)
                        } else {
                            ty
                        }
                    })
                };
                fr.scope = self.scope;
                fr.class = self.class;
                fr.scoped = true;
                self.scope = self.scopes.len() as u32;
                self.class = self.scope;
                self.scopes.push((fr.scope, !t.hooks.functional));
                if n.is_some() {
                    self.push_qual(&mut fr, n);
                }
            }
            Role::If => {
                let alt = t.alt_else && parent_role == Role::If && field == t.f_alternative;
                self.cog(parent_role != Role::Else && !alt)
            }
            Role::Elif => self.cog(false),
            Role::Else => {
                let else_if = !t.python
                    && node
                        .named_child(0)
                        .is_some_and(|c| t.role[t.ix(c.kind_id())] == Role::If);
                if !else_if {
                    self.cog(false);
                }
            }
            Role::Loop | Role::Switch | Role::Catch | Role::Ternary => self.cog(true),
            Role::BinOp => {
                let op = match node
                    .child_by_field_id(t.f_operator)
                    .or_else(|| t.hooks.operator.and_then(|f| f(node)))
                {
                    Some(op) if t.hooks.ops == Ops::Text => match self.text(op) {
                        b"&&" => Some(u16::MAX - 1),
                        b"||" => Some(u16::MAX - 2),
                        _ => None,
                    },
                    Some(op) => {
                        let named_op = t.hooks.named_op;
                        let found = named_op.and_then(|f| f(op, [None, None], self.src));
                        let k = found.unwrap_or(op.kind_id());
                        (found.is_some() || t.bool_op[t.ix(k)]).then_some(k)
                    }
                    None if t.hooks.ops == Ops::Bare => {
                        let mut c = node.walk();
                        node.children(&mut c)
                            .map(|k| k.kind_id())
                            .find(|&k| t.bool_op[t.ix(k)])
                    }
                    None => None,
                };
                if let Some(op) = op {
                    fr.aux = op;
                    let outer = self
                        .frames
                        .iter()
                        .rev()
                        .find(|f| f.role != Role::Paren)
                        .is_some_and(|f| f.role == Role::BinOp && f.aux != 0);
                    if !outer {
                        fr.saved = self.bool_last;
                        fr.root = true;
                        self.bool_last = u16::MAX;
                    }
                }
            }
            Role::Call => {
                self.call(node);
                self.clock_call(node, role);
            }
            Role::New => self.clock_call(node, role),
            Role::Jump => {
                let labeled = match t.hooks.jump {
                    Some(f) => f(node, self.src),
                    None => named(node).any(|k| t.label[t.ix(k.kind_id())]),
                };
                if labeled {
                    self.cog(false);
                }
            }
            Role::Arm => {
                let mut prev = node.prev_named_sibling();
                while let Some(p) = prev {
                    if p.kind_id() == node.kind_id() {
                        self.ccn();
                        break;
                    }
                    prev = p.prev_named_sibling();
                }
            }
            Role::Param => self.ccn(),
            Role::Case => {
                if !t.hooks.default_case.is_some_and(|f| f(node, self.src)) {
                    self.ccn();
                }
            }
            Role::ParamDecl => {
                if node.child_by_field_id(t.f_value).is_some() {
                    self.ccn();
                }
            }
            Role::Question if parent_role == Role::Ternary => self.ccn(),
            _ => {}
        }
        if let Some(f) = t.hooks.named_op
            && let Some(op) = f(node, self.ancestors(), self.src)
        {
            self.ccn();
            if parent_role == Role::BinOp && parent_aux == op {
                self.bool_token(parent_aux, node);
            }
        }
        if descend && node.child_count() == 0 && node.start_byte() != node.end_byte() {
            self.mark(&node, CODE);
            self.token(&node, t.tok[kid]);
            if t.ccn[kid]
                && !(t.generic
                    && self
                        .frames
                        .last()
                        .is_some_and(|p| t.ccn_skip[t.ix(p.node.kind_id())]))
            {
                self.ccn();
            }
            if t.generic
                && node.kind_id() == t.comma
                && self
                    .frames
                    .last()
                    .is_some_and(|p| t.ccn_comma[t.ix(p.node.kind_id())])
            {
                self.ccn();
            }
            let is_op = match t.hooks.ops {
                Ops::Text => parent_aux != 0 && field == t.f_operator,
                Ops::Bare | Ops::Loose => parent_aux == kid as u16,
                Ops::Field => parent_aux == kid as u16 && field == t.f_operator,
            };
            if parent_role == Role::BinOp && is_op {
                if t.hooks.ops == Ops::Text {
                    self.ccn();
                }
                self.bool_token(parent_aux, node);
            }
        }
        self.frames.push(fr);
        descend
    }

    /// The operator token of a boolean `BinOp`: one cognitive point per operator change.
    fn bool_token(&mut self, op: u16, node: Node) {
        if self.bool_last != op {
            self.cog(false);
        }
        self.bool_last = op;
        let depth = self.funcs.len() as u32;
        if let Some(c) = self.conds.last_mut()
            && c.0 == depth
            && node.kind() != "??"
        {
            c.1 += 1;
        }
    }

    fn leave(&mut self) {
        let fr = self.frames.pop().unwrap();
        let nf = self.funcs.len();
        if fr.cond
            && let Some((depth, ops)) = self.conds.pop()
            && depth as usize == nf
            && let Some(f) = self.funcs.last_mut()
        {
            f.smell.cond_ops = f.smell.cond_ops.max(ops);
        }
        if fr.root {
            self.bool_last = fr.saved;
        }
        if fr.scoped {
            self.scope = fr.scope;
            if fr.role == Role::Class {
                self.class = fr.class;
            }
        }
        if fr.func {
            self.end_func();
        }
        if fr.qual {
            self.qual.truncate(fr.qlen as usize);
        }
        if fr.tgt_nest {
            self.shift_nest(self.funcs.len(), false);
        }
        if fr.nest
            && let Some(f) = self.funcs.last_mut()
        {
            f.nest = f.nest.saturating_sub(1);
        }
        if fr.cog_nest {
            self.shift_nest(self.funcs.len(), false);
        }
        if fr.piece != u32::MAX {
            self.finish_piece(fr.piece, &fr.node, fr.row0);
        }
    }
}

/// Fold further clauses of a function into the first: each extra clause is one branch, cognitively counted once.
fn merge_clauses(out: &mut Vec<FunctionMetrics>) {
    let mut kept: Vec<FunctionMetrics> = Vec::with_capacity(out.len());
    let mut merged: Vec<bool> = Vec::with_capacity(out.len());
    let mut last: HashMap<(String, u32), usize> = HashMap::new();
    for f in out.drain(..) {
        let key = (f.name.clone(), f.params);
        if let Some(&i) = last.get(&key)
            && kept[i + 1..].iter().all(|k| {
                k.name
                    .strip_prefix(f.name.as_str())
                    .is_some_and(|r| r.starts_with('.'))
            })
        {
            let k = &mut kept[i];
            k.ccn += f.ccn;
            k.cognitive += f.cognitive + u32::from(!merged[i]);
            merged[i] = true;
            k.nloc += f.nloc;
            k.end_line = k.end_line.max(f.end_line);
            k.max_nesting = k.max_nesting.max(f.max_nesting);
            k.bumps += f.bumps;
            k.cond_ops = k.cond_ops.max(f.cond_ops);
            k.distinct_names = k.distinct_names.max(f.distinct_names);
            k.sleeps += f.sleeps;
            k.clock_reads += f.clock_reads;
            continue;
        }
        last.insert(key, kept.len());
        kept.push(f);
        merged.push(false);
    }
    *out = kept;
}

fn cyclic(adj: &[Vec<u32>]) -> Vec<bool> {
    let n = adj.len();
    let mut index = vec![u32::MAX; n];
    let mut low = vec![0u32; n];
    let mut on = vec![false; n];
    let mut stack: Vec<u32> = Vec::new();
    let mut out = vec![false; n];
    let mut next = 0u32;
    let mut work: Vec<(u32, usize)> = Vec::new();
    for root in 0..n {
        if index[root] != u32::MAX || adj[root].is_empty() {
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
                if w == v {
                    out[v] = true;
                } else if index[w] == u32::MAX {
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
                let cycle = stack.len() - start > 1;
                for &w in &stack[start..] {
                    on[w as usize] = false;
                    out[w as usize] |= cycle;
                }
                stack.truncate(start);
            }
        }
    }
    out
}

/// The grammar that parses a file: `.h` is C by name, but may hold C++ or Objective-C.
fn grammar(path: &str, lang: Lang, src: &[u8]) -> Lang {
    if lang != Lang::C || !path.ends_with(".h") {
        return lang;
    }
    let code = || {
        src.split(|&b| b == b'\n')
            .map(<[u8]>::trim_ascii_start)
            .filter(|l| !matches!(l.first(), Some(b'/' | b'*')))
    };
    let starts = |words: &[&[u8]]| code().any(|l| words.iter().any(|w| l.starts_with(w)));
    let scoped = |l: &[u8]| {
        memchr::memmem::find_iter(l, b"::").any(|i| {
            let word = |b: Option<&u8>| b.is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_');
            word(l[..i].last()) && word(l.get(i + 2))
        })
    };
    if starts(&[b"@interface", b"@protocol", b"@end"]) {
        Lang::ObjC
    } else if starts(&[
        b"namespace ",
        b"class ",
        b"template ",
        b"template<",
        b"public:",
        b"private:",
    ]) || code().any(scoped)
    {
        Lang::Cpp
    } else {
        lang
    }
}

/// Analyze one file's bytes. Must be pure and thread-safe (parsers per thread).
pub fn analyze(
    path: &str,
    lang: Lang,
    src: &[u8],
    want_tokens: bool,
) -> anyhow::Result<FileMetrics> {
    analyze_hashed(
        path,
        lang,
        src,
        want_tokens,
        xxhash_rust::xxh3::xxh3_64(src),
    )
}

/// `analyze` with the xxh3 content hash already computed by the caller.
pub(crate) fn analyze_hashed(
    path: &str,
    lang: Lang,
    src: &[u8],
    want_tokens: bool,
    content_hash: u64,
) -> anyhow::Result<FileMetrics> {
    analyze_core(
        path,
        lang,
        src,
        want_tokens,
        content_hash,
        None,
        None,
        false,
    )
    .map(|r| r.0)
}

/// Like `analyze`, reparsing incrementally from `old` (already edited to match `src`); returns the new tree.
pub fn analyze_with(
    path: &str,
    lang: Lang,
    src: &[u8],
    want_tokens: bool,
    old: Option<&tree_sitter::Tree>,
) -> anyhow::Result<(FileMetrics, tree_sitter::Tree)> {
    let h = xxhash_rust::xxh3::xxh3_64(src);
    analyze_core(path, lang, src, want_tokens, h, old, None, false).map(|r| (r.0, r.1))
}

/// Like `analyze_with`, also replaying walk results of subtrees reused from `prev`; returns the memo for the next version.
pub(crate) fn analyze_incremental(
    path: &str,
    lang: Lang,
    src: &[u8],
    want_tokens: bool,
    content_hash: u64,
    prev: Option<Prev>,
) -> anyhow::Result<(FileMetrics, tree_sitter::Tree, Memo)> {
    let old = prev.as_ref().map(|p| p.tree);
    analyze_core(path, lang, src, want_tokens, content_hash, old, prev, true)
}

#[allow(clippy::too_many_arguments)]
fn analyze_core<'a>(
    path: &str,
    lang: Lang,
    src: &'a [u8],
    want_tokens: bool,
    content_hash: u64,
    old: Option<&tree_sitter::Tree>,
    prev: Option<Prev<'a>>,
    rec: bool,
) -> anyhow::Result<(FileMetrics, tree_sitter::Tree, Memo)> {
    init_alloc();
    let grammar = grammar(path, lang, src);
    let t = tables(grammar);
    let old = old.filter(|o| *o.language() == t.lang);
    let prev = prev.filter(|p| *p.tree.language() == t.lang);
    let masked = t.hooks.mask.and_then(|m| m(src));
    let tree = PARSERS.with(|p| {
        let mut p = p.borrow_mut();
        let slot = &mut p[grammar as usize];
        if slot.is_none() {
            let mut parser = Parser::new();
            parser.set_language(&t.lang)?;
            *slot = Some(parser);
        }
        slot.as_mut()
            .unwrap()
            .parse(masked.as_deref().unwrap_or(src), old)
            .ok_or_else(|| anyhow::anyhow!("parse failed: {path}"))
    })?;
    let nlines = src.iter().filter(|&&b| b == b'\n').count() + 1;
    let mut w = Walk {
        src,
        t,
        rows: vec![0; nlines + 1],
        tokens: if want_tokens {
            Vec::with_capacity(src.len() / 4)
        } else {
            Vec::new()
        },
        want_tokens,
        lit: h32(b"\x00lit"),
        funcs: Vec::new(),
        out: Vec::new(),
        frames: Vec::with_capacity(64),
        qual: t
            .hooks
            .module
            .and_then(|m| m(tree.root_node(), src))
            .unwrap_or_default(),
        bool_last: u16::MAX,
        scopes: vec![(0, false)],
        scope: 0,
        class: u32::MAX,
        fdefs: Vec::new(),
        calls: Vec::new(),
        prev,
        rec,
        pieces: Vec::new(),
        pix: HashMap::new(),
        arena: Vec::new(),
        conds: Vec::new(),
        names: Vec::new(),
        clock: clock::Ctx::new(lang, src),
        #[cfg(test)]
        replayed: 0,
    };
    if t.hooks.directives {
        for (row, line) in w.rows.iter_mut().zip(src.split(|&b| b == b'\n')) {
            if line.trim_ascii_start().starts_with(b"#") {
                *row |= DIRECTIVE;
            }
        }
    }
    let mut cursor = tree.walk();
    'outer: loop {
        if w.enter(&cursor) && cursor.goto_first_child() {
            continue;
        }
        loop {
            w.leave();
            if cursor.goto_next_sibling() {
                continue 'outer;
            }
            if !cursor.goto_parent() {
                break 'outer;
            }
        }
    }
    let mut lines = LineCounts::default();
    for (row, line) in src.split(|&b| b == b'\n').enumerate() {
        let bits = w.rows[row];
        if line.iter().all(|b| b.is_ascii_whitespace()) {
            if row + 1 < nlines || !line.is_empty() {
                lines.blank += 1;
            }
        } else if bits & CODE == 0 && bits & COMMENT != 0 {
            lines.comment += 1;
        } else {
            lines.code += 1;
        }
    }
    let out = if rec { w.out.clone() } else { Vec::new() };
    w.recursion();
    if t.hooks.merge_clauses {
        merge_clauses(&mut w.out);
    }
    let memo = if rec {
        Memo {
            pieces: std::mem::take(&mut w.pieces),
            ix: std::mem::take(&mut w.pix),
            arena: std::mem::take(&mut w.arena),
            out,
            fdefs: std::mem::take(&mut w.fdefs),
            calls: std::mem::take(&mut w.calls),
            scopes: std::mem::take(&mut w.scopes),
            #[cfg(test)]
            replayed: w.replayed,
        }
    } else {
        Memo::default()
    };
    let fm = FileMetrics {
        path: path.to_string(),
        lang,
        content_hash,
        lines,
        functions: std::mem::take(&mut w.out),
        tokens: std::mem::take(&mut w.tokens),
        imports: crate::arch::extract::imports(lang, &tree, src),
    };
    drop((w, cursor));
    Ok((fm, tree, memo))
}

pub(crate) mod clock {
    use crate::model::Lang;
    use memchr::memmem;

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Kind {
        None,
        Sleep,
        Read,
        Fake,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Alias {
        TimeMod,
        AsyncioMod,
        DatetimeCls,
        DateCls,
        Sleep,
        Read,
    }

    pub struct Ctx {
        lang: Lang,
        pub off: bool,
        bare_sleep: bool,
        aliases: Vec<(Box<[u8]>, Alias)>,
        pub py_fakes: bool,
        spec: Option<&'static crate::langs::Spec>,
    }

    const NAMES: &[&[u8]] = &[
        b"sleep",
        b"sleep_ms",
        b"sleep_until",
        b"park_timeout",
        b"interval",
        b"interval_at",
        b"now",
        b"utcnow",
        b"today",
        b"time",
        b"time_ns",
        b"monotonic",
        b"monotonic_ns",
        b"perf_counter",
        b"perf_counter_ns",
        b"setTimeout",
        b"setInterval",
        b"Date",
        b"freeze_time",
        b"travel",
        b"pause",
        b"advance",
        b"useFakeTimers",
    ];

    const TIME_READS: &[&[u8]] = &[
        b"time",
        b"time_ns",
        b"monotonic",
        b"monotonic_ns",
        b"perf_counter",
        b"perf_counter_ns",
    ];

    impl Ctx {
        pub fn new(lang: Lang, src: &[u8]) -> Ctx {
            let has = |n: &[u8]| memmem::find(src, n).is_some();
            let mut c = Ctx {
                lang,
                off: false,
                bare_sleep: false,
                aliases: Vec::new(),
                py_fakes: lang == Lang::Python
                    && (has(b"freeze_time")
                        || has(b"time_machine")
                        || has(b"freezer")
                        || has(b"frozen_time")),
                spec: crate::langs::spec(lang),
            };
            if let Some(s) = c.spec {
                c.off = s.fake.iter().any(|m| has(m.as_bytes()));
                return c;
            }
            match lang {
                Lang::Python => c.python_imports(src),
                Lang::Rust => {
                    c.off = has(b"start_paused = true");
                    c.bare_sleep = has(b"sleep")
                        && src.split(|&b| b == b'\n').any(|l| {
                            let l = l.trim_ascii_start();
                            l.starts_with(b"use ")
                                && memmem::find(l, b"sleep").is_some()
                                && (memmem::find(l, b"thread").is_some()
                                    || memmem::find(l, b"time").is_some())
                        });
                }
                _ => c.off = has(b"useFakeTimers"),
            }
            c
        }

        /// Records `import time as t`, `from time import sleep as s` and friends.
        fn python_imports(&mut self, src: &[u8]) {
            for at in memmem::find_iter(src, b"import ") {
                let ls = memchr::memrchr(b'\n', &src[..at]).map_or(0, |i| i + 1);
                let head = src[ls..at].trim_ascii();
                let mut rest = &src[at + 7..];
                let end = if rest.trim_ascii_start().first() == Some(&b'(') {
                    memchr::memchr(b')', rest).unwrap_or(rest.len())
                } else {
                    memchr::memchr(b'\n', rest).unwrap_or(rest.len())
                };
                rest = &rest[..end];
                let module: &[u8] = if head.is_empty() {
                    b""
                } else if let Some(m) = head.strip_prefix(b"from ") {
                    m.trim_ascii()
                } else {
                    continue;
                };
                for item in rest.split(|&b| b == b',') {
                    let item = item.trim_ascii();
                    let item = item.strip_prefix(b"(").unwrap_or(item);
                    let item = item.strip_suffix(b")").unwrap_or(item).trim_ascii();
                    let mut words = item
                        .split(|b| b.is_ascii_whitespace())
                        .filter(|w| !w.is_empty());
                    let (Some(name), alias) = (words.next(), {
                        let mut w = words;
                        match (w.next(), w.next()) {
                            (Some(b"as"), Some(a)) => Some(a),
                            _ => None,
                        }
                    }) else {
                        continue;
                    };
                    let bound = alias.unwrap_or(name);
                    let kind = match (module, name) {
                        (b"", b"time") => Some(Alias::TimeMod),
                        (b"", b"asyncio") => Some(Alias::AsyncioMod),
                        (b"time" | b"asyncio", b"sleep") => Some(Alias::Sleep),
                        (b"time", n) if TIME_READS.contains(&n) => Some(Alias::Read),
                        (b"datetime", b"datetime") => Some(Alias::DatetimeCls),
                        (b"datetime", b"date") => Some(Alias::DateCls),
                        _ => None,
                    };
                    if let Some(k) = kind
                        && !(alias.is_none() && matches!(k, Alias::TimeMod | Alias::AsyncioMod))
                    {
                        self.aliases.push((bound.into(), k));
                    }
                }
            }
        }

        /// Cheap prefilter: could a call with this callee text be a clock call?
        pub fn maybe(&self, callee: &[u8], new: bool) -> bool {
            if let Some(s) = self.spec {
                return s.clock_kind(callee).is_some();
            }
            if new {
                return callee == b"Date";
            }
            let last = callee
                .rsplit(|&b| b == b'.' || b == b':')
                .next()
                .unwrap_or(callee);
            NAMES.contains(&last) || (!self.aliases.is_empty() && self.alias(last).is_some())
        }

        fn alias(&self, name: &[u8]) -> Option<Alias> {
            self.aliases.iter().find(|a| &*a.0 == name).map(|a| a.1)
        }

        /// What a call with callee text `callee` and argument texts `args` does with time.
        pub fn classify(&self, callee: &[u8], args: &[&[u8]], new: bool) -> Kind {
            let zero = |a: Option<&&[u8]>| {
                a.is_some_and(|a| {
                    matches!(
                        *a,
                        b"0" | b"0.0"
                            | b"0."
                            | b"Duration::ZERO"
                            | b"Duration::from_secs(0)"
                            | b"Duration::from_millis(0)"
                            | b"Duration::from_micros(0)"
                            | b"Duration::from_nanos(0)"
                    )
                })
            };
            let sleep = |first_arg_zero: bool| {
                if first_arg_zero {
                    Kind::None
                } else {
                    Kind::Sleep
                }
            };
            if let Some(s) = self.spec {
                return match s.clock_kind(callee) {
                    Some(Kind::Sleep) => sleep(zero(args.first())),
                    k => k.unwrap_or(Kind::None),
                };
            }
            match self.lang {
                Lang::Python => {
                    let mut segs = callee.rsplit(|&b| b == b'.');
                    let last = segs.next().unwrap_or(b"");
                    let prev = segs.next();
                    let module = |m: &[u8], k: Alias| {
                        prev.is_some_and(|p| p == m || self.alias(p) == Some(k))
                    };
                    if last == b"freeze_time" || callee == b"time_machine.travel" {
                        return Kind::Fake;
                    }
                    match prev {
                        None => match self.alias(last) {
                            Some(Alias::Sleep) => sleep(zero(args.first())),
                            Some(Alias::Read) => Kind::Read,
                            _ => Kind::None,
                        },
                        Some(_)
                            if last == b"sleep"
                                && (module(b"time", Alias::TimeMod)
                                    || module(b"asyncio", Alias::AsyncioMod)) =>
                        {
                            sleep(zero(args.first()))
                        }
                        Some(_)
                            if TIME_READS.contains(&last) && module(b"time", Alias::TimeMod) =>
                        {
                            Kind::Read
                        }
                        Some(_)
                            if matches!(last, b"now" | b"utcnow" | b"today")
                                && module(b"datetime", Alias::DatetimeCls) =>
                        {
                            Kind::Read
                        }
                        Some(_) if last == b"today" && module(b"date", Alias::DateCls) => {
                            Kind::Read
                        }
                        _ => Kind::None,
                    }
                }
                Lang::Rust => {
                    let callee = match memmem::find(callee, b"::<") {
                        Some(i) => &callee[..i],
                        None => callee,
                    };
                    let mut segs = callee.rsplit(|&b| b == b':').filter(|s| !s.is_empty());
                    let last = segs.next().unwrap_or(b"");
                    match (segs.next(), last) {
                        (Some(b"thread"), b"sleep" | b"sleep_ms" | b"park_timeout")
                        | (
                            Some(b"time"),
                            b"sleep" | b"sleep_until" | b"interval" | b"interval_at",
                        )
                        | (Some(b"task"), b"sleep") => sleep(zero(args.first())),
                        (None, b"sleep") if self.bare_sleep => sleep(zero(args.first())),
                        (Some(b"Instant" | b"SystemTime" | b"Utc" | b"Local"), b"now") => {
                            Kind::Read
                        }
                        (Some(b"time"), b"pause" | b"advance") => Kind::Fake,
                        _ => Kind::None,
                    }
                }
                _ => {
                    if new {
                        return if callee == b"Date" && args.is_empty() {
                            Kind::Read
                        } else {
                            Kind::None
                        };
                    }
                    let mut segs = callee.rsplit(|&b| b == b'.');
                    let last = segs.next().unwrap_or(b"");
                    match (segs.next(), last) {
                        (
                            None | Some(b"window" | b"globalThis" | b"global" | b"timers"),
                            b"setTimeout" | b"setInterval",
                        ) => sleep(args.len() < 2 || zero(args.get(1))),
                        (Some(b"Date" | b"performance"), b"now") => Kind::Read,
                        (None, b"Date") if args.is_empty() => Kind::Read,
                        (Some(_), b"useFakeTimers") => Kind::Fake,
                        _ => Kind::None,
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::langs::test::{file, func};

    /// Analyzes `src` with tokens.
    fn run(lang: Lang, src: &str) -> FileMetrics {
        file("t", lang, src)
    }

    #[test]
    fn detects() {
        assert_eq!(detect("a/b.py"), Some(Lang::Python));
        assert_eq!(detect("x.PYI"), Some(Lang::Python));
        assert_eq!(detect("x.mts"), Some(Lang::TypeScript));
        assert_eq!(detect("x.tsx"), Some(Lang::Tsx));
        assert_eq!(detect("x.cjs"), Some(Lang::JavaScript));
        assert_eq!(detect("x.rs"), Some(Lang::Rust));
        assert_eq!(detect("x.go"), Some(Lang::Go));
        assert_eq!(detect("x.groovy"), Some(Lang::Groovy));
        assert_eq!(detect("x.yaml"), None);
        assert_eq!(detect("a.d/Makefile"), None);
    }

    const PY: &str = r#"
def a(x):
    if x and y or z:
        return 1
    elif x:
        pass
    else:
        pass

def b(x):
    for i in x:
        if i:
            while i:
                break
    return [j for j in x if j]

def c(x):
    try:
        pass
    except E:
        if x: pass
    except F:
        pass
    finally:
        pass

def d(x):
    def inner(y):
        if y:
            return 1
    return inner

def e(x):
    y = 1 if x else 2
    z = lambda q: q if q else 0
    return y

def f(x):
    match x:
        case 1:
            pass
        case 2:
            if x:
                pass

def g(x):
    a = x and y and z
    b = x and y or z and w
    c = not (x and y)
    return f(x) or g(x)

class K:
    def m(self, a, b=1):
        """Doc
        string."""
        with open(x) as f:
            if x:
                continue
        return g(1)
"#;

    #[test]
    fn python_metrics() {
        let m = run(Lang::Python, PY);
        let exp = [
            ("a", 5, 5),
            ("b", 6, 6),
            ("c", 5, 4),
            ("d", 1, 1),
            ("d.inner", 2, 1),
            ("e", 3, 3),
            ("f", 4, 3),
            ("g", 8, 7),
            ("K.m", 2, 1),
        ];
        for (n, ccn, cog) in exp {
            let f = func(&m, n);
            assert_eq!((f.ccn, f.cognitive), (ccn, cog), "{n}");
        }
        let km = func(&m, "K.m");
        assert_eq!(km.params, 3);
        assert_eq!(km.nloc, 5);
        assert_eq!(km.max_nesting, 1);
        assert_eq!(func(&m, "b").max_nesting, 3);
        assert_eq!(m.lines.comment, 2);
        assert_eq!(m.lines.blank, 8);
    }

    #[test]
    fn empty_and_broken() {
        let m = run(Lang::Python, "");
        assert_eq!((m.lines.code, m.lines.comment, m.lines.blank), (0, 0, 0));
        let m = run(Lang::TypeScript, "function f( { if (x) {\n");
        assert!(m.lines.code >= 1);
        let m = run(Lang::Rust, "fn f() { let x = ; }");
        assert_eq!(m.functions.len(), 1);
    }

    #[test]
    fn deep_expression() {
        let src = format!("def f():\n    return {}1\n", "a + ".repeat(50_000));
        let m = run(Lang::Python, &src);
        assert_eq!(m.functions[0].ccn, 1);
    }

    #[test]
    fn python_lines() {
        let m = run(Lang::Python, "# c\nx = 1  # t\n\n\"\"\"doc\"\"\"\ny = 2\n");
        assert_eq!((m.lines.code, m.lines.comment, m.lines.blank), (2, 2, 1));
    }

    const TS: &str = r#"function a(x: number, y?: string): number {
  if (x && y || z) {
    return 1;
  } else if (x) {
    return 2;
  } else {
    return 4;
  }
  return x ?? 3;
}

const b = (x: number) => {
  const r = x > 1 ? 2 : 3;
  arr.forEach((v) => {
    if (v) { console.log(v); }
  });
  return r?.foo;
};

class K {
  m(x: number): void {
    switch (x) {
      case 1: break;
      case 2: break;
      default: break;
    }
    try { f(); } catch (e) { if (e) { g(); } }
  }
}

export async function c(o: { a?: number }) {
  for (const k of o) { while (k) { do { } while (k); } }
  x ||= 1;
  outer: for (;;) { continue outer; }
  return o.a?.b ?? `${p ? 1 : 2}`;
}
"#;

    #[test]
    fn ts_metrics() {
        let m = run(Lang::TypeScript, TS);
        let exp = [
            ("a", 6, 6),
            ("b", 2, 1),
            ("b.(anonymous)", 2, 1),
            ("K.m", 5, 4),
            ("c", 8, 10),
        ];
        for (n, ccn, cog) in exp {
            let f = func(&m, n);
            assert_eq!((f.ccn, f.cognitive), (ccn, cog), "{n}");
        }
        assert_eq!(func(&m, "a").params, 2);
        assert_eq!(func(&m, "a").start_line, 1);
        assert_eq!(func(&m, "a").end_line, 10);
        assert_eq!(func(&m, "c").max_nesting, 3);
    }

    const RS: &str = r#"fn a(x: i32, y: i32) -> Result<i32, E> {
    if x > 0 && y > 0 { return Ok(1); }
    let v = foo()?;
    match x {
        1 => {},
        2 | 3 => {},
        _ => {},
    }
    let c = |z| if z { 1 } else { 2 };
    while let Some(q) = it.next() { for i in 0..q {} }
    loop { break; }
    Ok(v)
}
impl<T> S<T> {
    pub fn m(&self, k: u8) -> u8 where T: Copy { if k == 0 || k == 1 { 0 } else { self.m(k) } }
}
trait Tr { fn d(&self) {} fn e(&self); }
"#;

    #[test]
    fn rust_metrics() {
        let m = run(Lang::Rust, RS);
        let exp = [("a", 9, 10), ("S.m", 4, 4), ("Tr.d", 1, 0)];
        for (n, ccn, cog) in exp {
            let f = func(&m, n);
            assert_eq!((f.ccn, f.cognitive), (ccn, cog), "{n}");
        }
        assert_eq!(m.functions.len(), 3);
        assert_eq!(func(&m, "S.m").params, 2);
    }

    #[test]
    fn bool_sequences() {
        let m = run(
            Lang::Python,
            "def c(x):\n    if (x or not y or (z and w) or not v):\n        pass\n    return a and f(b or c) and d\n",
        );
        assert_eq!(func(&m, "c").cognitive, 6);
        let m = run(
            Lang::TypeScript,
            "function f() { return a || b && c || d || !(e || g); }",
        );
        assert_eq!(func(&m, "f").cognitive, 4);
        assert_eq!(func(&m, "f").ccn, 6);
    }

    #[test]
    fn recursion_cycles() {
        let src = "def a(x):\n    return b(x)\n\ndef b(x):\n    return a(x)\n\ndef c():\n    return d()\n\nclass K:\n    def m(self):\n        return self.m()\n    def a(self):\n        return a(1)\n\ndef deco(f):\n    c = 1\n    def w(*a):\n        if a:\n            return f(*a)\n    return wraps(f)(w)\n\ndef deco2(f):\n    def w(*a):\n        if a:\n            return f(*a)\n    return w\n";
        let m = run(Lang::Python, src);
        let cog = |n: &str| func(&m, n).cognitive;
        assert_eq!((cog("a"), cog("b"), cog("c")), (1, 1, 0));
        assert_eq!((cog("K.m"), cog("K.a")), (1, 0));
        assert_eq!((cog("deco"), cog("deco.w"), cog("deco2")), (2, 1, 1));
        let m = run(
            Lang::TypeScript,
            "class C { f(n) { return n ? this.f(n - 1) : 0; } }\nconst g = () => g();",
        );
        assert_eq!(func(&m, "C.f").cognitive, 2);
        assert_eq!(func(&m, "g").cognitive, 1);
    }

    #[test]
    fn tokens_keep_names_normalize_literals() {
        let a = run(Lang::Python, "def f(a, b):\n    return a + 1  # x\n");
        let b = run(Lang::Python, "def f(a, b):\n    return a + 99\n");
        let ha: Vec<u32> = a.tokens.iter().map(|t| t.0).collect();
        let hb: Vec<u32> = b.tokens.iter().map(|t| t.0).collect();
        assert_eq!(ha, hb);
        assert_eq!(a.tokens.last().unwrap().1, 2);
        let c = run(Lang::Python, "def g(x, y):\n    return y + 99\n");
        assert_ne!(ha, c.tokens.iter().map(|t| t.0).collect::<Vec<_>>());
    }

    #[test]
    fn deep_nesting_saturates() {
        let n = 100_000;
        let src = format!("function f(){{{}{}}}", "if(a){".repeat(n), "}".repeat(n));
        let m = run(Lang::JavaScript, &src);
        let f = func(&m, "f");
        assert_eq!(f.cognitive, u32::MAX);
        assert_eq!(f.ccn, n as u32 + 1);
    }

    #[test]
    fn ts_this_param_not_counted() {
        let m = run(
            Lang::TypeScript,
            "function f(this: Window, a: number, b?: string) { return a; }",
        );
        assert_eq!(func(&m, "f").params, 2);
    }

    #[test]
    fn python_nested_cognitive_reaches_every_enclosing_function() {
        let src = "def a():\n    def b():\n        def c():\n            if x:\n                pass\n        c()\n    b()\n";
        let m = run(Lang::Python, src);
        let cog = |n: &str| func(&m, n).cognitive;
        assert_eq!((cog("a"), cog("a.b"), cog("a.b.c")), (3, 2, 1));
    }

    #[test]
    #[ignore]
    fn validate_dump() {
        use rayon::prelude::*;
        let Ok(list) = std::env::var("TRACKIT_VALIDATE_LIST") else {
            return;
        };
        let root = std::env::var("TRACKIT_VALIDATE_ROOT").unwrap();
        let paths: Vec<String> = std::fs::read_to_string(list)
            .unwrap()
            .lines()
            .map(String::from)
            .collect();
        let srcs: Vec<(String, Vec<u8>)> = paths
            .iter()
            .map(|p| (p.clone(), std::fs::read(format!("{root}/{p}")).unwrap()))
            .collect();
        let go = |(p, s): &(String, Vec<u8>)| analyze(p, detect(p).unwrap(), s, true).unwrap();
        let best = |f: &dyn Fn()| {
            (0..3)
                .map(|_| {
                    let t = std::time::Instant::now();
                    f();
                    t.elapsed()
                })
                .min()
                .unwrap()
        };
        let single: Vec<FileMetrics> = srcs.iter().map(go).collect();
        let parse = best(&|| {
            for (p, s) in &srcs {
                PARSERS.with(|ps| {
                    let mut ps = ps.borrow_mut();
                    let slot = &mut ps[detect(p).unwrap() as usize];
                    std::hint::black_box(slot.as_mut().unwrap().parse(s, None));
                });
            }
        });
        let single_t = best(&|| {
            std::hint::black_box(srcs.iter().map(go).collect::<Vec<_>>());
        });
        let par_t = best(&|| {
            std::hint::black_box(srcs.par_iter().map(go).collect::<Vec<_>>());
        });
        let par: Vec<FileMetrics> = srcs.par_iter().map(go).collect();
        let bytes: usize = srcs.iter().map(|s| s.1.len()).sum();
        eprintln!(
            "files={} bytes={bytes} parse_only={parse:?} single={single_t:?} rayon={par_t:?}",
            srcs.len()
        );
        assert_eq!(single.len(), par.len());
        let mut out = String::new();
        for m in &single {
            for f in &m.functions {
                out += &format!(
                    "{},{},{},{},{},{},{},{},{}\n",
                    m.path,
                    f.start_line,
                    f.end_line,
                    f.ccn,
                    f.cognitive,
                    f.nloc,
                    f.params,
                    f.max_nesting,
                    f.name
                );
            }
        }
        std::fs::write(std::env::var("TRACKIT_VALIDATE_OUT").unwrap(), out).unwrap();
    }

    fn smells(f: &FunctionMetrics) -> (u32, u32, u32) {
        (f.bumps, f.cond_ops, f.distinct_names)
    }

    #[test]
    fn python_smells() {
        let src = r#"
def bumpy(x, y):
    if x:
        if y:
            pass
    for i in x:
        while i:
            pass
    if y:
        pass
    if x and y or not x and z:
        pass

def chain(a):
    if a:
        if a:
            pass
    elif a:
        if a:
            pass
    else:
        if a:
            pass

def conds(a, b, c):
    y = 1 if a and b else 2
    while a or b or c:
        pass
    return a and b and c and a
"#;
        let m = run(Lang::Python, src);
        assert_eq!(smells(func(&m, "bumpy")), (2, 3, 5));
        assert_eq!(smells(func(&m, "chain")), (1, 0, 2));
        assert_eq!(smells(func(&m, "conds")), (0, 2, 5));
    }

    #[test]
    fn ts_smells() {
        let src = r#"
function t(a: number, b: number) {
  if (a > 1 && b > 2 || a < 0) {
    for (const x of [a]) { if (x) { a++; } }
  } else if (b) {
    while (b) { if (a) { b--; } }
  }
  for (;;) { if (a) { if (b) { break; } } }
  const z = a ?? b;
  if (a ?? b) {}
  return a > b ? (a && b) : 0;
}
"#;
        let m = run(Lang::TypeScript, src);
        assert_eq!(smells(func(&m, "t")), (2, 2, 5));
    }

    #[test]
    fn rust_smells() {
        let src = r#"
fn r(a: i32, b: i32) -> i32 {
    if a > 0 && b > 0 {
        if b > 1 { return 1; }
    }
    match a {
        1 => { if b > 0 { if a > 0 { return 2; } } }
        _ => {}
    }
    while a > 0 || b > 0 || a < b { }
    0
}
"#;
        let m = run(Lang::Rust, src);
        assert_eq!(smells(func(&m, "r")), (2, 2, 3));
    }

    fn clock(f: &FunctionMetrics) -> (u32, u32) {
        (f.sleeps, f.clock_reads)
    }

    #[test]
    fn python_real_clock() {
        let src = r#"
import time as t
from time import sleep, monotonic as mono
from datetime import datetime
import asyncio

def test_a():
    t.sleep(1)
    sleep(0.5)
    sleep(0)
    asyncio.sleep(0)
    start = mono()
    time.time()
    datetime.now()
    x.sleep(1)

@freeze_time("2020-01-01")
def test_frozen():
    datetime.now()

def test_fixture(freezer):
    time.time()

def test_inner():
    def helper():
        time.sleep(2)
    helper()

def test_with():
    with freeze_time("2020"):
        datetime.now()
"#;
        let m = run(Lang::Python, src);
        assert_eq!(clock(func(&m, "test_a")), (2, 3));
        assert_eq!(clock(func(&m, "test_frozen")), (0, 0));
        assert_eq!(clock(func(&m, "test_fixture")), (0, 0));
        assert_eq!(clock(func(&m, "test_inner")), (1, 0));
        assert_eq!(clock(func(&m, "test_inner.helper")), (1, 0));
        assert_eq!(clock(func(&m, "test_with")), (0, 0));
    }

    #[test]
    fn ts_real_clock() {
        let src = r#"
function f() {
  setTimeout(() => {}, 100);
  setTimeout(() => {});
  window.setTimeout(g, 0);
  const d = new Date();
  const e = new Date(5);
  Date.now();
  performance.now();
}
"#;
        assert_eq!(clock(func(&run(Lang::TypeScript, src), "f")), (1, 3));
        let faked = format!("beforeEach(() => vi.useFakeTimers());\n{src}");
        assert_eq!(clock(func(&run(Lang::TypeScript, &faked), "f")), (0, 0));
    }

    #[test]
    fn rust_real_clock() {
        let src = r#"
use std::time::{Duration, Instant};
fn t() {
    std::thread::sleep(Duration::from_millis(5));
    thread::sleep(Duration::ZERO);
    let s = Instant::now();
    tokio::time::sleep(Duration::from_secs(1));
    SystemTime::now();
    sleep(Duration::from_secs(1));
}
"#;
        assert_eq!(clock(func(&run(Lang::Rust, src), "t")), (2, 2));
        let bare = format!("use std::thread::sleep;\n{src}");
        assert_eq!(clock(func(&run(Lang::Rust, &bare), "t")), (3, 2));
    }
}
