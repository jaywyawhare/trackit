use super::*;

pub(crate) static SPEC: Spec = Spec {
    language: tree_sitter_ocaml::LANGUAGE_OCAML,
    roles: &[
        ("comment", Role::Comment),
        ("value_name", Role::Ident),
        ("value_pattern", Role::Ident),
        ("module_name", Role::Ident),
        ("type_constructor", Role::Ident),
        ("constructor_name", Role::Ident),
        ("field_name", Role::Ident),
        ("method_name", Role::Ident),
        ("class_name", Role::Ident),
        ("number", Role::Lit),
        ("signed_number", Role::Lit),
        ("character", Role::Lit),
        ("string_content", Role::Lit),
        ("quoted_string_content", Role::Lit),
        ("fun_expression", Role::Lambda),
        ("function_expression", Role::Switch),
        ("if_expression", Role::If),
        ("else_clause", Role::Else),
        ("match_expression", Role::Switch),
        ("match_case", Role::Arm),
        ("for_expression", Role::Loop),
        ("while_expression", Role::Loop),
        ("application_expression", Role::Call),
        ("module_definition", Role::Class),
        ("class_definition", Role::Class),
    ],
    unnamed: &[],
    ccn: &["if", "for", "while", "when", "&&", "||", "&", "or"],
    bool_ops: &[],
    fields: &[("function", "function"), ("arguments", "argument")],
    comment: ML,
    clock: &[
        ("Unix.sleep", Kind::Sleep),
        ("Unix.sleepf", Kind::Sleep),
        ("Thread.delay", Kind::Sleep),
        ("Lwt_unix.sleep", Kind::Sleep),
        ("Unix.time", Kind::Read),
        ("Unix.gettimeofday", Kind::Read),
        ("Sys.time", Kind::Read),
    ],
    fake: &[],
    imports: Some(imports),
    hooks: Hooks {
        visit: Some(visit),
        hooked: &[
            "let_binding",
            "method_definition",
            "fun_expression",
            "match_case",
            "infix_expression",
        ],
        sig: Some(sig),
        nests: Some(nests),
        callee: Some(callee),
        ..FUNCTIONAL
    },
};

fn operator<'a>(n: Node, src: &'a [u8]) -> Option<&'a str> {
    if n.kind() != "infix_expression" {
        return None;
    }
    let o = text(n.child_by_field_name("operator")?, src);
    matches!(o, "&&" | "||" | "&" | "or").then_some(o)
}

fn function_body(n: Node) -> Option<Node> {
    n.child_by_field_name("body")
        .filter(|b| matches!(b.kind(), "fun_expression" | "function_expression"))
}

fn is_function(binding: Node) -> bool {
    child_of(binding, "parameter").is_some() || function_body(binding).is_some()
}

/// The `fun` or `function` a named function is defined as, not a lambda of its own.
fn is_definition(n: Node, up: Option<Node>) -> bool {
    up.is_some_and(|p| p.kind() == "let_binding" && function_body(p) == Some(n))
}

fn visit(n: Node, _: Role, up: Option<Node>, src: &[u8]) -> Visit {
    match n.kind() {
        "let_binding" if is_function(n) => role(Role::Func),
        "method_definition" if n.child_by_field_name("body").is_some() => role(Role::Func),
        "fun_expression" if is_definition(n, up) => role(Role::None),
        "match_case" if kind_of(up) == "try_expression" => Visit {
            role: Some(Role::Catch),
            ccn: true,
            ..Default::default()
        },
        "infix_expression" => Visit {
            cog: operator(n, src).and_then(|o| sequence(n, o, operator, src)),
            ..Default::default()
        },
        _ => Visit::default(),
    }
}

fn sig<'t>(n: Node<'t>, _: &[u8]) -> Option<Sig<'t>> {
    let params = |n| count_kind(n, "parameter");
    let sig = |name, params| Some(Sig::new(n, name, params));
    match n.kind() {
        "let_binding" => {
            let lambda = function_body(n).map_or(0, |b| match b.kind() {
                "function_expression" => 1,
                _ => params(b),
            });
            sig(n.child_by_field_name("pattern"), params(n) + lambda)
        }
        "method_definition" => sig(child_of(n, "method_name"), params(n)),
        "module_definition" => sig(
            child_of(n, "module_binding").and_then(|b| child_of(b, "module_name")),
            0,
        ),
        _ => sig(
            child_of(n, "class_binding").and_then(|b| child_of(b, "class_name")),
            0,
        ),
    }
}

fn nests(p: Node, role: Role, c: Node) -> Option<bool> {
    Some(match role {
        Role::If => c.kind() == "then_clause",
        Role::Else => c.kind() != "if_expression",
        Role::Switch => c.kind() == "match_case",
        Role::Loop => c.kind() == "do_clause",
        Role::Lambda | Role::Catch => is_field(p, "body", c),
        _ => false,
    })
}

fn callee<'t, 'a>(n: Node<'t>, src: &'a [u8]) -> Option<Callee<'t, 'a>> {
    let f = n.child_by_field_name("function")?;
    let args = n.child_by_field_name("argument");
    callee_span(src, f.start_byte(), f.end_byte(), args)
}

/// `open`, `include` and `module X = A.B`. A file is the module of its capitalized name.
fn imports(tree: &Tree, src: &[u8]) -> Vec<Import> {
    let mut out = Vec::new();
    each(tree, |n| {
        let module = match n.kind() {
            "open_module" | "include_module" => n.child_by_field_name("module"),
            "module_binding" => n.child_by_field_name("body"),
            _ => None,
        };
        let Some(m) = module.filter(|m| m.kind() == "module_path") else {
            return;
        };
        let spec = slashed(text(m, src))
            .split('/')
            .map(|s| {
                let mut c = s.chars();
                c.next()
                    .map_or_else(String::new, |f| f.to_lowercase().chain(c).collect())
            })
            .collect::<Vec<_>>()
            .join("/");
        out.push(import(&spec, line(n)));
    });
    out
}

#[cfg(test)]
mod tests {
    use crate::langs::test::*;
    use crate::model::Lang;

    const SRC: &str = r#"open Foo.Bar
include Baz
module M = Qux.Make_x
(* comment *)
let rec f x y =
  match x with
  | Some z when z > 0 && y && x -> 1
  | None -> if y then 2 else if x then 3 else 4
  | _ -> 3

let g = function 1 -> 2 | 2 -> 3 | _ -> 4
let h = fun a b -> List.map (fun c -> if c then a else b) []
let v = 1

module N = struct
  let t () =
    try
      for i = 0 to 1 do Unix.sleep 1 done;
      while false do ignore (Unix.time ()) done
    with
    | Not_found -> ()
    | _ -> ()
end
"#;

    #[test]
    fn metrics() {
        let m = file("a.ml", Lang::OCaml, SRC);
        assert_eq!(scores(&m, "f"), (8, 6, 2, 2));
        assert_eq!(scores(&m, "g"), (3, 1, 1, 1));
        assert_eq!(scores(&m, "h"), (2, 3, 2, 1));
        assert_eq!(scores(&m, "N.t"), (5, 4, 1, 1));
        let t = func(&m, "N.t");
        assert_eq!((t.sleeps, t.clock_reads), (1, 1));
        assert_eq!(m.functions.len(), 4);
        assert_eq!(m.lines.comment, 1);
    }

    #[test]
    fn imports_and_suppression() {
        let m = file("a.ml", Lang::OCaml, SRC);
        assert_eq!(specs(&m), ["foo/bar", "baz", "qux/make_x"]);
        ignores("a.ml", "(*");
    }
}
