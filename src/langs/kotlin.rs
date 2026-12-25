use super::java::jvm_import;
use super::*;

pub(crate) static SPEC: Spec = Spec {
    language: tree_sitter_kotlin_codanna::LANGUAGE,
    roles: &[
        ("line_comment", Role::Comment),
        ("multiline_comment", Role::Comment),
        ("simple_identifier", Role::Ident),
        ("type_identifier", Role::Ident),
        ("interpolated_identifier", Role::Ident),
        ("string_literal", Role::Tmpl),
        ("string_content", Role::StrPart),
        ("character_literal", Role::Lit),
        ("integer_literal", Role::Lit),
        ("long_literal", Role::Lit),
        ("hex_literal", Role::Lit),
        ("bin_literal", Role::Lit),
        ("real_literal", Role::Lit),
        ("unsigned_literal", Role::Lit),
        ("function_declaration", Role::Func),
        ("secondary_constructor", Role::Func),
        ("getter", Role::Func),
        ("setter", Role::Func),
        ("lambda_literal", Role::Lambda),
        ("anonymous_function", Role::Lambda),
        ("class_declaration", Role::Class),
        ("object_declaration", Role::Class),
        ("companion_object", Role::Class),
        ("if_expression", Role::If),
        ("for_statement", Role::Loop),
        ("while_statement", Role::Loop),
        ("do_while_statement", Role::Loop),
        ("when_expression", Role::Switch),
        ("when_entry", Role::Case),
        ("catch_block", Role::Catch),
        ("conjunction_expression", Role::BinOp),
        ("disjunction_expression", Role::BinOp),
        ("call_expression", Role::Call),
        ("jump_expression", Role::Jump),
        ("control_structure_body", Role::Block),
        ("statements", Role::Block),
        ("parenthesized_expression", Role::Paren),
    ],
    unnamed: &[],
    ccn: &["if", "for", "while", "catch", "&&", "||", "?:"],
    bool_ops: &["&&", "||"],
    fields: &[],
    comment: SLASH,
    clock: &[
        ("delay", Kind::Sleep),
        ("Thread.sleep", Kind::Sleep),
        ("SECONDS.sleep", Kind::Sleep),
        ("MILLISECONDS.sleep", Kind::Sleep),
        ("MINUTES.sleep", Kind::Sleep),
        ("System.currentTimeMillis", Kind::Read),
        ("System.nanoTime", Kind::Read),
        ("Instant.now", Kind::Read),
        ("LocalDate.now", Kind::Read),
        ("LocalTime.now", Kind::Read),
        ("LocalDateTime.now", Kind::Read),
        ("ZonedDateTime.now", Kind::Read),
        ("OffsetDateTime.now", Kind::Read),
        ("Clock.System.now", Kind::Read),
        ("TimeSource.Monotonic.markNow", Kind::Read),
    ],
    fake: &[
        "runTest",
        "TestCoroutineScheduler",
        "TestDispatcher",
        "runBlockingTest",
        "FakeClock",
        "Clock.fixed",
    ],
    imports: Some(imports),
    hooks: Hooks {
        body: Some(has_body),
        name: Some(name),
        params: Some(params),
        name_line: true,
        nests: Some(nests),
        else_wrapper: Some("control_structure_body"),
        ops: Ops::Bare,
        default_case: Some(else_entry),
        jump: Some(labeled),
        callee: Some(callee),
        ..NO_HOOKS
    },
};

fn has_body(n: Node) -> bool {
    child_of(n, "function_body").is_some() || child_of(n, "statements").is_some()
}

/// Declarations name no field: the first identifier child, or the keyword of an unnamed one.
fn name<'t>(n: Node<'t>, _: &[u8]) -> Option<Option<Node<'t>>> {
    if n.child_by_field_name("name").is_some() {
        return None;
    }
    let mut c = n.walk();
    n.children(&mut c)
        .find(|k| {
            matches!(
                k.kind(),
                "simple_identifier" | "type_identifier" | "constructor" | "get" | "set"
            )
        })
        .map(Some)
}

