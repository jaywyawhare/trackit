use super::*;

pub(crate) static SPEC: Spec = Spec {
    language: tree_sitter_c_sharp::LANGUAGE,
    roles: &[
        ("comment", Role::Comment),
        ("identifier", Role::Ident),
        ("string_literal", Role::Lit),
        ("verbatim_string_literal", Role::Lit),
        ("raw_string_literal", Role::Lit),
        ("character_literal", Role::Lit),
        ("integer_literal", Role::Lit),
        ("real_literal", Role::Lit),
        ("method_declaration", Role::Func),
        ("constructor_declaration", Role::Func),
        ("destructor_declaration", Role::Func),
        ("operator_declaration", Role::Func),
        ("conversion_operator_declaration", Role::Func),
        ("local_function_statement", Role::Func),
        ("accessor_declaration", Role::Func),
        ("lambda_expression", Role::Lambda),
        ("anonymous_method_expression", Role::Lambda),
        ("class_declaration", Role::Class),
        ("struct_declaration", Role::Class),
        ("record_declaration", Role::Class),
        ("interface_declaration", Role::Class),
        ("enum_declaration", Role::Class),
        ("property_declaration", Role::Class),
        ("if_statement", Role::If),
        ("for_statement", Role::Loop),
        ("foreach_statement", Role::Loop),
        ("while_statement", Role::Loop),
        ("do_statement", Role::Loop),
        ("switch_statement", Role::Switch),
        ("switch_expression", Role::Switch),
        ("switch_expression_arm", Role::Case),
        ("catch_clause", Role::Catch),
        ("conditional_expression", Role::Ternary),
        ("binary_expression", Role::BinOp),
        ("invocation_expression", Role::Call),
        ("member_access_expression", Role::New),
        ("break_statement", Role::Jump),
        ("continue_statement", Role::Jump),
        ("goto_statement", Role::Jump),
        ("block", Role::Block),
        ("parenthesized_expression", Role::Paren),
    ],
    unnamed: &[("?", Role::Question)],
    ccn: &[
        "if", "for", "foreach", "while", "case", "catch", "&&", "||", "??",
    ],
    bool_ops: &["&&", "||"],
    fields: &[("object", "expression"), ("attr", "name")],
    comment: SLASH,
    clock: &[
        ("Thread.Sleep", Kind::Sleep),
        ("Task.Delay", Kind::Sleep),
        ("DateTime.Now", Kind::Read),
        ("DateTime.UtcNow", Kind::Read),
        ("DateTime.Today", Kind::Read),
        ("DateTimeOffset.Now", Kind::Read),
        ("DateTimeOffset.UtcNow", Kind::Read),
        ("Environment.TickCount", Kind::Read),
        ("Environment.TickCount64", Kind::Read),
        ("Stopwatch.StartNew", Kind::Read),
        ("Stopwatch.GetTimestamp", Kind::Read),
    ],
    fake: &["FakeTimeProvider", "TestScheduler", "FakeClock"],
    imports: Some(imports),
    hooks: Hooks {
        name: Some(name),
        params: Some(params),
        name_line: true,
        directives: true,
        default_case: Some(discard_arm),
        jump: Some(is_goto),
        callee: Some(callee),
        ..NO_HOOKS
    },
};

/// Operators are named by their symbol or target type.
fn name<'t>(n: Node<'t>, _: &[u8]) -> Option<Option<Node<'t>>> {
    if n.child_by_field_name("name").is_some() {
        return None;
    }
    n.child_by_field_name("operator")
        .or_else(|| n.child_by_field_name("type"))
        .map(Some)
}

/// Each `parameter`, plus a `params T[] x` tail, which the grammar leaves unwrapped.
fn params(n: Node, _: &[u8]) -> Option<u32> {
    Some(n.child_by_field_name("parameters").map_or(0, |list| {
        let mut c = list.walk();
        list.children(&mut c)
            .filter(|k| matches!(k.kind(), "parameter" | "params"))
            .count() as u32
    }))
}

fn discard_arm(n: Node, _: &[u8]) -> bool {
    n.named_child(0).is_some_and(|p| p.kind() == "discard") && child_of(n, "when_clause").is_none()
}

fn is_goto(n: Node, _: &[u8]) -> bool {
    n.kind() == "goto_statement"
}

