use super::*;

pub(crate) static SPEC: Spec = Spec {
    language: tree_sitter_fsharp::LANGUAGE_FSHARP,
    roles: &[
        ("line_comment", Role::Comment),
        ("block_comment", Role::Comment),
        ("xml_doc", Role::Comment),
        ("identifier", Role::Ident),
        ("int", Role::Lit),
        ("float", Role::Lit),
        ("char", Role::Lit),
        ("string", Role::Lit),
        ("verbatim_string", Role::Lit),
        ("triple_quoted_string", Role::Lit),
        ("fun_expression", Role::Lambda),
        ("function_expression", Role::Switch),
        ("if_expression", Role::If),
        ("elif_expression", Role::Elif),
        ("match_expression", Role::Switch),
        ("rule", Role::Arm),
        ("for_expression", Role::Loop),
        ("while_expression", Role::Loop),
        ("application_expression", Role::Call),
        ("type_definition", Role::Class),
        ("module_defn", Role::Class),
        ("named_module", Role::Class),
    ],
    unnamed: &[],
    ccn: &["if", "elif", "for", "while", "when"],
    bool_ops: &[],
    fields: &[],
    comment: Comment {
        line: &["//"],
        block: &["/*", "(*"],
        preamble: &["[<"],
    },
    clock: &[
        ("Thread.Sleep", Kind::Sleep),
        ("Async.Sleep", Kind::Sleep),
        ("Task.Delay", Kind::Sleep),
        ("DateTime.Now", Kind::Read),
        ("DateTime.UtcNow", Kind::Read),
        ("DateTime.Today", Kind::Read),
        ("DateTimeOffset.Now", Kind::Read),
        ("DateTimeOffset.UtcNow", Kind::Read),
        ("Stopwatch.GetTimestamp", Kind::Read),
    ],
    fake: &["FakeTimeProvider", "TestScheduler"],
    imports: Some(imports),
    hooks: Hooks {
        visit: Some(visit),
        hooked: &[
            "function_or_value_defn",
            "method_or_prop_defn",
            "fun_expression",
            "rule",
            "else",
            "infix_op",
            "long_identifier",
        ],
        sig: Some(sig),
        nests: Some(nests),
        callee: Some(callee),
        exact_imports: false,
        ..FUNCTIONAL
    },
};

fn operator<'a>(n: Node, src: &'a [u8]) -> Option<&'a str> {
    if n.kind() != "infix_expression" {
        return None;
    }
    let o = text(child_of(n, "infix_op")?, src);
    matches!(o, "&&" | "||").then_some(o)
}

fn lambda_body(defn: Node) -> Option<Node> {
    defn.child_by_field_name("body")
        .filter(|b| matches!(b.kind(), "fun_expression" | "function_expression"))
}

fn visit(n: Node, _: Role, up: Option<Node>, src: &[u8]) -> Visit {
    match n.kind() {
        "function_or_value_defn"
            if child_of(n, "function_declaration_left").is_some() || lambda_body(n).is_some() =>
        {
            role(Role::Func)
        }
        "method_or_prop_defn" if n.child_by_field_name("args").is_some() => role(Role::Func),
        "fun_expression"
            if up.is_some_and(|p| {
                p.kind() == "function_or_value_defn" && lambda_body(p) == Some(n)
            }) =>
        {
            role(Role::None)
        }
        "rule"
            if up
                .and_then(|r| r.parent())
                .is_some_and(|t| t.kind() == "try_expression") =>
        {
            Visit {
                role: Some(Role::Catch),
                ccn: true,
                ..Default::default()
            }
        }
        "else" => Visit {
            cog: Some(false),
            ..Default::default()
        },
        "infix_op" if matches!(text(n, src), "&&" | "||") => {
            let Some(e) = up else {
                return Visit::default();
            };
            decision(sequence(e, text(n, src), operator, src))
        }
        "long_identifier" if kind_of(up) != "application_expression" => {
            let t = text(n, src).as_bytes();
            if SPEC.clock_kind(t) == Some(Kind::Read) {
                role(Role::Call)
            } else {
                Visit::default()
            }
        }
        _ => Visit::default(),
    }
}

/// The name a declaration introduces, past `private`, `inline` and attributes.
fn defined(left: Node) -> Option<Node> {
    named(left)
        .find(|k| !matches!(k.kind(), "access_modifier" | "attributes"))
        .filter(|k| k.kind() != "argument_patterns")
}

/// Parameters of a member: the items of its parenthesized pattern, none for `()`.
fn arity(args: Node) -> u32 {
    match args.kind() {
        "const" => 0,
        "paren_pattern" => args.named_child(0).map_or(0, |p| match p.kind() {
            "repeat_pattern" | "tuple_pattern" => named_count(p),
            _ => 1,
        }),
        _ => 1,
    }
}

