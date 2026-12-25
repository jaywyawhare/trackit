use super::*;

pub(crate) static SPEC: Spec = Spec {
    language: tree_sitter_haskell::LANGUAGE,
    roles: &[
        ("comment", Role::Comment),
        ("haddock", Role::Comment),
        ("variable", Role::Ident),
        ("name", Role::Ident),
        ("constructor", Role::Ident),
        ("module_id", Role::Ident),
        ("integer", Role::Lit),
        ("float", Role::Lit),
        ("char", Role::Lit),
        ("string", Role::Lit),
        ("lambda", Role::Lambda),
        ("case", Role::Switch),
        ("lambda_case", Role::Switch),
        ("multi_way_if", Role::Switch),
        ("alternative", Role::Arm),
        ("conditional", Role::If),
        ("apply", Role::Call),
        ("class", Role::Class),
        ("instance", Role::Class),
    ],
    unnamed: &[],
    ccn: &[],
    bool_ops: &[],
    fields: &[
        ("function", "function"),
        ("arguments", "argument"),
        ("consequence", "then"),
        ("alternative", "else"),
        ("condition", "if"),
    ],
    comment: DASH,
    clock: &[
        ("threadDelay", Kind::Sleep),
        ("getCurrentTime", Kind::Read),
        ("getZonedTime", Kind::Read),
        ("getPOSIXTime", Kind::Read),
        ("getMonotonicTime", Kind::Read),
        ("getMonotonicTimeNSec", Kind::Read),
    ],
    fake: &[],
    imports: Some(imports),
    hooks: Hooks {
        visit: Some(visit),
        hooked: &[
            "function",
            "bind",
            "lambda",
            "lambda_case",
            "conditional",
            "match",
            "guards",
            "generator",
            "boolean",
            "operator",
            "variable",
            "qualified",
        ],
        sig: Some(sig),
        nests: Some(nests),
        callee: Some(callee),
        module: Some(module),
        merge_clauses: true,
        ..FUNCTIONAL
    },
};

fn operator<'a>(n: Node, src: &'a [u8]) -> Option<&'a str> {
    if n.kind() != "infix" {
        return None;
    }
    let o = text(n.child_by_field_name("operator")?, src);
    matches!(o, "&&" | "||").then_some(o)
}

fn top_level(up: Option<Node>) -> bool {
    matches!(
        kind_of(up),
        "declarations" | "class_declarations" | "instance_declarations"
    )
}

/// The lambda a binding is defined as.
fn lambda_of(bind: Node) -> Option<Node> {
    let e = bind
        .child_by_field_name("match")?
        .child_by_field_name("expression")?;
    matches!(e.kind(), "lambda" | "lambda_case").then_some(e)
}

fn guarded(n: Node) -> bool {
    child_of(n, "guards").is_some()
}

fn visit(n: Node, _: Role, up: Option<Node>, src: &[u8]) -> Visit {
    match n.kind() {
        "function" if child_of(n, "match").is_some() => role(Role::Func),
        "bind"
            if n.child_by_field_name("name").is_some()
                && (top_level(up) || lambda_of(n).is_some()) =>
        {
            role(Role::Func)
        }
        "lambda" | "lambda_case"
            if up
                .and_then(|m| m.parent())
                .is_some_and(|b| b.kind() == "bind" && lambda_of(b) == Some(n)) =>
        {
            role(Role::None)
        }
        "conditional" => decision(None),
        "match"
            if guarded(n)
                && kind_of(up) != "multi_way_if"
                && !n
                    .prev_named_sibling()
                    .is_some_and(|p| p.kind() == "match" && guarded(p)) =>
        {
            role(Role::Switch)
        }
        "guards" => {
            let t = text(n, src);
            Visit {
                ccn: !matches!(t, "otherwise" | "True"),
                ..Default::default()
            }
        }
        "generator" => decision(Some(true)),
        "boolean" if kind_of(up) == "qualifiers" => decision(None),
        "operator" if matches!(text(n, src), "&&" | "||") => {
            let Some(e) = up else {
                return Visit::default();
            };
            decision(sequence(e, text(n, src), operator, src))
        }
        "variable" | "qualified" => {
            let t = text(n, src);
            if matches!(t, "when" | "unless") && kind_of(up) == "apply" {
                decision(Some(true))
            } else if kind_of(up) != "apply" && SPEC.clock_kind(t.as_bytes()).is_some() {
                role(Role::Call)
            } else {
                Visit::default()
            }
        }
        _ => Visit::default(),
    }
}

