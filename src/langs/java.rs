use super::*;

pub(crate) static SPEC: Spec = Spec {
    language: tree_sitter_java::LANGUAGE,
    roles: &[
        ("line_comment", Role::Comment),
        ("block_comment", Role::Comment),
        ("identifier", Role::Ident),
        ("type_identifier", Role::Ident),
        ("string_literal", Role::Lit),
        ("character_literal", Role::Lit),
        ("decimal_integer_literal", Role::Lit),
        ("hex_integer_literal", Role::Lit),
        ("octal_integer_literal", Role::Lit),
        ("binary_integer_literal", Role::Lit),
        ("decimal_floating_point_literal", Role::Lit),
        ("hex_floating_point_literal", Role::Lit),
        ("method_declaration", Role::Func),
        ("constructor_declaration", Role::Func),
        ("compact_constructor_declaration", Role::Func),
        ("lambda_expression", Role::Lambda),
        ("class_declaration", Role::Class),
        ("interface_declaration", Role::Class),
        ("enum_declaration", Role::Class),
        ("record_declaration", Role::Class),
        ("annotation_type_declaration", Role::Class),
        ("if_statement", Role::If),
        ("for_statement", Role::Loop),
        ("enhanced_for_statement", Role::Loop),
        ("while_statement", Role::Loop),
        ("do_statement", Role::Loop),
        ("switch_expression", Role::Switch),
        ("catch_clause", Role::Catch),
        ("ternary_expression", Role::Ternary),
        ("binary_expression", Role::BinOp),
        ("method_invocation", Role::Call),
        ("object_creation_expression", Role::New),
        ("break_statement", Role::Jump),
        ("continue_statement", Role::Jump),
        ("block", Role::Block),
        ("parenthesized_expression", Role::Paren),
    ],
    unnamed: &[("?", Role::Question)],
    ccn: &["if", "for", "while", "case", "catch", "&&", "||"],
    bool_ops: &["&&", "||"],
    fields: &[("attr", "field")],
    comment: SLASH,
    clock: &[
        ("Thread.sleep", Kind::Sleep),
        ("SECONDS.sleep", Kind::Sleep),
        ("MILLISECONDS.sleep", Kind::Sleep),
        ("MICROSECONDS.sleep", Kind::Sleep),
        ("NANOSECONDS.sleep", Kind::Sleep),
        ("MINUTES.sleep", Kind::Sleep),
        ("System.currentTimeMillis", Kind::Read),
        ("System.nanoTime", Kind::Read),
        ("Instant.now", Kind::Read),
        ("LocalDate.now", Kind::Read),
        ("LocalTime.now", Kind::Read),
        ("LocalDateTime.now", Kind::Read),
        ("ZonedDateTime.now", Kind::Read),
        ("OffsetDateTime.now", Kind::Read),
        ("new Date", Kind::Read),
    ],
    fake: JVM_FAKE,
    imports: Some(imports),
    hooks: Hooks {
        name_line: true,
        jump: Some(labeled_jump),
        ..NO_HOOKS
    },
};

pub(crate) const JVM_FAKE: &[&str] = &["FakeClock", "Clock.fixed", "MutableClock"];

/// Dotted names of one `import` statement without `static`, aliases or `;`; a wildcard names its package.
pub(super) fn jvm_import(text: &str, line: u32) -> Option<Import> {
    let t = text.trim().strip_prefix("import")?.trim();
    let t = t.strip_prefix("static ").unwrap_or(t).trim();
    let t = t.split(" as ").next()?.trim_end_matches(';').trim();
    let t = t.strip_suffix(".*").unwrap_or(t);
    let path: String = t
        .split('.')
        .map(|s| s.trim().trim_matches('`'))
        .collect::<Vec<_>>()
        .join("/");
    (!path.is_empty()).then(|| import(&path, line))
}

/// Every `import_declaration` child of `list`, read with `jvm_import`.
pub(super) fn jvm_imports(list: Node, src: &[u8], kind: &str) -> Vec<Import> {
    named(list)
        .filter(|n| n.kind() == kind)
        .filter_map(|n| jvm_import(text(n, src), line(n)))
        .collect()
}

fn imports(tree: &Tree, src: &[u8]) -> Vec<Import> {
    jvm_imports(tree.root_node(), src, "import_declaration")
}

#[cfg(test)]
mod tests {
    use crate::langs::test::*;
    use crate::model::Lang;

    #[test]
    fn if_chain_loops_and_bool_sequences() {
        let m = file("A.java", Lang::Java, "class A {
  @Override
  public int m(int a, int b, String... rest) {
    if (a > 0 && b > 0 && a < 9 || b < 3) { return 1; } else if (a == 1) { return 2; } else { return 3; }
  }
  void loops(int[] xs) {
    outer: for (int x : xs) {
      while (x > 0) {
        if (x == 2) { continue outer; }
      }
    }
  }
}
");
        let f = func(&m, "A.m");
        assert_eq!((f.ccn, f.params, f.start_line), (6, 3, 3));
        assert_eq!(f.cognitive, 5);
        assert_eq!(f.max_nesting, 1);
        let f = func(&m, "A.loops");
        assert_eq!((f.ccn, f.cognitive, f.max_nesting), (4, 7, 3));
    }

    #[test]
    fn switch_try_ternary_lambda() {
        let m = file(
            "A.java",
            Lang::Java,
            "class A {
  A(int a) {
    switch (a) { case 1: break; case 2: break; default: break; }
    int v = switch (a) { case 1 -> 2; default -> 3; };
  }
  void t(int a, java.util.List<?> l) {
    try { run(); } catch (Exception e) { if (a > 0) {} } finally {}
    Runnable r = () -> { if (a > 1) {} };
    int q = a > 0 ? 1 : 2;
  }
}
",
        );
        let f = func(&m, "A.A");
        assert_eq!((f.ccn, f.cognitive), (4, 2));
        let f = func(&m, "A.t");
        assert_eq!((f.ccn, f.cognitive, f.params), (5, 6, 2));
    }

    #[test]
    fn clock_imports_and_suppression() {
        let m = file(
            "A.java",
            Lang::Java,
            "import java.util.List;
import static a.b.C.x;
import a.e.*;
class T {
  void t() throws Exception {
    Thread.sleep(5);
    TimeUnit.SECONDS.sleep(1);
    long a = System.currentTimeMillis();
    Object b = Instant.now();
    Date d = new Date();
  }
}
",
        );
        let f = func(&m, "T.t");
        assert_eq!((f.sleeps, f.clock_reads), (2, 3));
        let specs = specs(&m);
        assert_eq!(specs, ["java/util/List", "a/b/C/x", "a/e"]);
        let m = file(
            "A.java",
            Lang::Java,
            "class T { FakeClock c; void t() throws Exception { Thread.sleep(5); } }",
        );
        assert_eq!(func(&m, "T.t").sleeps, 0);
        let src = b"// trackit-ignore: complexity/ccn parser\n@Override\nvoid f() {}\n";
        let d = crate::suppress::parse_inline("A.java", src);
        assert_eq!((d[0].line, d[0].to, d[0].problem.clone()), (1, 3, None));
    }
}
