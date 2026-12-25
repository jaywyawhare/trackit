use super::*;

pub(crate) static SPEC: Spec = Spec {
    language: tree_sitter_scala::LANGUAGE,
    roles: &[
        ("comment", Role::Comment),
        ("block_comment", Role::Comment),
        ("identifier", Role::Ident),
        ("type_identifier", Role::Ident),
        ("string", Role::Lit),
        ("interpolated_string_expression", Role::Lit),
        ("character_literal", Role::Lit),
        ("integer_literal", Role::Lit),
        ("floating_point_literal", Role::Lit),
        ("function_definition", Role::Func),
        ("lambda_expression", Role::Lambda),
        ("class_definition", Role::Class),
        ("object_definition", Role::Class),
        ("trait_definition", Role::Class),
        ("enum_definition", Role::Class),
        ("package_object", Role::Class),
        ("if_expression", Role::If),
        ("for_expression", Role::Loop),
        ("while_expression", Role::Loop),
        ("do_while_expression", Role::Loop),
        ("match_expression", Role::Switch),
        ("catch_clause", Role::Catch),
        ("infix_expression", Role::BinOp),
        ("call_expression", Role::Call),
        ("block", Role::Block),
        ("indented_block", Role::Block),
        ("case_block", Role::Block),
        ("indented_cases", Role::Block),
        ("parenthesized_expression", Role::Paren),
    ],
    unnamed: &[],
    ccn: &["if", "for", "while", "case", "catch"],
    bool_ops: &[],
    fields: &[("object", "value"), ("attr", "field")],
    comment: SLASH,
    clock: &[
        ("Thread.sleep", Kind::Sleep),
        ("SECONDS.sleep", Kind::Sleep),
        ("MILLISECONDS.sleep", Kind::Sleep),
        ("IO.sleep", Kind::Sleep),
        ("ZIO.sleep", Kind::Sleep),
        ("System.currentTimeMillis", Kind::Read),
        ("System.nanoTime", Kind::Read),
        ("Instant.now", Kind::Read),
        ("LocalDate.now", Kind::Read),
        ("LocalDateTime.now", Kind::Read),
        ("ZonedDateTime.now", Kind::Read),
        ("OffsetDateTime.now", Kind::Read),
    ],
    fake: &[
        "TestControl",
        "TestClock",
        "TestScheduler",
        "FakeClock",
        "Clock.fixed",
    ],
    imports: Some(imports),
    hooks: Hooks {
        params: Some(params),
        name_line: true,
        nests: Some(bare_lambda),
        ops: Ops::Text,
        ..NO_HOOKS
    },
};

/// Parameters of every explicit list; `implicit` and `using` lists are not passed by callers.
fn params(n: Node, _: &[u8]) -> Option<u32> {
    let mut c = n.walk();
    let lists = n.children_by_field_name("parameters", &mut c);
    let explicit = lists.filter(|list| {
        let mut c2 = list.walk();
        !list
            .children(&mut c2)
            .any(|k| matches!(k.kind(), "implicit" | "using"))
    });
    Some(explicit.map(|list| count_kind(list, "parameter")).sum())
}

fn imports(tree: &Tree, src: &[u8]) -> Vec<Import> {
    scan(tree, |n, out| {
        if n.kind() == "import_declaration" {
            let text = text(n, src);
            expand(text.strip_prefix("import").unwrap_or(text), line(n), out);
            return false;
        }
        matches!(
            n.kind(),
            "compilation_unit" | "package_clause" | "package_object" | "template_body"
        ) || n.kind().ends_with("_definition")
    })
}

/// One spec per imported name of `a.b.{C, D => E, _}, x.Y`; wildcards name the package.
fn expand(text: &str, line: u32, out: &mut Vec<Import>) {
    let mut depth = 0;
    let mut start = 0;
    for (i, b) in text.bytes().chain([b',']).enumerate() {
        match b {
            b'{' => depth += 1,
            b'}' => depth -= 1,
            b',' if depth == 0 => {
                clause(&text[start..i.min(text.len())], line, out);
                start = i + 1;
            }
            _ => {}
        }
    }
}

fn clause(text: &str, line: u32, out: &mut Vec<Import>) {
    let (prefix, names) = match text.split_once('{') {
        Some((p, rest)) => (p, rest.trim_end().trim_end_matches('}')),
        None => match text.rsplit_once('.') {
            Some((p, last)) => (p, last),
            None => ("", text),
        },
    };
    let prefix: String = prefix
        .split('.')
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "_root_")
        .collect::<Vec<_>>()
        .join("/");
    for name in names.split(',') {
        let name = name.split("=>").next().unwrap_or(name);
        let name = name.split(" as ").next().unwrap_or(name).trim();
        let spec = match name {
            "_" | "*" | "given" | "" => prefix.clone(),
            _ if prefix.is_empty() => name.to_string(),
            _ => format!("{prefix}/{name}"),
        };
        if !spec.is_empty() && out.last().is_none_or(|i| i.line != line || i.spec != spec) {
            out.push(import(&spec, line));
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::langs::test::*;
    use crate::model::Lang;

    #[test]
    fn if_chain_loops_and_bool_sequences() {
        let m = file(
            "A.scala",
            Lang::Scala,
            "class A {
  def m(a: Int, b: Int)(c: Int)(implicit x: X): Int = {
    if (a > 0 && b > 0 && a < 9 || b < 3) { 1 }
    else if (a == 1) { 2 }
    else { 3 }
  }
  def loops(xs: List[Int]): Unit =
    for (x <- xs) {
      while (x > 0) {
        if (x == 2) { f() }
      }
    }
}
",
        );
        let f = func(&m, "A.m");
        assert_eq!((f.ccn, f.params), (6, 3));
        assert_eq!((f.cognitive, f.max_nesting), (5, 1));
        let f = func(&m, "A.loops");
        assert_eq!((f.ccn, f.cognitive, f.max_nesting), (4, 6, 3));
    }

    #[test]
    fn match_try_lambda() {
        let m = file(
            "A.scala",
            Lang::Scala,
            "object O {
  def t(a: Int): Unit = {
    a match {
      case 1 => f()
      case _ => g()
    }
    try { run() }
    catch { case e: Exception => if (a > 0) f() }
    xs.map(x => if (x > 0) x else 0)
  }
}
",
        );
        let f = func(&m, "O.t");
        assert_eq!(f.ccn, 7);
        assert_eq!(f.cognitive, 7);
    }

    #[test]
    fn clock_and_imports() {
        let m = file(
            "A.scala",
            Lang::Scala,
            "package a
import a.b.C
import a.e._
import a.f.{G, H => I}, x.y.*
object T {
  def t(): Unit = {
    Thread.sleep(1)
    Instant.now()
  }
}
",
        );
        let f = func(&m, "T.t");
        assert_eq!((f.sleeps, f.clock_reads), (1, 1));
        let specs = specs(&m);
        assert_eq!(specs, ["a/b/C", "a/e", "a/f/G", "a/f/H", "x/y"]);
    }
}