fn sig<'t>(n: Node<'t>, _: &[u8]) -> Option<Sig<'t>> {
    let sig = |name, params| Some(Sig::new(n, name, params));
    match n.kind() {
        "function_or_value_defn" => match child_of(n, "function_declaration_left") {
            Some(l) => {
                let args = child_of(l, "argument_patterns");
                let params = args.map_or(0, |a| {
                    named(a)
                        .map(|k| match k.kind() {
                            "const" => 0,
                            "repeat_pattern" => named_count(k),
                            _ => 1,
                        })
                        .sum()
                });
                sig(defined(l), params)
            }
            None => sig(
                child_of(n, "value_declaration_left").and_then(defined),
                lambda_body(n).map_or(0, |b| {
                    child_of(b, "argument_patterns").map_or(1, named_count)
                }),
            ),
        },
        "method_or_prop_defn" => {
            let name = n.child_by_field_name("name").map(|p| {
                p.child_by_field_name("method")
                    .or(p.named_child(0))
                    .unwrap_or(p)
            });
            let mut c = n.walk();
            let args = n.children_by_field_name("args", &mut c);
            sig(name, args.map(arity).sum())
        }
        "type_definition" => sig(
            n.named_child(0)
                .and_then(|d| child_of(d, "type_name"))
                .and_then(|t| t.child_by_field_name("type_name")),
            0,
        ),
        _ => sig(
            n.child_by_field_name("name")
                .or_else(|| child_of(n, "identifier")),
            0,
        ),
    }
}

fn nests(p: Node, role: Role, c: Node) -> Option<bool> {
    let after = |word: &str| c.prev_sibling().is_some_and(|s| s.kind() == word);
    Some(match role {
        Role::If => after("then") || (after("else") && c.kind() != "if_expression"),
        Role::Elif => after("then"),
        Role::Switch => matches!(c.kind(), "rules" | "rule"),
        Role::Loop => after("do"),
        Role::Lambda => after("->"),
        Role::Catch => is_field(p, "block", c),
        _ => false,
    })
}

fn callee<'t, 'a>(n: Node<'t>, src: &'a [u8]) -> Option<Callee<'t, 'a>> {
    if n.kind() != "application_expression" {
        return callee_span(src, n.start_byte(), n.end_byte(), None);
    }
    let f = n.named_child(0)?;
    callee_span(src, f.start_byte(), f.end_byte(), n.named_child(1))
}

/// `open A.B`. The .NET and F# libraries are reported by their root only.
fn imports(tree: &Tree, src: &[u8]) -> Vec<Import> {
    let mut out = Vec::new();
    each(tree, |n| {
        if n.kind() != "import_decl" {
            return;
        }
        let Some(m) = n.named_child(0) else {
            return;
        };
        let spec = slashed(text(m, src));
        let root = spec.split('/').next().unwrap_or("");
        let spec = match root {
            "System" | "Microsoft" | "FSharp" => root,
            _ => &spec,
        };
        out.push(import(spec, line(n)));
    });
    out
}

#[cfg(test)]
mod tests {
    use crate::langs::test::*;
    use crate::model::Lang;

    const SRC: &str = r#"module Foo
open System.IO
open Paket.Domain
// comment
(* block *)
let rec f (x: int) y =
    match x with
    | 1 when y > 0 && x < 3 && y < 9 -> 1
    | 2 -> if y then 2 elif x then 3 else 4
    | _ -> 3

let v = 1
let g = fun a b -> a
let private h (a, b: int) c = a

type T() =
    member this.M(x, y) = x
    member _.P = 1
    static member Q () =
        try
            for i in 0 .. 10 do
                Thread.Sleep(10)
            let n = DateTime.Now
            ()
        with
        | :? System.Exception -> ()
        | _ -> ()
"#;

    #[test]
    fn metrics() {
        let m = file("a.fs", Lang::FSharp, SRC);
        assert_eq!(scores(&m, "Foo.f"), (8, 6, 2, 2));
        assert_eq!(scores(&m, "Foo.g"), (1, 0, 2, 0));
        assert_eq!(scores(&m, "Foo.h").2, 3);
        assert_eq!(scores(&m, "Foo.T.M").2, 2);
        assert_eq!(scores(&m, "Foo.T.Q"), (4, 3, 0, 1));
        let q = func(&m, "Foo.T.Q");
        assert_eq!((q.sleeps, q.clock_reads), (1, 1));
        assert_eq!(m.functions.len(), 5);
        assert_eq!(m.lines.comment, 2);
    }

    #[test]
    fn imports_and_suppression() {
        let m = file("a.fs", Lang::FSharp, SRC);
        assert_eq!(specs(&m), ["System", "Paket/Domain"]);
        ignores("a.fs", "//");
        ignores("a.fs", "(*");
    }
}
