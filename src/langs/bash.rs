use super::*;

pub(crate) static SPEC: Spec = Spec {
    language: tree_sitter_bash::LANGUAGE,
    roles: &[
        ("comment", Role::Comment),
        ("variable_name", Role::Ident),
        ("word", Role::Ident),
        ("special_variable_name", Role::Ident),
        ("number", Role::Lit),
        ("raw_string", Role::Lit),
        ("ansi_c_string", Role::Lit),
        ("string", Role::Tmpl),
        ("string_content", Role::StrPart),
        ("heredoc_content", Role::StrPart),
        ("function_definition", Role::Func),
        ("if_statement", Role::If),
        ("elif_clause", Role::Elif),
        ("else_clause", Role::Else),
        ("for_statement", Role::Loop),
        ("c_style_for_statement", Role::Loop),
        ("while_statement", Role::Loop),
        ("case_statement", Role::Switch),
        ("case_item", Role::Param),
        ("ternary_expression", Role::Ternary),
        ("list", Role::BinOp),
        ("binary_expression", Role::BinOp),
        ("command", Role::Call),
        ("parenthesized_expression", Role::Paren),
        ("compound_statement", Role::Block),
    ],
    unnamed: &[],
    ccn: &["if", "elif", "for", "while", "until", "&&", "||"],
    bool_ops: &["&&", "||"],
    fields: &[],
    comment: HASH,
    clock: &[
        ("sleep", Kind::Sleep),
        ("usleep", Kind::Sleep),
        ("date", Kind::Read),
    ],
    fake: &["faketime"],
    imports: Some(imports),
    hooks: Hooks {
        visit: Some(visit),
        slot: Some(slot),
        ops: Ops::Loose,
        operator: Some(operator),
        callee: Some(callee),
        target: Some(target),
        ..NO_HOOKS
    },
};

fn visit(node: Node, kind: Role, _: Option<Node>, src: &[u8]) -> Visit {
    let catch_all = || {
        node.child_by_field_name("value")
            .is_some_and(|v| &src[v.byte_range()] == b"*")
    };
    match kind {
        Role::Param if catch_all() => role(Role::None),
        Role::BinOp if node.kind() == "list" && operator(node).is_none() => role(Role::None),
        _ => Visit::default(),
    }
}

/// A `list` is a boolean operation only when joined by `&&` or `||`.
fn operator(node: Node) -> Option<Node> {
    node.child(1).filter(|c| matches!(c.kind(), "&&" | "||"))
}

fn slot(parent: Node, role: Role, child: Node) -> Option<Slot> {
    if !child.is_named() {
        return None;
    }
    match role {
        Role::If if !matches!(child.kind(), "elif_clause" | "else_clause") => {
            (!is_field(parent, "condition", child)).then_some(Slot::Consequence)
        }
        Role::Elif => (parent.named_child(0) != Some(child)).then_some(Slot::Consequence),
        Role::Switch if child.kind() == "case_item" => Some(Slot::Body),
        _ => None,
    }
}

fn command_word(node: Node) -> Option<Node> {
    node.child_by_field_name("name")?.named_child(0)
}

fn callee<'t, 'a>(node: Node<'t>, src: &'a [u8]) -> Option<Callee<'t, 'a>> {
    let name = command_word(node)?;
    let arg = node
        .child_by_field_name("argument")
        .map(|a| &src[a.byte_range()]);
    Some((&src[name.byte_range()], Args::First(arg)))
}

fn target<'t>(node: Node<'t>, _: Ancestors<'t>, _: bool, _: &[u8]) -> Option<(bool, Node<'t>)> {
    command_word(node).map(|n| (false, n))
}

/// `source x` and `. x`; a leading `$DIR/` or `$(dirname ..)/` is read as the script's own directory.
fn imports(tree: &Tree, src: &[u8]) -> Vec<Import> {
    scan(tree, |n, out| {
        if n.kind() == "command"
            && command_word(n)
                .is_some_and(|w| matches!(&src[w.byte_range()], b"source" | b"." | b"\\."))
            && let Some(a) = n.child_by_field_name("argument")
            && let Some(spec) = sourced(text(a, src))
        {
            out.push(import(&spec, line(n)));
        }
        true
    })
}

fn sourced(arg: &str) -> Option<String> {
    let s = arg.replace(['"', '\''], "");
    if !s.starts_with('$') {
        return (!s.is_empty() && !s.starts_with(['<', '/'])).then_some(s);
    }
    let rest = match s.rfind(')') {
        Some(i) => &s[i + 1..],
        None => &s[s.find('/')?..],
    };
    let rest = rest.strip_prefix('/')?;
    (!rest.is_empty() && !rest.contains('$')).then(|| format!("./{rest}"))
}

#[cfg(test)]
mod tests {
    use crate::langs::test::*;
    use crate::model::Lang;

    #[test]
    fn branches_and_lists() {
        let m = file(
            "t.sh",
            Lang::Bash,
            "f() {\n  if [ -n \"$1\" ] && [[ $2 || $3 ]]; then\n    echo\n  elif true; then\n    :\n  else\n    :\n  fi\n  a && b && c || d\n}\n",
        );
        let f = func(&m, "f");
        assert_eq!(f.ccn, 8);
        assert_eq!(f.cognitive, 7);
    }

    #[test]
    fn loops_and_case() {
        let m = file(
            "t.sh",
            Lang::Bash,
            "function g {\n  for i in *; do\n    while read l; do\n      case $l in\n        a|b) if x; then :; fi ;;\n        c) ;;\n        *) ;;\n      esac\n    done\n  done\n  until x; do :; done\n  for ((i=0;i<3;i++)); do :; done\n}\n",
        );
        let f = func(&m, "g");
        assert_eq!(f.ccn, 8);
        assert_eq!(f.cognitive, 12);
        assert_eq!(f.max_nesting, 4);
    }

    #[test]
    fn recursion_and_clock() {
        let m = file(
            "t.sh",
            Lang::Bash,
            "r() { r; }\nf() { sleep 1; sleep 0; usleep 5; x=$(date +%s); echo \"$(date)\"; }\n",
        );
        assert_eq!(func(&m, "r").cognitive, 1);
        let f = func(&m, "f");
        assert_eq!((f.sleeps, f.clock_reads), (2, 2));
    }

    #[test]
    fn sources() {
        let m = file(
            "t.sh",
            Lang::Bash,
            "\\. \"$NVM_DIR/nvm.sh\"\nsource ./x.sh\n. \"$DIR/y.sh\"\n. \"$(dirname \"$0\")/z.sh\"\nsource \"$F\"\necho source a\n",
        );
        let specs = specs(&m);
        assert_eq!(specs, ["./nvm.sh", "./x.sh", "./y.sh", "./z.sh"]);
    }

    #[test]
    fn ignore_comment() {
        let d = crate::suppress::parse_inline("t.sh", b"# trackit-ignore: complexity/ccn why\n");
        assert_eq!(d.len(), 1);
    }
}
