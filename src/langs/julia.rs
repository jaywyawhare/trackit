use super::*;

pub(crate) static SPEC: Spec = Spec {
    language: tree_sitter_julia::LANGUAGE,
    roles: &[
        ("line_comment", Role::Comment),
        ("block_comment", Role::Comment),
        ("identifier", Role::Ident),
        ("integer_literal", Role::Lit),
        ("float_literal", Role::Lit),
        ("boolean_literal", Role::Lit),
        ("character_literal", Role::Lit),
        ("string_literal", Role::Tmpl),
        ("content", Role::StrPart),
        ("escape_sequence", Role::StrPart),
        ("function_definition", Role::Func),
        ("macro_definition", Role::Func),
        ("assignment", Role::Func),
        ("arrow_function_expression", Role::Lambda),
        ("do_clause", Role::Lambda),
        ("module_definition", Role::Class),
        ("if_statement", Role::If),
        ("elseif_clause", Role::Elif),
        ("else_clause", Role::Else),
        ("for_statement", Role::Loop),
        ("while_statement", Role::Loop),
        ("catch_clause", Role::Catch),
        ("ternary_expression", Role::Ternary),
        ("binary_expression", Role::BinOp),
        ("call_expression", Role::Call),
        ("parenthesized_expression", Role::Paren),
    ],
    unnamed: &[],
    ccn: &["if", "elseif", "for", "while", "catch", "?"],
    bool_ops: &[],
    fields: &[],
    comment: Comment {
        line: &["#"],
        block: &["#="],
        preamble: &["@"],
    },
    clock: &[
        ("sleep", Kind::Sleep),
        ("time", Kind::Read),
        ("time_ns", Kind::Read),
        ("now", Kind::Read),
    ],
    fake: &["Mocking.apply", "@patch"],
    imports: Some(imports),
    hooks: Hooks {
        visit: Some(visit),
        slot: Some(slot),
        body: Some(|_| true),
        name: Some(name),
        params: Some(params),
        ops: Ops::Loose,
        operator: Some(operator),
        named_op: Some(named_op),
        callee: Some(callee),
        target: Some(target),
        ..NO_HOOKS
    },
};

/// The call declared by a signature or the left side of a short-form method.
fn declared(mut n: Node) -> Option<Node> {
    loop {
        match n.kind() {
            "call_expression" => return Some(n),
            "where_expression" | "typed_expression" | "signature" => n = n.named_child(0)?,
            _ => return None,
        }
    }
}

fn visit(node: Node, kind: Role, parent: Option<Node>, src: &[u8]) -> Visit {
    let declares = || node.named_child(0).and_then(declared).is_some();
    let boolean =
        || operator(node).is_some_and(|op| matches!(&src[op.byte_range()], b"&&" | b"||"));
    match kind {
        Role::Func if node.kind() == "assignment" && !declares() => role(Role::None),
        Role::BinOp if !boolean() => role(Role::None),
        Role::Else if kind_of(parent) == "try_statement" => role(Role::None),
        _ => Visit::default(),
    }
}

fn operator(node: Node) -> Option<Node> {
    node.named_child(1).filter(|c| c.kind() == "operator")
}

fn named_op(node: Node, _: Ancestors, src: &[u8]) -> Option<u16> {
    if node.kind() != "operator" {
        return None;
    }
    match &src[node.byte_range()] {
        b"&&" => Some(u16::MAX - 10),
        b"||" => Some(u16::MAX - 11),
        _ => None,
    }
}

fn slot(parent: Node, role: Role, child: Node) -> Option<Slot> {
    if !child.is_named() {
        return None;
    }
    let condition = || is_field(parent, "condition", child);
    match role {
        Role::If | Role::Elif => (!condition()
            && !matches!(child.kind(), "elseif_clause" | "else_clause"))
        .then_some(Slot::Consequence),
        Role::Loop => (!condition() && child.kind() != "for_binding").then_some(Slot::Body),
        Role::Catch => Some(Slot::Body),
        Role::Ternary => (parent.named_child(0) != Some(child)).then_some(Slot::Consequence),
        Role::Lambda => (parent.named_child(0) != Some(child) && child.kind() != "argument_list")
            .then_some(Slot::Body),
        _ => None,
    }
}

fn signature_call(node: Node) -> Option<Node> {
    declared(node.named_child(0)?)
}

fn name<'t>(node: Node<'t>, _: &[u8]) -> Option<Option<Node<'t>>> {
    if node.kind() == "module_definition" {
        return None;
    }
    Some(signature_call(node).and_then(|c| c.named_child(0)))
}

fn params(node: Node, _: &[u8]) -> Option<u32> {
    let args = signature_call(node)
        .and_then(|c| c.named_child(1))
        .filter(|a| a.kind() == "argument_list");
    Some(args.map_or(0, named_count))
}