fn sig<'t>(n: Node<'t>, _: &[u8]) -> Option<Sig<'t>> {
    let sig = |name, params| Some(Sig::new(n, name, params));
    match n.kind() {
        "bind" => sig(
            n.child_by_field_name("name"),
            lambda_of(n)
                .and_then(|l| child_of(l, "patterns"))
                .map_or(0, named_count),
        ),
        "function" => match child_of(n, "infix") {
            Some(i) => sig(i.child_by_field_name("operator"), 2),
            None => sig(
                n.child_by_field_name("name"),
                n.child_by_field_name("patterns").map_or(0, named_count),
            ),
        },
        _ => sig(n.child_by_field_name("name"), 0),
    }
}

fn nests(p: Node, role: Role, c: Node) -> Option<bool> {
    Some(match role {
        Role::If => is_field(p, "then", c) || (is_field(p, "else", c) && c.kind() != "conditional"),
        Role::Switch if p.kind() == "match" => is_field(p, "expression", c),
        Role::Switch => matches!(c.kind(), "alternatives" | "match"),
        Role::Lambda => is_field(p, "expression", c),
        _ => false,
    })
}

fn callee<'t, 'a>(n: Node<'t>, src: &'a [u8]) -> Option<Callee<'t, 'a>> {
    if n.kind() != "apply" {
        return callee_span(src, n.start_byte(), n.end_byte(), None);
    }
    let f = n.child_by_field_name("function")?;
    let args = n.child_by_field_name("argument");
    callee_span(src, f.start_byte(), f.end_byte(), args)
}

fn module(root: Node, src: &[u8]) -> Option<String> {
    let m = child_of(root, "header")?.child_by_field_name("module")?;
    Some(text(m, src).to_string())
}

fn imports(tree: &Tree, src: &[u8]) -> Vec<Import> {
    child_of(tree.root_node(), "imports").map_or_else(Vec::new, |list| {
        named(list)
            .filter_map(|i| {
                Some(import(
                    &slashed(text(i.child_by_field_name("module")?, src)),
                    line(i),
                ))
            })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use crate::langs::test::*;
    use crate::model::Lang;

    const SRC: &str = r#"module Foo.Bar where
import qualified Data.Map as M
import A.B (c)
-- comment
{- block -}
f :: Int -> Int -> Bool
f 0 _ = True
f n m
  | n > 0 && m > 0 && n < m = False
  | otherwise = True

g x = case x of
  Just y | y > 1 -> 1
  Nothing -> 2
  _ -> if x then 1 else if x || False then 2 else 3

h = \a b -> when (a && b) $ print [z | z <- a, z > 1]

(<+>) a b = go a
  where go 0 = 1
        go k = go (k - 1)

t = do
  threadDelay 10
  now <- getCurrentTime
  pure now
"#;

    #[test]
    fn metrics() {
        let m = file("a.hs", Lang::Haskell, SRC);
        assert_eq!(scores(&m, "Foo.Bar.f"), (5, 3, 2, 1));
        assert_eq!(scores(&m, "Foo.Bar.g"), (7, 8, 1, 2));
        assert_eq!(scores(&m, "Foo.Bar.h"), (5, 3, 2, 0));
        assert_eq!(scores(&m, "Foo.Bar.(<+>)").2, 2);
        assert_eq!(scores(&m, "Foo.Bar.(<+>).go"), (2, 2, 1, 0));
        let t = func(&m, "Foo.Bar.t");
        assert_eq!((t.sleeps, t.clock_reads), (1, 1));
        assert_eq!(m.functions.len(), 6);
        assert_eq!(m.lines.comment, 2);
    }

    #[test]
    fn imports_and_suppression() {
        let m = file("a.hs", Lang::Haskell, SRC);
        assert_eq!(specs(&m), ["Data/Map", "A/B"]);
        ignores("a.hs", "--");
    }
}
