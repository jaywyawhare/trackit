use super::*;

pub(crate) static SPEC: Spec = Spec {
    language: tree_sitter_swift::LANGUAGE,
    roles: &[
        ("comment", Role::Comment),
        ("multiline_comment", Role::Comment),
        ("simple_identifier", Role::Ident),
        ("type_identifier", Role::Ident),
        ("integer_literal", Role::Lit),
        ("real_literal", Role::Lit),
        ("hex_literal", Role::Lit),
        ("oct_literal", Role::Lit),
        ("bin_literal", Role::Lit),
        ("line_string_literal", Role::Tmpl),
        ("multi_line_string_literal", Role::Tmpl),
        ("raw_string_literal", Role::Lit),
        ("regex_literal", Role::Lit),
        ("line_str_text", Role::StrPart),
        ("multi_line_str_text", Role::StrPart),
        ("str_escaped_char", Role::StrPart),
        ("function_declaration", Role::Func),
        ("init_declaration", Role::Func),
        ("deinit_declaration", Role::Func),
        ("subscript_declaration", Role::Func),
        ("property_declaration", Role::Func),
        ("computed_getter", Role::Func),
        ("computed_setter", Role::Func),
        ("computed_modify", Role::Func),
        ("willset_clause", Role::Func),
        ("didset_clause", Role::Func),
        ("lambda_literal", Role::Lambda),
        ("class_declaration", Role::Class),
        ("protocol_declaration", Role::Class),
        ("if_statement", Role::If),
        ("guard_statement", Role::If),
        ("for_statement", Role::Loop),
        ("while_statement", Role::Loop),
        ("repeat_while_statement", Role::Loop),
        ("switch_statement", Role::Switch),
        ("catch_block", Role::Catch),
        ("ternary_expression", Role::Ternary),
        ("conjunction_expression", Role::BinOp),
        ("disjunction_expression", Role::BinOp),
        ("call_expression", Role::Call),
        ("statements", Role::Block),
        ("tuple_expression", Role::Paren),
    ],
    unnamed: &[("?", Role::Question)],
    ccn: &[
        "if",
        "for",
        "while",
        "guard",
        "case",
        "catch_keyword",
        "&&",
        "||",
    ],
    bool_ops: &["&&", "||"],
    fields: &[
        ("operator", "op"),
        ("consequence", "if_true"),
        ("alternative", "if_false"),
    ],
    comment: SLASH,
    clock: &[
        ("sleep", Kind::Sleep),
        ("usleep", Kind::Sleep),
        ("Thread.sleep", Kind::Sleep),
        ("Task.sleep", Kind::Sleep),
        ("asyncAfter", Kind::Sleep),
        ("Date", Kind::Read),
        ("Date.now", Kind::Read),
        ("CFAbsoluteTimeGetCurrent", Kind::Read),
        ("CACurrentMediaTime", Kind::Read),
        ("DispatchTime.now", Kind::Read),
        ("ContinuousClock.now", Kind::Read),
    ],
    fake: &["TestClock(", "ImmediateClock("],
    imports: Some(imports),
    hooks: Hooks {
        sig: Some(func),
        slot: Some(slot),
        callee: Some(callee),
        ccn_skip: &["enum_entry"],
        ccn_comma: &["if_statement", "guard_statement", "while_statement"],
        ..NO_HOOKS
    },
};

fn func<'t>(n: Node<'t>, _: &[u8]) -> Option<Sig<'t>> {
    let params = || count_kind(n, "parameter");
    let sig = |name, params, start| Some(Sig::new(start, Some(name), params));
    match n.kind() {
        "function_declaration" => {
            n.child_by_field_name("body")?;
            let kw = child_of_kind(n, "func")?;
            sig(n.child_by_field_name("name")?, params(), kw)
        }
        "init_declaration" => {
            n.child_by_field_name("body")?;
            let kw = child_of_kind(n, "init")?;
            sig(kw, params(), kw)
        }
        "deinit_declaration" => {
            let kw = child_of_kind(n, "deinit")?;
            sig(kw, 0, kw)
        }
        "subscript_declaration" => {
            child_of_kind(n, "computed_property")?;
            let kw = child_of_kind(n, "subscript")?;
            sig(kw, params(), kw)
        }
        "property_declaration" => {
            let name = n.child_by_field_name("name")?;
            let body = match n.child_by_field_name("computed_value") {
                Some(v) => !named(v).any(|k| {
                    matches!(
                        k.kind(),
                        "computed_getter" | "computed_setter" | "computed_modify"
                    )
                }),
                None => {
                    n.child_by_field_name("value").is_some_and(|v| {
                        v.kind() == "lambda_literal"
                            || v.named_child(0)
                                .is_some_and(|f| f.kind() == "lambda_literal")
                    }) && n.parent().is_some_and(|p| p.kind() != "statements")
                }
            };
            body.then(|| sig(name, 0, name))?
        }
        _ => {
            child_of_kind(n, "{")?;
            let kw = n.child(0).filter(|k| k.kind() != "modifiers");
            let kw = kw.or_else(|| n.child(1))?;
            sig(kw, 0, kw)
        }
    }
}