/// A property read such as `DateTime.Now`; the callee of an invocation is left to the call.
fn callee<'t, 'a>(n: Node<'t>, src: &'a [u8]) -> Option<Callee<'t, 'a>> {
    if n.kind() != "member_access_expression" {
        return None;
    }
    let called = n
        .parent()
        .is_some_and(|p| p.kind() == "invocation_expression" && is_field(p, "function", n));
    let end = if called { n.start_byte() } else { n.end_byte() };
    callee_span(src, n.start_byte(), end, None)
}

/// `using A.B;`, `using static A.B.C;` and `using X = A.B;`, at any namespace depth.
fn imports(tree: &Tree, src: &[u8]) -> Vec<Import> {
    scan(tree, |n, out| {
        if n.kind() == "using_directive" {
            let text = text(n, src).trim_end_matches(';');
            let mut t = text.strip_prefix("global ").unwrap_or(text);
            for word in ["using ", "static ", "unsafe "] {
                t = t.trim_start().strip_prefix(word).unwrap_or(t);
            }
            if let Some((_, rhs)) = t.split_once('=') {
                t = rhs;
            }
            let t = t.trim().strip_prefix("global::").unwrap_or(t.trim());
            let t = t.split('<').next().unwrap_or(t);
            if !t.is_empty() && !t.contains(['(', ' ']) {
                out.push(import(&t.replace('.', "/"), line(n)));
            }
            return false;
        }
        matches!(
            n.kind(),
            "compilation_unit"
                | "namespace_declaration"
                | "declaration_list"
                | "file_scoped_namespace_declaration"
        ) || n.kind().starts_with("preproc_")
    })
}

#[cfg(test)]
mod tests {
    use crate::langs::test::*;
    use crate::model::Lang;

    #[test]
    fn if_chain_loops_and_bool_sequences() {
        let m = file(
            "A.cs",
            Lang::CSharp,
            "class A {
  [Test]
  public int M(this int a, int b = 1, params string[] r) {
    if (a > 0 && b > 0 && a < 9 || b < 3) { return 1; }
    else if (a == 1) { return 2; }
    else { return 3; }
  }

  void Loops(int[] xs) {
    foreach (var x in xs) {
      while (x > 0) {
        if (x == 2) { goto done; }
      }
    }
    done: ;
  }
}
",
        );
        let f = func(&m, "A.M");
        assert_eq!((f.ccn, f.params, f.start_line), (6, 3, 3));
        assert_eq!((f.cognitive, f.max_nesting), (5, 1));
        let f = func(&m, "A.Loops");
        assert_eq!((f.ccn, f.cognitive, f.max_nesting), (4, 7, 3));
    }

    #[test]
    fn switch_try_lambda_accessors() {
        let m = file(
            "A.cs",
            Lang::CSharp,
            "class A {
  int P { get { if (x > 0) { return 1; } return 2; } set => x = value; }
  public static A operator +(A a, A b) => a;

  void T(int a) {
    switch (a) { case 1: break; default: break; }
    var v = a switch { 1 => 2, _ => 3 };
    try { Run(); } catch (Exception e) when (a > 0) { if (a > 1) {} }
    Func<int, int> f = x => x > 0 ? 1 : 2;
    Action g = delegate { if (a > 0) {} };
    var q = s?.Length ?? 0;
  }
}
",
        );
        assert_eq!(func(&m, "A.P.get").ccn, 2);
        assert_eq!(func(&m, "A.+").params, 2);
        let f = func(&m, "A.T");
        assert_eq!(f.ccn, 8);
        assert_eq!(f.cognitive, 9);
    }

    #[test]
    fn clock_and_imports() {
        let m = file(
            "A.cs",
            Lang::CSharp,
            "using System;
using static A.B.C;
using X = A.B.D;
namespace N {
  using E.F;
  class T {
    async Task M() {
      await Task.Delay(1);
      Thread.Sleep(1);
      var a = DateTime.Now;
      var b = System.DateTime.UtcNow.Ticks;
      var c = Stopwatch.StartNew();
    }
  }
}
",
        );
        let f = func(&m, "T.M");
        assert_eq!((f.sleeps, f.clock_reads), (2, 3));
        let specs = specs(&m);
        assert_eq!(specs, ["System", "A/B/C", "A/B/D", "E/F"]);
    }
}
