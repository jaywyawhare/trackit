use super::*;

pub(crate) static SPEC: Spec = Spec {
    language: tree_sitter_php::LANGUAGE_PHP,
    roles: &[
        ("comment", Role::Comment),
        ("name", Role::Ident),
        ("integer", Role::Lit),
        ("float", Role::Lit),
        ("boolean", Role::Lit),
        ("null", Role::Lit),
        ("string", Role::Tmpl),
        ("encapsed_string", Role::Tmpl),
        ("heredoc", Role::Tmpl),
        ("nowdoc", Role::Tmpl),
        ("string_content", Role::StrPart),
        ("nowdoc_string", Role::StrPart),
        ("escape_sequence", Role::StrPart),
        ("text", Role::Lit),
        ("function_definition", Role::Func),
        ("method_declaration", Role::Func),
        ("anonymous_function", Role::Func),
        ("arrow_function", Role::Func),
        ("class_declaration", Role::Class),
        ("trait_declaration", Role::Class),
        ("interface_declaration", Role::Class),
        ("enum_declaration", Role::Class),
        ("if_statement", Role::If),
        ("else_if_clause", Role::Elif),
        ("else_clause", Role::Else),
        ("for_statement", Role::Loop),
        ("foreach_statement", Role::Loop),
        ("while_statement", Role::Loop),
        ("do_statement", Role::Loop),
        ("switch_statement", Role::Switch),
        ("match_expression", Role::Switch),
        ("match_conditional_expression", Role::Param),
        ("catch_clause", Role::Catch),
        ("conditional_expression", Role::Ternary),
        ("binary_expression", Role::BinOp),
        ("function_call_expression", Role::Call),
        ("member_call_expression", Role::Call),
        ("nullsafe_member_call_expression", Role::Call),
        ("scoped_call_expression", Role::Call),
        ("object_creation_expression", Role::New),
        ("break_statement", Role::Jump),
        ("continue_statement", Role::Jump),
        ("parenthesized_expression", Role::Paren),
        ("compound_statement", Role::Block),
    ],
    unnamed: &[("?", Role::Question)],
    ccn: &[
        "if", "elseif", "for", "foreach", "while", "case", "catch", "&&", "||", "and", "or", "xor",
    ],
    bool_ops: &["&&", "||", "and", "or", "xor"],
    fields: &[("consequence", "body")],
    comment: PHP,
    clock: &[
        ("sleep", Kind::Sleep),
        ("usleep", Kind::Sleep),
        ("time_nanosleep", Kind::Sleep),
        ("time", Kind::Read),
        ("microtime", Kind::Read),
        ("hrtime", Kind::Read),
        ("DateTime", Kind::Read),
        ("DateTimeImmutable", Kind::Read),
        ("Carbon::now", Kind::Read),
        ("Carbon::today", Kind::Read),
        ("now", Kind::Read),
    ],
    fake: &[
        "setTestNow",
        "ClockMock",
        "MockClock",
        "FrozenClock",
        "Sleep::fake",
        "travelTo",
    ],
    imports: Some(imports),
    hooks: Hooks {
        ops: Ops::Loose,
        callee: Some(callee),
        target: Some(target),
        ..NO_HOOKS
    },
};

/// Function calls, `Class::method` and `new DateTime()`; method calls on values never read the clock.
fn callee<'t, 'a>(node: Node<'t>, src: &'a [u8]) -> Option<Callee<'t, 'a>> {
    let none: (&[u8], Option<&[u8]>) = (b"", None);
    let args = node.child_by_field_name("arguments");
    let first = args
        .and_then(|a| a.named_child(0))
        .map(|a| &src[a.byte_range()]);
    let (name, first) = match node.kind() {
        "function_call_expression" => {
            let f = node.child_by_field_name("function")?;
            (trim_root(&src[f.byte_range()]), first)
        }
        "scoped_call_expression" => {
            let start = node.child_by_field_name("scope")?.start_byte();
            let end = node.child_by_field_name("name")?.end_byte();
            (trim_root(&src[start..end]), first)
        }
        "object_creation_expression" => {
            let mut class = None;
            let mut arg = None;
            for k in named(node) {
                match k.kind() {
                    "arguments" => arg = k.named_child(0),
                    "name" | "qualified_name" => class = Some(k),
                    _ => {}
                }
            }
            match arg.map(|a| &src[a.byte_range()]) {
                Some(a) if !matches!(a, b"'now'" | b"\"now\"") => none,
                _ => (trim_root(&src[class?.byte_range()]), None),
            }
        }
        _ => none,
    };
    Some((name, Args::First(first)))
}

fn trim_root(s: &[u8]) -> &[u8] {
    s.strip_prefix(b"\\").unwrap_or(s)
}

/// `f()`, `$this->f()`, `self::f()` and `static::f()` can recurse.
fn target<'t>(node: Node<'t>, _: Ancestors<'t>, _: bool, src: &[u8]) -> Option<(bool, Node<'t>)> {
    let text = |n: Node| &src[n.byte_range()];
    let name = |f: &str| node.child_by_field_name(f);
    match node.kind() {
        "function_call_expression" => name("function")
            .filter(|f| f.kind() == "name")
            .map(|f| (false, f)),
        "member_call_expression" | "nullsafe_member_call_expression" => name("object")
            .filter(|o| text(*o) == b"$this")
            .and_then(|_| name("name"))
            .map(|n| (true, n)),
        "scoped_call_expression" => name("scope")
            .filter(|s| matches!(text(*s), b"self" | b"static"))
            .and_then(|_| name("name"))
            .map(|n| (true, n)),
        _ => None,
    }
}