fn callee<'t, 'a>(node: Node<'t>, src: &'a [u8]) -> Option<Callee<'t, 'a>> {
    let f = node.named_child(0)?;
    let first = node
        .named_child(1)
        .and_then(|a| a.named_child(0))
        .map(|a| &src[a.byte_range()]);
    Some((&src[f.byte_range()], Args::First(first)))
}

/// Unqualified calls can recurse; the signature of a method is not a call.
fn target<'t>(node: Node<'t>, up: Ancestors<'t>, _: bool, _: &[u8]) -> Option<(bool, Node<'t>)> {
    let declaration = up
        .into_iter()
        .flatten()
        .find(|p| !matches!(p.kind(), "where_expression" | "typed_expression"))
        .is_some_and(|p| {
            p.kind() == "signature"
                || (p.kind() == "assignment" && p.named_child(0).and_then(declared) == Some(node))
        });
    node.named_child(0)
        .filter(|f| !declaration && f.kind() == "identifier")
        .map(|f| (false, f))
}

/// `include("x.jl")` (as `./x.jl`) and the modules of `using` / `import`.
fn imports(tree: &Tree, src: &[u8]) -> Vec<Import> {
    let mut out = Vec::new();
    each(tree, |n| match n.kind() {
        "using_statement" | "import_statement" => {
            for mut m in named(n) {
                if matches!(m.kind(), "selected_import" | "import_alias") {
                    let Some(first) = m.named_child(0) else {
                        continue;
                    };
                    m = first;
                }
                let module = text(m, src).trim_start_matches('.');
                out.push(import(&module.replace('.', "/"), line(n)));
            }
        }
        "call_expression"
            if n.named_child(0)
                .is_some_and(|f| &src[f.byte_range()] == b"include") =>
        {
            if let Some(s) = n
                .named_child(1)
                .and_then(|a| a.named_child(0))
                .filter(|s| s.kind() == "string_literal" && s.named_child_count() == 1)
                .and_then(|s| s.named_child(0))
            {
                out.push(import(&format!("./{}", text(s, src)), line(n)));
            }
        }
        _ => {}
    });
    out
}

#[cfg(test)]
mod tests {
    use crate::langs::test::*;
    use crate::model::Lang;

    #[test]
    fn branches() {
        let m = file(
            "t.jl",
            Lang::Julia,
            "function f(x::Int, y=1; z=2) where T\n  if x && y || z\n  elseif y\n  else\n  end\n  x > 0 ? 1 : 2\nend\n",
        );
        let f = func(&m, "f");
        assert_eq!(f.params, 3);
        assert_eq!(f.ccn, 6);
        assert_eq!(f.cognitive, 6);
    }

    #[test]
    fn loops_catch_blocks() {
        let m = file(
            "t.jl",
            Lang::Julia,
            "function g(x)\n  for i in x\n    while i\n      try\n        a()\n      catch e\n        if e\n        end\n      end\n    end\n  end\n  map(x) do i\n    i && return 1\n  end\nend\n",
        );
        let f = func(&m, "g");
        assert_eq!(f.ccn, 6);
        assert_eq!(f.cognitive, 11);
        assert_eq!(f.max_nesting, 3);
    }

    #[test]
    fn short_forms_and_recursion() {
        let m = file(
            "t.jl",
            Lang::Julia,
            "g(x) = x + 1\nh(x::T) where T = x\nBase.show(io, x::Foo) = 1\nr(n) = r(n - 1)\ny = f(2)\nmacro m(x) x end\nmodule M\n  k(a, b) = a\nend\n",
        );
        let names: Vec<&str> = m.functions.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["g", "h", "Base.show", "r", "m", "M.k"]);
        assert_eq!(func(&m, "Base.show").params, 2);
        assert_eq!(func(&m, "r").cognitive, 1);
        assert_eq!(func(&m, "g").cognitive, 0);
    }

    #[test]
    fn clock() {
        let m = file(
            "t.jl",
            Lang::Julia,
            "function f()\n  sleep(1)\n  sleep(0)\n  time()\n  Dates.now()\nend\n",
        );
        let f = func(&m, "f");
        assert_eq!((f.sleeps, f.clock_reads), (1, 2));
    }

    #[test]
    fn includes_and_usings() {
        let m = file(
            "t.jl",
            Lang::Julia,
            "include(\"x.jl\")\nusing A, B.C\nimport D: e, f\nusing ..E\n",
        );
        let specs = specs(&m);
        assert_eq!(specs, ["./x.jl", "A", "B/C", "D", "E"]);
    }

    #[test]
    fn ignore_comment() {
        for c in [
            "# trackit-ignore: complexity/ccn why\n",
            "#= trackit-ignore: complexity/ccn why =#\n",
        ] {
            assert_eq!(crate::suppress::parse_inline("t.jl", c.as_bytes()).len(), 1);
        }
    }
}