/// Default values and modifiers are siblings of `parameter`, so only parameters are counted.
fn params(n: Node, _: &[u8]) -> Option<u32> {
    if n.kind() == "setter" {
        return Some(count_kind(n, "parameter_with_optional_type"));
    }
    let list = child_of(n, "function_value_parameters");
    Some(list.map_or(0, |p| count_kind(p, "parameter")))
}

/// Loop and catch bodies nest, as does everything inside a lambda.
fn nests(p: Node, role: Role, c: Node) -> Option<bool> {
    match role {
        Role::Loop | Role::Catch => {
            Some(matches!(c.kind(), "control_structure_body" | "statements"))
        }
        _ => bare_lambda(p, role, c),
    }
}

fn else_entry(n: Node, _: &[u8]) -> bool {
    n.child(0).is_some_and(|c| c.kind() == "else")
}

/// `break@label` and `continue@label`.
fn labeled(n: Node, src: &[u8]) -> bool {
    let text = &src[n.byte_range()];
    text.starts_with(b"break@") || text.starts_with(b"continue@")
}

fn callee<'t, 'a>(n: Node<'t>, src: &'a [u8]) -> Option<Callee<'t, 'a>> {
    let suffix = child_of(n, "call_suffix")?;
    let args = child_of(suffix, "value_arguments");
    callee_span(src, n.start_byte(), suffix.start_byte(), args)
}

fn imports(tree: &Tree, src: &[u8]) -> Vec<Import> {
    let list = child_of(tree.root_node(), "import_list");
    list.map_or_else(Vec::new, |l| {
        named(l)
            .filter_map(|n| jvm_import(text(n, src), line(n)))
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use crate::langs::test::*;
    use crate::model::Lang;

    #[test]
    fn if_chain_loops_and_bool_sequences() {
        let m = file(
            "A.kt",
            Lang::Kotlin,
            "class A {
  @Test
  fun m(a: Int, b: Int = 1, vararg r: String): Int {
    if (a > 0 && b > 0 && a < 9 || b < 3) {
      return 1
    } else if (a == 1) {
      return 2
    } else {
      return 3
    }
  }

  fun loops(xs: List<Int>) {
    outer@ for (x in xs) {
      while (x > 0) {
        if (x == 2) { continue@outer }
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
    fn when_try_lambda_and_accessors() {
        let m = file(
            "A.kt",
            Lang::Kotlin,
            "class A(val x: Int) {
  constructor() : this(1) { if (x > 0) {} }

  val p: Int
    get() = x ?: 0

  fun w(a: Int) {
    when (a) {
      1 -> f()
      2 -> g()
      else -> h()
    }
    try { run() } catch (e: Exception) { if (a > 0) {} }
    xs.forEach { if (it > 0) {} }
    val v = if (a > 0) 1 else 2
  }
}
",
        );
        assert_eq!(func(&m, "A.constructor").ccn, 2);
        assert_eq!(func(&m, "A.get").ccn, 2);
        let f = func(&m, "A.w");
        assert_eq!(f.ccn, 7);
        assert_eq!(f.cognitive, 8);
    }

    #[test]
    fn clock_and_imports() {
        let m = file(
            "A.kt",
            Lang::Kotlin,
            "package a
import a.b.C
import a.e.*
import x.Y as Z

suspend fun t() {
  delay(100)
  Thread.sleep(1)
  System.currentTimeMillis()
}
",
        );
        let f = func(&m, "t");
        assert_eq!((f.sleeps, f.clock_reads), (2, 1));
        let specs = specs(&m);
        assert_eq!(specs, ["a/b/C", "a/e", "x/Y"]);
        let m = file(
            "A.kt",
            Lang::Kotlin,
            "fun t() = runTest {\n  delay(100)\n}\n",
        );
        assert_eq!(func(&m, "t").sleeps, 0);
    }
}