/// `use A\B\C;` (with groups) as `A/B/C`, and `require`/`include` of a literal path.
fn imports(tree: &Tree, src: &[u8]) -> Vec<Import> {
    let mut out = Vec::new();
    each(tree, |n| match n.kind() {
        "namespace_use_declaration" => uses(n, src, &mut out),
        "require_expression"
        | "require_once_expression"
        | "include_expression"
        | "include_once_expression" => {
            if let Some(spec) = included(n, src) {
                out.push(import(&spec, line(n)));
            }
        }
        _ => {}
    });
    out
}

fn uses(n: Node, src: &[u8], out: &mut Vec<Import>) {
    let name = |n: Node| text(n, src).trim_start_matches('\\');
    let at = line(n);
    let mut prefix = "";
    for k in named(n) {
        match k.kind() {
            "namespace_name" => prefix = name(k),
            "namespace_use_clause" => {
                if let Some(q) = k.named_child(0) {
                    out.push(import(&name(q).replace('\\', "/"), at));
                }
            }
            "namespace_use_group" => {
                for q in named(k).filter_map(|clause| clause.named_child(0)) {
                    let full = format!("{prefix}\\{}", name(q));
                    out.push(import(&full.replace('\\', "/"), at));
                }
            }
            _ => {}
        }
    }
}

/// The literal tail of an include path; `__DIR__ . '/a.php'` is relative to the file.
fn included(n: Node, src: &[u8]) -> Option<String> {
    let mut e = n.named_child(0)?;
    while e.kind() == "parenthesized_expression" {
        e = e.named_child(0)?;
    }
    let (literal, relative) = match e.kind() {
        "binary_expression" => {
            let left = e.child_by_field_name("left")?.utf8_text(src).ok()?;
            let here = left.contains("__DIR__") || left.contains("__FILE__");
            (e.child_by_field_name("right")?, here)
        }
        _ => (e, false),
    };
    if !matches!(literal.kind(), "string" | "encapsed_string") || literal.named_child_count() != 1 {
        return None;
    }
    let s = literal.named_child(0)?.utf8_text(src).ok()?;
    Some(if relative {
        format!("./{}", s.trim_start_matches('/'))
    } else {
        s.to_string()
    })
}

#[cfg(test)]
mod tests {
    use crate::langs::test::*;
    use crate::model::{FileMetrics, Lang};

    /// Analyzes `src` after the opening PHP tag.
    fn run(src: &str) -> FileMetrics {
        let src = format!("<?php\n{src}");
        file("t.php", Lang::Php, &src)
    }

    #[test]
    fn branches() {
        let m = run(
            "class A { function f(?int $a, $b = 1, &...$c) {\n if ($a) {} elseif ($b) {} else if ($c) {} else {}\n $x = $a && $b || $c;\n return $a ? 1 : 2;\n } }\n",
        );
        let f = func(&m, "A.f");
        assert_eq!(f.params, 3);
        assert_eq!(f.ccn, 7);
        assert_eq!(f.cognitive, 7);
    }

    #[test]
    fn loops_switch_match_catch() {
        let m = run(
            "function g($xs) {\n foreach ($xs as $x) {\n  while ($x) {\n   switch ($x) { case 1: if ($a) {} break; default: }\n  }\n }\n try {} catch (E $e) {}\n return match($x) { 1, 2 => 3, 4 => 5, default => 6 };\n}\n",
        );
        let f = func(&m, "g");
        assert_eq!(f.ccn, 8);
        assert_eq!(f.cognitive, 12);
        assert_eq!(f.max_nesting, 4);
    }

    #[test]
    fn closures_and_recursion() {
        let m = run(
            "class A { function f($n) { $g = function($q) use ($n) { if ($q) {} }; return $this->f($n - 1); }\n function h() { return fn($z) => $z; } }\n",
        );
        assert_eq!(m.functions.len(), 4);
        assert_eq!(func(&m, "A.f").cognitive, 1);
        assert_eq!(func(&m, "A.f.$g").cognitive, 1);
    }

    #[test]
    fn clock() {
        let m = run(
            "function f() { sleep(1); usleep(5); \\sleep(0); time(); new \\DateTime(); new DateTime('2020-01-01'); Carbon::now(); $x->time(); }\n",
        );
        let f = func(&m, "f");
        assert_eq!((f.sleeps, f.clock_reads), (2, 3));
        let m = run("function f() { Carbon::setTestNow($t); sleep(1); }\n");
        assert_eq!(func(&m, "f").sleeps, 0);
    }

    #[test]
    fn requires() {
        let m = run(
            "use X\\Y\\Z;\nuse X\\{A, B as C};\nrequire_once __DIR__ . '/a.php';\ninclude 'b/c.php';\nrequire $dyn;\n",
        );
        let specs = specs(&m);
        assert_eq!(specs, ["X/Y/Z", "X/A", "X/B", "./a.php", "b/c.php"]);
    }

    #[test]
    fn ignore_comment() {
        for c in [
            "# trackit-ignore: complexity/ccn why\n",
            "// trackit-ignore: complexity/ccn why\n",
        ] {
            assert_eq!(
                crate::suppress::parse_inline("t.php", c.as_bytes()).len(),
                1
            );
        }
    }
}
