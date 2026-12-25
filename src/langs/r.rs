use super::*;

pub(crate) static SPEC: Spec = Spec {
    language: tree_sitter_r::LANGUAGE,
    roles: &[
        ("comment", Role::Comment),
        ("identifier", Role::Ident),
        ("float", Role::Lit),
        ("integer", Role::Lit),
        ("complex", Role::Lit),
        ("string", Role::Lit),
        ("true", Role::Lit),
        ("false", Role::Lit),
        ("null", Role::Lit),
        ("na", Role::Lit),
        ("inf", Role::Lit),
        ("nan", Role::Lit),
        ("function_definition", Role::Func),
        ("if_statement", Role::If),
        ("for_statement", Role::Loop),
        ("while_statement", Role::Loop),
        ("repeat_statement", Role::Loop),
        ("binary_operator", Role::BinOp),
        ("call", Role::Call),
        ("argument", Role::Catch),
        ("parenthesized_expression", Role::Paren),
        ("braced_expression", Role::Block),
    ],
    unnamed: &[],
    ccn: &["if", "for", "while", "repeat", "&&", "||"],
    bool_ops: &["&&", "||"],
    fields: &[],
    comment: HASH,
    clock: &[
        ("Sys.sleep", Kind::Sleep),
        ("Sys.time", Kind::Read),
        ("Sys.Date", Kind::Read),
        ("proc.time", Kind::Read),
    ],
    fake: &[
        "local_mocked_bindings",
        "with_mocked_bindings",
        "local_fake_clock",
    ],
    imports: Some(imports),
    hooks: Hooks {
        visit: Some(visit),
        slot: Some(slot),
        name: Some(name),
        params: Some(params),
        ops: Ops::Loose,
        named_op: Some(named_op),
        ..NO_HOOKS
    },
};

fn called<'s>(call: Node, src: &'s [u8]) -> &'s [u8] {
    call.child_by_field_name("function")
        .map_or(b"", |f| &src[f.byte_range()])
}

/// `switch(..)` is a switch; `error = function(e) ..` given to `tryCatch` is a handler.
fn visit(node: Node, kind: Role, _: Option<Node>, src: &[u8]) -> Visit {
    match kind {
        Role::Call if called(node, src) == b"switch" => role(Role::Switch),
        Role::Catch => {
            let handler = node.child_by_field_name("name").is_some_and(|n| {
                matches!(
                    &src[n.byte_range()],
                    b"error" | b"warning" | b"condition" | b"interrupt"
                )
            }) && node
                .parent()
                .and_then(|a| a.parent())
                .is_some_and(|c| matches!(called(c, src), b"tryCatch" | b"withCallingHandlers"));
            if handler {
                Visit::default()
            } else {
                role(Role::None)
            }
        }
        _ => Visit::default(),
    }
}

fn slot(_: Node, role: Role, child: Node) -> Option<Slot> {
    match (role, child.kind()) {
        (Role::Switch, "arguments") => Some(Slot::Body),
        (Role::Catch, "function_definition") => Some(Slot::Body),
        _ => None,
    }
}

/// The `switch` arms after the value, and each `tryCatch`/`ifelse`, are decisions.
fn named_op(node: Node, [parent, grand]: Ancestors, src: &[u8]) -> Option<u16> {
    match node.kind() {
        "identifier" => {
            let call = parent.filter(|p| p.kind() == "call")?;
            (is_field(call, "function", node)
                && matches!(&src[node.byte_range()], b"tryCatch" | b"try" | b"ifelse"))
            .then_some(u16::MAX - 10)
        }
        "comma" => {
            let call = grand.filter(|p| p.kind() == "call")?;
            (called(call, src) == b"switch").then_some(u16::MAX - 10)
        }
        _ => None,
    }
}

