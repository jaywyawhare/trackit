use super::*;

pub(crate) static SPEC: Spec = Spec {
    language: dekobon_tree_sitter_groovy::LANGUAGE,
    roles: &[
        ("line_comment", Role::Comment),
        ("block_comment", Role::Comment),
        ("groovydoc_comment", Role::Comment),
        ("identifier", Role::Ident),
        ("type_identifier", Role::Ident),
        ("string_literal", Role::Lit),
        ("number_literal", Role::Lit),
        ("method_declaration", Role::Func),
        ("constructor_declaration", Role::Func),
        ("compact_constructor_declaration", Role::Func),
        ("closure", Role::Lambda),
        ("lambda_expression", Role::Lambda),
        ("class_declaration", Role::Class),
        ("interface_declaration", Role::Class),
        ("trait_declaration", Role::Class),
        ("enum_declaration", Role::Class),
        ("record_declaration", Role::Class),
        ("annotation_type_declaration", Role::Class),
        ("if_statement", Role::If),
        ("for_statement", Role::Loop),
        ("for_in_statement", Role::Loop),
        ("while_statement", Role::Loop),
        ("do_while_statement", Role::Loop),
        ("switch_expression", Role::Switch),
        ("catch_clause", Role::Catch),
        ("ternary_expression", Role::Ternary),
        ("binary_expression", Role::BinOp),
        ("method_invocation", Role::Call),
        ("command_chain", Role::Call),
        ("object_creation_expression", Role::New),
        ("break_statement", Role::Jump),
        ("continue_statement", Role::Jump),
        ("block", Role::Block),
        ("parenthesized_expression", Role::Paren),
    ],
    unnamed: &[("?", Role::Question)],
    ccn: &[
        "if", "for", "while", "case", "catch", "&&", "||", "?:", "?=",
    ],
    bool_ops: &["&&", "||"],
    fields: &[("attr", "field")],
    comment: SLASH,
    clock: &[
        ("sleep", Kind::Sleep),
        ("System.currentTimeMillis", Kind::Read),
        ("System.nanoTime", Kind::Read),
        ("Instant.now", Kind::Read),
        ("LocalDate.now", Kind::Read),
        ("LocalDateTime.now", Kind::Read),
        ("ZonedDateTime.now", Kind::Read),
        ("new Date", Kind::Read),
    ],
    fake: super::java::JVM_FAKE,
    imports: Some(imports),
    hooks: Hooks {
        name_line: true,
        nests: Some(bare_lambda),
        jump: Some(labeled),
        callee: Some(callee),
        ..NO_HOOKS
    },
};

fn labeled(n: Node, _: &[u8]) -> bool {
    n.child_by_field_name("label").is_some()
}

/// `sleep 100`, the call form without parentheses.
fn callee<'t, 'a>(n: Node<'t>, src: &'a [u8]) -> Option<Callee<'t, 'a>> {
    if n.kind() != "command_chain" {
        return None;
    }
    let r = n.child_by_field_name("receiver")?;
    callee_span(src, r.start_byte(), r.end_byte(), None)
}

fn imports(tree: &Tree, src: &[u8]) -> Vec<Import> {
    super::java::jvm_imports(tree.root_node(), src, "import_declaration")
}

#[cfg(test)]
mod tests {
    use crate::langs::test::*;
    use crate::model::Lang;

    #[test]
    fn if_chain_loops_switch_and_closures() {
        let m = file(
            "A.groovy",
            Lang::Groovy,
            "class A {
  def m(int a, String b = 'x') {
    if (a > 0 && b && a < 9 || !b) {
      return 1
    } else if (a == 1) {
      return 2
    } else {
      return 3
    }
  }

  def loops(xs) {
    for (x in xs) {
      while (x > 0) {
        switch (x) { case 1: break; default: break }
      }
    }
    xs.each { if (it) { go() } }
    def q = xs ?: 2
    try { go() } catch (Exception e) { go() }
  }
}
",
        );
        let f = func(&m, "A.m");
        assert_eq!((f.ccn, f.params), (6, 2));
        assert_eq!((f.cognitive, f.max_nesting), (5, 1));
        let f = func(&m, "A.loops");
        assert_eq!(f.ccn, 7);
        assert_eq!(f.cognitive, 9);
    }

    #[test]
    fn spec_names_clock_and_imports() {
        let m = file(
            "A.groovy",
            Lang::Groovy,
            "import a.b.C
import static a.b.D.x
import a.e.*

class S {
  def \"adds two numbers\"() {
    sleep 100
    Thread.sleep(5)
    System.currentTimeMillis()
  }
}
",
        );
        let f = func(&m, "S.\"adds two numbers\"");
        assert_eq!((f.sleeps, f.clock_reads), (2, 1));
        let specs = specs(&m);
        assert_eq!(specs, ["a/b/C", "a/b/D/x", "a/e"]);
    }
}