/// Swift blocks are bare `{ statements }`, not nodes with fields.
fn slot(_: Node, parent: Role, n: Node) -> Option<Slot> {
    match (parent, n.kind()) {
        (Role::If, "statements") => Some(Slot::Consequence),
        (Role::If, "{" | "if_statement") => {
            let after_else = n.prev_sibling().is_some_and(|p| p.kind() == "else");
            (after_else && n.parent().is_some_and(|p| p.kind() == "if_statement"))
                .then_some(Slot::Alternative)
        }
        (Role::Switch, "switch_entry")
        | (Role::Loop | Role::Lambda | Role::Catch, "statements") => Some(Slot::Body),
        _ => None,
    }
}

/// The callee expression; `Date(..)` with arguments does not read the clock.
fn callee<'t, 'a>(n: Node<'t>, src: &'a [u8]) -> Option<Callee<'t, 'a>> {
    let name = n.named_child(0).map_or(&b""[..], |f| &src[f.byte_range()]);
    let empty_date = || {
        child_of_kind(n, "call_suffix")
            .and_then(|s| child_of_kind(s, "value_arguments"))
            .is_some_and(|a| a.named_child_count() == 0)
    };
    let name = if name == b"Date" && !empty_date() {
        b""
    } else {
        name
    };
    Some((name, Args::List(n.child_by_field_name("arguments"))))
}

/// `import Foo` and `import struct Foo.Bar` name the module `Foo`.
fn imports(tree: &Tree, src: &[u8]) -> Vec<Import> {
    named(tree.root_node())
        .filter(|n| n.kind() == "import_declaration")
        .filter_map(|d| child_of_kind(d, "identifier")?.named_child(0))
        .map(|m| import(text(m, src), line(m)))
        .collect()
}

#[cfg(test)]
mod tests {
    use crate::langs::test::*;
    use crate::model::Lang;

    #[test]
    fn declarations() {
        let m = file(
            "a.swift",
            Lang::Swift,
            "class C {\n\
               init?(a: Int, _ b: String = \"\") {}\n\
               deinit {}\n\
               var x: Int { get { return 1 } set { _x = newValue } }\n\
               var y: Int { return 2 }\n\
               subscript(i: Int) -> Int { return i }\n\
               @discardableResult\n\
               func f<T>(a: Int, b: (Int, Int) -> Void) -> Int { return 1 }\n\
               let z = 1\n\
             }\n\
             protocol P { func g(); var v: Int { get } }\n\
             enum E { case a, b }\n",
        );
        assert_eq!(
            arities(&m),
            [
                ("C.init", 2),
                ("C.deinit", 0),
                ("C.get", 0),
                ("C.set", 0),
                ("C.y", 0),
                ("C.subscript", 1),
                ("C.f", 2),
            ]
        );
        assert_eq!((m.functions[6].start_line, m.functions[6].nloc), (8, 1));
    }

    #[test]
    fn complexity() {
        let f = file(
            "a.swift",
            Lang::Swift,
            "func f(a: Int, b: Bool, c: Bool) {\n\
               if a > 0 && b || c {          // 1 + 2\n\
               } else if b {                 // 1\n\
               } else { }                    // 1\n\
               guard let q = z else { return } // 1\n\
               for i in 0..<10 {             // 1\n\
                 while b {                   // 2\n\
                   repeat { } while c        // 3\n\
                 }\n\
               }\n\
               switch a {                    // 1\n\
                 case 1, 2: if b {}         // 2\n\
                 default: break\n\
               }\n\
               do { try g() } catch { }      // 1\n\
               let d = b ? 1 : 2             // 1\n\
               arr.map { x in if x {} }      // 2\n\
             }\n",
        )
        .functions;
        assert_eq!(
            f[0].cognitive,
            3 + 1 + 1 + 1 + 1 + 2 + 3 + 1 + 2 + 1 + 1 + 2
        );
        assert_eq!(f[0].ccn, 14);
    }

    #[test]
    fn clock_and_imports() {
        let src = "import Foundation\n@testable import Foo.Bar\n\
                   func f() { Thread.sleep(forTimeInterval: 1); Task.sleep(nanoseconds: 1); let n = Date(); let m = Date(timeIntervalSince1970: 0) }\n";
        let m = file("a.swift", Lang::Swift, src);
        assert_eq!((m.functions[0].sleeps, m.functions[0].clock_reads), (2, 1));
        let got = specs(&m);
        assert_eq!(got, ["Foundation", "Foo"]);
    }
}
