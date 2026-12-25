use super::*;

pub(crate) static SPEC: Spec = Spec {
    language: tree_sitter_elm::LANGUAGE,
    roles: &[
        ("line_comment", Role::Comment),
        ("block_comment", Role::Comment),
        ("lower_case_identifier", Role::Ident),
        ("upper_case_identifier", Role::Ident),
        ("number_literal", Role::Lit),
        ("string_constant_expr", Role::Lit),
        ("char_constant_expr", Role::Lit),
        ("anonymous_function_expr", Role::Lambda),
        ("if_else_expr", Role::If),
        ("case_of_expr", Role::Switch),
        ("case_of_branch", Role::Arm),
        ("function_call_expr", Role::Call),
    ],
    unnamed: &[],
    ccn: &["if", "&&", "||"],
    bool_ops: &[],
    fields: &[],
    comment: DASH,
    clock: &[("Process.sleep", Kind::Sleep), ("Time.now", Kind::Read)],
    fake: &[],
    imports: Some(imports),
    hooks: Hooks {
        visit: Some(visit),
        hooked: &[
            "value_declaration",
            "anonymous_function_expr",
            "else",
            "operator",
            "value_expr",
        ],
        sig: Some(sig),
        nests: Some(nests),
        callee: Some(callee),
        module: Some(module),
        ..FUNCTIONAL
    },
};

fn boolean<'a>(part: Node, src: &'a [u8]) -> Option<&'a str> {
    let o = text(part, src);
    (part.kind() == "operator" && matches!(o, "&&" | "||")).then_some(o)
}

fn lambda_body(decl: Node) -> Option<Node> {
    decl.child_by_field_name("body")
        .filter(|b| b.kind() == "anonymous_function_expr")
}

fn params(decl: Node) -> u32 {
    child_of(decl, "function_declaration_left").map_or(0, |l| named_count(l).saturating_sub(1))
}

fn visit(n: Node, _: Role, up: Option<Node>, src: &[u8]) -> Visit {
    match n.kind() {
        "value_declaration"
            if child_of(n, "function_declaration_left").is_some()
                && (kind_of(up) == "file" || params(n) > 0 || lambda_body(n).is_some()) =>
        {
            role(Role::Func)
        }
        "anonymous_function_expr"
            if up.is_some_and(|p| p.kind() == "value_declaration" && lambda_body(p) == Some(n)) =>
        {
            role(Role::None)
        }
        "else" => Visit {
            cog: Some(false),
            ..Default::default()
        },
        "operator" if boolean(n, src).is_some() => {
            let mut p = n.prev_named_sibling();
            while let Some(s) = p {
                if let Some(o) = boolean(s, src) {
                    return Visit {
                        cog: (o != text(n, src)).then_some(false),
                        ..Default::default()
                    };
                }
                p = s.prev_named_sibling();
            }
            Visit {
                cog: Some(false),
                ..Default::default()
            }
        }
        "value_expr"
            if kind_of(up) != "function_call_expr"
                && SPEC.clock_kind(text(n, src).as_bytes()).is_some() =>
        {
            role(Role::Call)
        }
        _ => Visit::default(),
    }
}

fn sig<'t>(n: Node<'t>, _: &[u8]) -> Option<Sig<'t>> {
    let lambda = lambda_body(n).map_or(0, |b| {
        let mut c = b.walk();
        b.children_by_field_name("param", &mut c).count() as u32
    });
    let name = child_of(n, "function_declaration_left").and_then(|l| l.named_child(0));
    Some(Sig::new(n, name, params(n) + lambda))
}

fn nests(p: Node, role: Role, c: Node) -> Option<bool> {
    Some(match role {
        Role::If => {
            c.is_named()
                && c.prev_sibling()
                    .is_some_and(|s| matches!(s.kind(), "then" | "else"))
        }
        Role::Switch => c.kind() == "case_of_branch",
        Role::Lambda => is_field(p, "expr", c),
        _ => false,
    })
}

fn callee<'t, 'a>(n: Node<'t>, src: &'a [u8]) -> Option<Callee<'t, 'a>> {
    match n.child_by_field_name("target") {
        Some(t) => callee_span(
            src,
            t.start_byte(),
            t.end_byte(),
            n.child_by_field_name("arg"),
        ),
        None => callee_span(src, n.start_byte(), n.end_byte(), None),
    }
}

fn module(root: Node, src: &[u8]) -> Option<String> {
    let m = child_of(root, "module_declaration")?;
    Some(text(m.child_by_field_name("name")?, src).to_string())
}

fn imports(tree: &Tree, src: &[u8]) -> Vec<Import> {
    named(tree.root_node())
        .filter(|i| i.kind() == "import_clause")
        .filter_map(|i| {
            let m = i.child_by_field_name("moduleName")?;
            Some(import(&slashed(text(m, src)), line(i)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use crate::langs::test::*;
    use crate::model::Lang;

    const SRC: &str = r#"module Foo.Bar exposing (..)

import A.B as C exposing (d)
import Html

-- comment
{- block -}


f : Int -> Int
f x y =
    case x of
        Just z ->
            if z && y && x || z then
                1

            else if y then
                2

            else
                3

        Nothing ->
            2


g =
    \a b ->
        let
            h c =
                c

            k =
                2
        in
        List.map (\c -> if c then a else b) []


t =
    Time.now
"#;

    #[test]
    fn metrics() {
        let m = file("a.elm", Lang::Elm, SRC);
        assert_eq!(scores(&m, "Foo.Bar.f"), (7, 7, 2, 2));
        assert_eq!(scores(&m, "Foo.Bar.g"), (2, 3, 2, 1));
        assert_eq!(scores(&m, "Foo.Bar.g.h"), (1, 0, 1, 0));
        assert_eq!(func(&m, "Foo.Bar.t").clock_reads, 1);
        assert_eq!(m.functions.len(), 4);
        assert_eq!(m.lines.comment, 2);
    }

    #[test]
    fn imports_and_suppression() {
        let m = file("a.elm", Lang::Elm, SRC);
        assert_eq!(specs(&m), ["A/B", "Html"]);
        ignores("a.elm", "--");
    }
}
