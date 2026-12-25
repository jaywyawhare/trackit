use super::*;

pub(crate) static SPEC: Spec = Spec {
    language: tree_sitter_erlang::LANGUAGE,
    roles: &[
        ("comment", Role::Comment),
        ("atom", Role::Ident),
        ("var", Role::Ident),
        ("integer", Role::Lit),
        ("float", Role::Lit),
        ("char", Role::Lit),
        ("string", Role::Lit),
        ("function_clause", Role::Func),
        ("anonymous_fun", Role::Lambda),
        ("fun_clause", Role::Arm),
        ("case_expr", Role::Switch),
        ("if_expr", Role::Switch),
        ("receive_expr", Role::Switch),
        ("maybe_expr", Role::Switch),
        ("cr_clause", Role::Arm),
        ("if_clause", Role::Arm),
        ("catch_clause", Role::Catch),
        ("call", Role::Call),
    ],
    unnamed: &[],
    ccn: &["when", "andalso", "orelse", "and", "or", "?="],
    bool_ops: &[],
    fields: &[("function", "expr"), ("arguments", "args")],
    comment: PERCENT,
    clock: &[
        ("timer:sleep", Kind::Sleep),
        ("erlang:system_time", Kind::Read),
        ("erlang:monotonic_time", Kind::Read),
        ("erlang:timestamp", Kind::Read),
        ("os:timestamp", Kind::Read),
        ("os:system_time", Kind::Read),
        ("calendar:universal_time", Kind::Read),
        ("calendar:local_time", Kind::Read),
    ],
    fake: &[],
    imports: Some(imports),
    hooks: Hooks {
        visit: Some(visit),
        hooked: &[
            "function_clause",
            "binary_op_expr",
            "catch_clause",
            "receive_after",
            "guard_clause",
            "generator",
            "b_generator",
            "map_generator",
            "lc_or_zc_expr",
        ],
        sig: Some(sig),
        nests: Some(nests),
        callee: Some(callee),
        module: Some(module),
        merge_clauses: true,
        exact_imports: false,
        ..FUNCTIONAL
    },
};

fn operator<'a>(n: Node, src: &'a [u8]) -> Option<&'a str> {
    if n.kind() != "binary_op_expr" {
        return None;
    }
    let o = text(n.child(1)?, src);
    matches!(o, "andalso" | "orelse" | "and" | "or").then_some(o)
}

fn visit(n: Node, _: Role, up: Option<Node>, src: &[u8]) -> Visit {
    match n.kind() {
        "function_clause" if kind_of(up) != "fun_decl" => role(Role::Arm),
        "binary_op_expr" => Visit {
            cog: operator(n, src).and_then(|o| sequence(n, o, operator, src)),
            ..Default::default()
        },
        "catch_clause" | "receive_after" => decision(None),
        "guard_clause"
            if n.prev_named_sibling()
                .is_some_and(|p| p.kind() == "guard_clause") =>
        {
            decision(None)
        }
        "generator" | "b_generator" | "map_generator" => decision(Some(true)),
        "lc_or_zc_expr"
            if n.named_child(0)
                .is_some_and(|c| !c.kind().ends_with("generator")) =>
        {
            decision(None)
        }
        _ => Visit::default(),
    }
}

fn sig<'t>(n: Node<'t>, _: &[u8]) -> Option<Sig<'t>> {
    let params = n.child_by_field_name("args").map_or(0, named_count);
    Some(Sig::new(n, n.child_by_field_name("name"), params))
}

fn nests(_: Node, role: Role, c: Node) -> Option<bool> {
    Some(match role {
        Role::Switch => matches!(c.kind(), "cr_clause" | "if_clause" | "receive_after"),
        Role::Lambda => c.kind() == "fun_clause",
        Role::Catch => c.kind() == "clause_body",
        _ => false,
    })
}

/// `f(..)` or, inside a `remote`, `m:f(..)`.
fn callee<'t, 'a>(n: Node<'t>, src: &'a [u8]) -> Option<Callee<'t, 'a>> {
    let args = n.child_by_field_name("args")?;
    let from = n.parent().filter(|p| p.kind() == "remote").unwrap_or(n);
    let f = n.child_by_field_name("expr")?;
    callee_span(src, from.start_byte(), f.end_byte(), Some(args))
}

fn module(root: Node, src: &[u8]) -> Option<String> {
    let m = child_of(root, "module_attribute")?;
    Some(text(m.child_by_field_name("name")?, src).to_string())
}

/// `-include`, `-include_lib`, `-behaviour`, `-import` and the modules of remote calls (once each).
fn imports(tree: &Tree, src: &[u8]) -> Vec<Import> {
    let mut out: Vec<Import> = Vec::new();
    let own = module(tree.root_node(), src);
    let mut seen = std::collections::HashSet::new();
    each(tree, |n| {
        let target = match n.kind() {
            "pp_include" | "pp_include_lib" => n.child_by_field_name("file"),
            "behaviour_attribute" => n.child_by_field_name("name"),
            "import_attribute" => n.child_by_field_name("module"),
            "remote_module" => n
                .child_by_field_name("module")
                .filter(|m| m.kind() == "atom"),
            _ => None,
        };
        let Some(t) = target else {
            return;
        };
        let spec = text(t, src).trim_matches(['"', '\'']);
        if own.as_deref() != Some(spec) && seen.insert(spec) {
            out.push(import(spec, line(n)));
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use crate::langs::test::*;
    use crate::model::Lang;

    const SRC: &str = r#"-module(foo).
-include("x.hrl").
-behaviour(gen_server).
%% comment
f(0) -> ok;
f(N) when is_integer(N), N > 0 orelse N < -1 ->
    case N of
        1 -> a;
        M when M > 2 andalso M < 9 andalso true -> b;
        _ -> if N > 0 -> a; true -> b end
    end.

g(X) ->
    receive
        a -> 1;
        b -> 2
    after 10 -> 3
    end,
    try h(X) of
        ok -> ok
    catch
        error:E -> E;
        _:_ -> x
    end,
    lists:map(fun(1) -> a; (_) -> b end, [Z || Z <- X, Z > 1]).

t() ->
    timer:sleep(10),
    erlang:system_time(),
    os:timestamp().
"#;

    #[test]
    fn metrics() {
        let m = file("foo.erl", Lang::Erlang, SRC);
        assert_eq!(scores(&m, "foo.f"), (10, 6, 1, 2));
        assert_eq!(scores(&m, "foo.g"), (8, 4, 1, 1));
        let t = func(&m, "foo.t");
        assert_eq!((t.sleeps, t.clock_reads, t.ccn), (1, 2, 1));
        assert_eq!(m.lines.comment, 1);
    }

    #[test]
    fn imports_and_suppression() {
        let m = file("foo.erl", Lang::Erlang, SRC);
        assert_eq!(
            specs(&m),
            ["x.hrl", "gen_server", "lists", "timer", "erlang", "os"]
        );
        ignores("foo.erl", "%%");
    }
}