fn name<'t>(node: Node<'t>, src: &[u8]) -> Option<Option<Node<'t>>> {
    let parent = node.parent()?;
    Some(match parent.kind() {
        "binary_operator" => {
            let op = parent.child_by_field_name("operator")?;
            match &src[op.byte_range()] {
                b"<-" | b"<<-" | b"=" | b":=" if is_field(parent, "rhs", node) => {
                    parent.child_by_field_name("lhs")
                }
                _ => None,
            }
        }
        "argument" => parent.child_by_field_name("name"),
        _ => None,
    })
}

fn params(node: Node, _: &[u8]) -> Option<u32> {
    let list = node.child_by_field_name("parameters")?;
    Some(count_kind(list, "parameter"))
}

/// `source("x.R")` paths and `library(x)` / `require(x)` package names.
fn imports(tree: &Tree, src: &[u8]) -> Vec<Import> {
    scan(tree, |n, out| {
        if n.kind() == "call"
            && let Some(spec) = imported(n, src)
        {
            out.push(import(&spec, line(n)));
        }
        true
    })
}

fn imported(n: Node, src: &[u8]) -> Option<String> {
    let kind = called(n, src);
    if !matches!(
        kind,
        b"source" | b"library" | b"require" | b"requireNamespace"
    ) {
        return None;
    }
    let args = n.child_by_field_name("arguments")?;
    let value = args
        .named_child(0)
        .filter(|a| a.kind() == "argument" && a.child_by_field_name("name").is_none())?
        .child_by_field_name("value")?;
    match value.kind() {
        "string" => Some(
            value
                .child_by_field_name("content")?
                .utf8_text(src)
                .ok()?
                .to_string(),
        ),
        "identifier" if matches!(kind, b"library" | b"require") => {
            Some(value.utf8_text(src).ok()?.to_string())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use crate::langs::test::*;
    use crate::model::Lang;

    #[test]
    fn branches() {
        let m = file(
            "t.R",
            Lang::R,
            "f <- function(x, y = 2, ...) {\n  if (x && y || z) 1 else if (y) 2 else 3\n}\n",
        );
        let f = func(&m, "f");
        assert_eq!(f.params, 3);
        assert_eq!(f.ccn, 5);
        assert_eq!(f.cognitive, 5);
    }

    #[test]
    fn loops_switch_handlers() {
        let m = file(
            "t.R",
            Lang::R,
            "g <- function(x) {\n  for (i in x) {\n    while (i) {\n      repeat {\n        break\n      }\n    }\n  }\n  switch(x, a = 1, b = if (x) 2, 3)\n  tryCatch(a, error = function(e) if (e) 1, finally = 2)\n}\n",
        );
        let f = func(&m, "g");
        assert_eq!(f.ccn, 9);
        assert_eq!(f.cognitive, 10);
    }

    #[test]
    fn names_and_recursion() {
        let m = file(
            "t.R",
            Lang::R,
            "h = function() 1\nobj$m <- function(n) obj(n)\nlapply(x, function(i) i)\nr <- function(n) r(n - 1)\ns <- \\(z) z\n",
        );
        let names: Vec<&str> = m.functions.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["h", "obj$m", "(anonymous)", "r", "s"]);
        assert_eq!(func(&m, "r").cognitive, 1);
    }

    #[test]
    fn clock() {
        let m = file(
            "t.R",
            Lang::R,
            "f <- function() { Sys.sleep(1); Sys.sleep(0); Sys.time() }\n",
        );
        let f = func(&m, "f");
        assert_eq!((f.sleeps, f.clock_reads), (1, 1));
    }

    #[test]
    fn sources_and_libraries() {
        let m = file(
            "t.R",
            Lang::R,
            "library(dplyr)\nsource(\"R/x.R\")\nrequire(\"tidyr\")\nlibrary(help = a)\n",
        );
        let specs = specs(&m);
        assert_eq!(specs, ["dplyr", "R/x.R", "tidyr"]);
    }

    #[test]
    fn ignore_comment() {
        let d = crate::suppress::parse_inline("t.R", b"# trackit-ignore: complexity/ccn why\n");
        assert_eq!(d.len(), 1);
    }
}
