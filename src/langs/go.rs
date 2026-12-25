use super::*;

pub(crate) static SPEC: Spec = Spec {
    language: tree_sitter_go::LANGUAGE,
    roles: &[
        ("comment", Role::Comment),
        ("identifier", Role::Ident),
        ("field_identifier", Role::Ident),
        ("type_identifier", Role::Ident),
        ("package_identifier", Role::Ident),
        ("label_name", Role::Ident),
        ("int_literal", Role::Lit),
        ("float_literal", Role::Lit),
        ("imaginary_literal", Role::Lit),
        ("rune_literal", Role::Lit),
        ("interpreted_string_literal", Role::Lit),
        ("raw_string_literal", Role::Lit),
        ("function_declaration", Role::Func),
        ("method_declaration", Role::Func),
        ("func_literal", Role::Func),
        ("type_declaration", Role::Class),
        ("if_statement", Role::If),
        ("for_statement", Role::Loop),
        ("expression_switch_statement", Role::Switch),
        ("type_switch_statement", Role::Switch),
        ("select_statement", Role::Switch),
        ("binary_expression", Role::BinOp),
        ("call_expression", Role::Call),
        ("break_statement", Role::Jump),
        ("continue_statement", Role::Jump),
        ("goto_statement", Role::Jump),
        ("expression_statement", Role::ExprStmt),
        ("block", Role::Block),
        ("parenthesized_expression", Role::Paren),
    ],
    unnamed: &[],
    ccn: &["if", "for", "case", "&&", "||"],
    bool_ops: &["&&", "||"],
    fields: &[("object", "operand"), ("attr", "field")],
    comment: SLASH,
    clock: &[
        ("time.Sleep", Kind::Sleep),
        ("time.After", Kind::Sleep),
        ("time.Tick", Kind::Sleep),
        ("time.NewTimer", Kind::Sleep),
        ("time.NewTicker", Kind::Sleep),
        ("time.Now", Kind::Read),
        ("time.Since", Kind::Read),
        ("time.Until", Kind::Read),
    ],
    fake: &["clockwork.NewFakeClock", "synctest.Run", "synctest.Test"],
    imports: Some(imports),
    hooks: Hooks {
        sig: Some(func),
        ..NO_HOOKS
    },
};

/// Declarations and literals with a body; `a, b int` is two parameters.
fn func<'t>(n: Node<'t>, _: &[u8]) -> Option<Sig<'t>> {
    n.child_by_field_name("body")?;
    let params = n.child_by_field_name("parameters").map_or(0, |list| {
        named(list)
            .filter(|p| p.kind() != "comment")
            .map(|p| {
                let mut c = p.walk();
                p.children_by_field_name("name", &mut c).count().max(1) as u32
            })
            .sum()
    });
    Some(Sig::new(n, n.child_by_field_name("name"), params))
}

/// `import "a/b"` and each spec of `import ( ... )`.
fn imports(tree: &Tree, src: &[u8]) -> Vec<Import> {
    let mut out = Vec::new();
    for decl in named(tree.root_node()).filter(|n| n.kind() == "import_declaration") {
        let mut stack = vec![decl];
        while let Some(n) = stack.pop() {
            if n.kind() != "import_spec" {
                stack.extend(named(n));
            } else if let Some(p) = n.child_by_field_name("path") {
                out.push(import(text(p, src).trim_matches(['"', '`']), line(p)));
            }
        }
    }
    out.sort_by_key(|i| i.line);
    out
}

#[cfg(test)]
mod tests {
    use crate::langs::test::*;
    use crate::model::Lang;

    #[test]
    fn grouped_and_unnamed_params() {
        let m = file(
            "a.go",
            Lang::Go,
            "package p\nfunc f(a, b int, c ...string) (x, y int) { g := func(d, e int) {}; return }\n\
             func (r *T) M(int, string) {}\n",
        );
        assert_eq!(arities(&m), [("f", 3), ("f.(anonymous)", 2), ("M", 2)]);
    }

    #[test]
    fn complexity() {
        let f = file(
            "a.go",
            Lang::Go,
            "package p\nfunc f(a, b bool, ch chan int) {\n\
             outer:\n\
               for {                          // 1\n\
                 if a && b || a {             // 2 + 2\n\
                   continue outer             // 1\n\
                 } else if a {                // 1\n\
                 } else {                     // 1\n\
                   switch {                   // 3\n\
                   case a:\n\
                   }\n\
                   select { case <-ch: }      // 3\n\
                 }\n\
               }\n\
             }\n",
        )
        .functions;
        assert_eq!(f[0].cognitive, 1 + 2 + 2 + 1 + 1 + 1 + 3 + 3);
        assert_eq!(f[0].ccn, 8);
    }
}
