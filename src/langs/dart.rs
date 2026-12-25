use super::*;

pub(crate) static SPEC: Spec = Spec {
    language: tree_sitter_dart::LANGUAGE,
    roles: &[
        ("comment", Role::Comment),
        ("block_comment", Role::Comment),
        ("documentation_comment", Role::Comment),
        ("documentation_block_comment", Role::Comment),
        ("identifier", Role::Ident),
        ("type_identifier", Role::Ident),
        ("string_literal", Role::Tmpl),
        ("template_chars_single", Role::StrPart),
        ("template_chars_double", Role::StrPart),
        ("decimal_integer_literal", Role::Lit),
        ("decimal_floating_point_literal", Role::Lit),
        ("hex_integer_literal", Role::Lit),
        ("function_declaration", Role::Func),
        ("method_declaration", Role::Func),
        ("local_function_declaration", Role::Func),
        ("getter_declaration", Role::Func),
        ("setter_declaration", Role::Func),
        ("function_expression", Role::Lambda),
        ("class_declaration", Role::Class),
        ("mixin_declaration", Role::Class),
        ("extension_declaration", Role::Class),
        ("extension_type_declaration", Role::Class),
        ("enum_declaration", Role::Class),
        ("if_statement", Role::If),
        ("if_element", Role::If),
        ("for_statement", Role::Loop),
        ("for_element", Role::Loop),
        ("while_statement", Role::Loop),
        ("do_statement", Role::Loop),
        ("switch_statement", Role::Switch),
        ("switch_expression", Role::Switch),
        ("switch_expression_case", Role::Case),
        ("catch_clause", Role::Catch),
        ("conditional_expression", Role::Ternary),
        ("logical_and_expression", Role::BinOp),
        ("logical_or_expression", Role::BinOp),
        ("call_expression", Role::Call),
        ("break_statement", Role::Jump),
        ("continue_statement", Role::Jump),
        ("block", Role::Block),
        ("parenthesized_expression", Role::Paren),
    ],
    unnamed: &[("?", Role::Question)],
    ccn: &[
        "if", "for", "while", "case", "catch", "&&", "||", "??", "??=",
    ],
    bool_ops: &["&&", "||"],
    fields: &[("attr", "property")],
    comment: SLASH,
    clock: &[
        ("sleep", Kind::Sleep),
        ("Future.delayed", Kind::Sleep),
        ("Timer", Kind::Sleep),
        ("Timer.periodic", Kind::Sleep),
        ("DateTime.now", Kind::Read),
        ("DateTime.timestamp", Kind::Read),
        ("clock.now", Kind::Read),
        ("Stopwatch", Kind::Read),
    ],
    fake: &["fakeAsync", "FakeAsync", "fake_async", "withClock"],
    imports: Some(imports),
    hooks: Hooks {
        body: Some(has_body),
        name: Some(name),
        params: Some(params),
        name_line: true,
        handler: Some(handler),
        ops: Ops::Bare,
        default_case: Some(wildcard_case),
        jump: Some(labeled_jump),
        ..NO_HOOKS
    },
};

fn has_body(n: Node) -> bool {
    n.kind() == "local_function_declaration" && child_of(n, "function_body").is_some()
}

/// The `*_signature` node of a declaration.
fn signature(n: Node) -> Option<Node> {
    let s = n
        .child_by_field_name("signature")
        .or_else(|| child_of(n, "function_signature"))?;
    match s.kind() {
        "method_signature" => s.named_child(0),
        _ => Some(s),
    }
}

/// The declared name; a named constructor `A.of` is `of`, an operator its symbol.
fn name<'t>(n: Node<'t>, _: &[u8]) -> Option<Option<Node<'t>>> {
    if n.child_by_field_name("name").is_some() {
        return None;
    }
    let s = signature(n)?;
    let mut c = s.walk();
    s.children_by_field_name("name", &mut c)
        .filter(|k| k.kind() == "identifier")
        .last()
        .or_else(|| s.child_by_field_name("operator"))
        .map(Some)
}

