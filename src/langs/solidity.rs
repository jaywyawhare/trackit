use super::*;

pub(crate) static SPEC: Spec = Spec {
    language: tree_sitter_solidity::LANGUAGE,
    roles: &[
        ("comment", Role::Comment),
        ("identifier", Role::Ident),
        ("number_literal", Role::Lit),
        ("string", Role::Lit),
        ("string_literal", Role::Lit),
        ("hex_string_literal", Role::Lit),
        ("unicode_string_literal", Role::Lit),
        ("boolean_literal", Role::Lit),
        ("yul_decimal_number", Role::Lit),
        ("yul_hex_number", Role::Lit),
        ("yul_string_literal", Role::Lit),
        ("statement", Role::Wrap),
        ("expression", Role::Wrap),
        ("function_definition", Role::Func),
        ("constructor_definition", Role::Func),
        ("fallback_receive_definition", Role::Func),
        ("modifier_definition", Role::Func),
        ("yul_function_definition", Role::Func),
        ("contract_declaration", Role::Class),
        ("library_declaration", Role::Class),
        ("interface_declaration", Role::Class),
        ("if_statement", Role::If),
        ("yul_if_statement", Role::If),
        ("for_statement", Role::Loop),
        ("while_statement", Role::Loop),
        ("do_while_statement", Role::Loop),
        ("yul_for_statement", Role::Loop),
        ("yul_switch_statement", Role::Switch),
        ("catch_clause", Role::Catch),
        ("ternary_expression", Role::Ternary),
        ("binary_expression", Role::BinOp),
        ("call_expression", Role::Call),
        ("block_statement", Role::Block),
        ("function_body", Role::Block),
        ("parenthesized_expression", Role::Paren),
    ],
    unnamed: &[("?", Role::Question)],
    ccn: &["if", "for", "while", "case", "catch", "&&", "||"],
    bool_ops: &["&&", "||"],
    fields: &[("consequence", "body"), ("attr", "property")],
    comment: SLASH,
    clock: &[],
    fake: &[],
    imports: Some(imports),
    hooks: Hooks {
        sig: Some(func),
        slot: Some(slot),
        ..NO_HOOKS
    },
};

fn func<'t>(n: Node<'t>, _: &[u8]) -> Option<Sig<'t>> {
    let mut c = n.walk();
    let (name, params) = if n.kind() == "yul_function_definition" {
        let mut ids = n
            .children(&mut c)
            .take_while(|k| k.kind() != ")")
            .filter(|k| k.kind() == "yul_identifier");
        (ids.next(), ids.count())
    } else {
        n.child_by_field_name("body")?;
        let params = n
            .children(&mut c)
            .filter(|k| k.kind() == "parameter")
            .count();
        (n.child_by_field_name("name").or_else(|| n.child(0)), params)
    };
    Some(Sig::new(n, name, params as u32))
}

/// `else`, ternary arms and Yul blocks carry no usable field.
fn slot(_: Node, parent: Role, n: Node) -> Option<Slot> {
    let after = |kinds: &[&str]| n.prev_sibling().is_some_and(|p| kinds.contains(&p.kind()));
    match (parent, n.kind()) {
        (Role::If, "statement") => after(&["else"]).then_some(Slot::Alternative),
        (Role::If, "yul_block") => Some(Slot::Consequence),
        (Role::Loop | Role::Switch, "yul_block") => Some(Slot::Body),
        (Role::Ternary, _) => after(&["?", ":"]).then_some(Slot::Consequence),
        _ => None,
    }
}

/// The path of every `import`, as written.
fn imports(tree: &Tree, src: &[u8]) -> Vec<Import> {
    named(tree.root_node())
        .filter(|n| n.kind() == "import_directive")
        .filter_map(|d| d.child_by_field_name("source"))
        .map(|p| import(text(p, src).trim_matches(['"', '\'']), line(p)))
        .collect()
}

#[cfg(test)]
mod tests {
    use crate::langs::test::*;
    use crate::model::Lang;

    #[test]
    fn declarations() {
        let m = file(
            "a.sol",
            Lang::Solidity,
            "contract D {\n\
               modifier only(uint a) { _; }\n\
               constructor(uint a, uint b) A(a) payable {}\n\
               fallback() external {}\n\
               function f(uint a, uint) public returns (uint r, uint s) {\n\
                 assembly { function y(a, b) -> c {} }\n\
               }\n\
               function g() external virtual;\n\
             }\n",
        );
        assert_eq!(
            arities(&m),
            [
                ("D.only", 1),
                ("D.constructor", 2),
                ("D.fallback", 0),
                ("D.f", 2),
                ("D.f.y", 2),
            ]
        );
    }

    #[test]
    fn complexity() {
        let f = file(
            "a.sol",
            Lang::Solidity,
            "contract C {\n\
             function f(uint a, bool b) public {\n\
               if (a > 0 && b && a < 3 || b) {   // 1 + 2\n\
               } else if (b) {                   // 1\n\
               } else {                          // 1\n\
                 for (uint i; i < 1; i++) {      // 2\n\
                   while (b) {                   // 3\n\
                     do {} while (b);            // 4\n\
                   }\n\
                 }\n\
               }\n\
               try this.g() {} catch {           // 1\n\
                 a = a > 1 ? 2 : 3;              // 2\n\
               }\n\
               assembly { if x { for {} 1 {} {} } }  // 1 + 2\n\
             }\n\
             }\n",
        )
        .functions;
        assert_eq!(f[0].cognitive, 3 + 1 + 1 + 2 + 3 + 4 + 1 + 2 + 1 + 2);
        assert_eq!(f[0].ccn, 13);
    }

    #[test]
    fn import_specs() {
        let src = "import \"./A.sol\";\nimport {B} from \"../B.sol\";\nimport * as C from \"@oz/C.sol\";\n";
        let m = file("a.sol", Lang::Solidity, src);
        let got = specs(&m);
        assert_eq!(got, ["./A.sol", "../B.sol", "@oz/C.sol"]);
    }
}