/// Positional, optional and named parameters.
fn params(n: Node, _: &[u8]) -> Option<u32> {
    let list = signature(n).and_then(|s| s.child_by_field_name("parameters"));
    Some(list.map_or(0, |list| {
        let optional = child_of(list, "optional_formal_parameters");
        count_kind(list, "formal_parameter")
            + optional.map_or(0, |o| count_kind(o, "formal_parameter"))
    }))
}

/// `on T {}` and `catch (e) {}` bodies follow their clause inside `try_statement`.
fn handler(n: Node) -> Option<bool> {
    let prev = n.prev_named_sibling()?;
    match prev.kind() {
        "catch_clause" => Some(false),
        "type" if prev.prev_sibling().is_some_and(|p| p.kind() == "on") => Some(true),
        _ => None,
    }
}

fn wildcard_case(n: Node, src: &[u8]) -> bool {
    let text = &src[n.byte_range()];
    text.strip_prefix(b"_")
        .is_some_and(|r| r.trim_ascii_start().starts_with(b"=>"))
}

/// `import`, `export` and `part` URIs; relative ones start with `./` or `../`.
fn imports(tree: &Tree, src: &[u8]) -> Vec<Import> {
    named(tree.root_node())
        .filter(|n| matches!(n.kind(), "import_or_export" | "part_directive"))
        .filter_map(|n| {
            let uri = text(n, src).split(['\'', '"']).nth(1)?;
            let as_is =
                uri.starts_with("dart:") || uri.starts_with("package:") || uri.starts_with('.');
            let spec = if as_is {
                uri.to_string()
            } else {
                format!("./{uri}")
            };
            Some(import(&spec, line(n)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use crate::langs::test::*;
    use crate::model::Lang;

    #[test]
    fn if_chain_loops_and_bool_sequences() {
        let m = file(
            "a.dart",
            Lang::Dart,
            "class A {
  @override
  int m(int a, [int b = 1, int c = 2]) {
    if (a > 0 && b > 0 && a < 9 || b < 3) {
      return 1;
    } else if (a == 1) {
      return 2;
    } else {
      return 3;
    }
  }

  void loops(List<int> xs) {
    outer: for (final x in xs) {
      while (x > 0) {
        if (x == 2) { continue outer; }
      }
    }
  }
}
",
        );
        let f = func(&m, "A.m");
        assert_eq!((f.ccn, f.params, f.start_line), (6, 3, 3));
        assert_eq!((f.cognitive, f.max_nesting), (5, 1));
        let f = func(&m, "A.loops");
        assert_eq!((f.ccn, f.cognitive, f.max_nesting), (4, 7, 3));
    }

    #[test]
    fn switch_try_lambda_constructors() {
        let m = file(
            "a.dart",
            Lang::Dart,
            "class A {
  A.named(this.x) { if (x > 0) {} }
  int get g => x ?? 0;
  bool operator ==(Object o) => true;

  void t(int a) {
    switch (a) { case 1: break; default: break; }
    var v = switch (a) { 1 => 2, _ => 3 };
    try { run(); } on FormatException { if (a > 0) {} } catch (e) { run(); }
    xs.forEach((x) { if (x > 0) {} });
    var q = a > 0 ? 1 : 2;
  }
}
",
        );
        assert_eq!(func(&m, "A.named").ccn, 2);
        assert_eq!(func(&m, "A.g").ccn, 2);
        assert_eq!(func(&m, "A.==").params, 1);
        let f = func(&m, "A.t");
        assert_eq!(f.ccn, 8);
        assert_eq!(f.cognitive, 9);
    }

    #[test]
    fn clock_and_imports() {
        let m = file(
            "a.dart",
            Lang::Dart,
            "import 'package:x/y.dart';
import '../a/b.dart' as z;
import 'c.dart' show D;
export 'e.dart';
part 'p.dart';

Future<void> t() async {
  await Future.delayed(const Duration(seconds: 1));
  sleep(d);
  DateTime.now();
}
",
        );
        let f = func(&m, "t");
        assert_eq!((f.sleeps, f.clock_reads), (2, 1));
        let specs = specs(&m);
        assert_eq!(
            specs,
            [
                "package:x/y.dart",
                "../a/b.dart",
                "./c.dart",
                "./e.dart",
                "./p.dart"
            ]
        );
    }
}
