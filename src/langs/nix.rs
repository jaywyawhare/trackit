use super::*;

pub(crate) static SPEC: Spec = Spec {
    language: tree_sitter_nix::LANGUAGE,
    roles: &[
        ("comment", Role::Comment),
        ("identifier", Role::Ident),
        ("integer_expression", Role::Lit),
        ("float_expression", Role::Lit),
        ("string_fragment", Role::Lit),
        ("path_fragment", Role::Lit),
        ("uri_expression", Role::Lit),
        ("spath_expression", Role::Lit),
        ("escape_sequence", Role::StrPart),
        ("dollar_escape", Role::StrPart),
        ("function_expression", Role::Lambda),
        ("if_expression", Role::If),
        ("binary_expression", Role::BinOp),
    ],
    unnamed: &[],
    ccn: &["if", "&&", "||"],
    bool_ops: &["&&", "||"],
    fields: &[],
    comment: HASH,
    clock: &[("builtins.currentTime", Kind::Read)],
    fake: &[],
    imports: Some(imports),
    hooks: Hooks {
        visit: Some(visit),
        hooked: &["binding", "function_expression", "select_expression"],
        sig: Some(sig),
        nests: Some(nests),
        callee: Some(callee),
        ..FUNCTIONAL
    },
};

fn lambda_of(binding: Node) -> Option<Node> {
    binding
        .child_by_field_name("expression")
        .filter(|e| e.kind() == "function_expression")
}

fn visit(n: Node, _: Role, up: Option<Node>, src: &[u8]) -> Visit {
    match n.kind() {
        "binding" if lambda_of(n).is_some() => role(Role::Func),
        "function_expression" if matches!(kind_of(up), "binding" | "function_expression") => {
            role(Role::None)
        }
        "select_expression" if text(n, src) == "builtins.currentTime" => role(Role::Call),
        _ => Visit::default(),
    }
}

fn sig<'t>(n: Node<'t>, _: &[u8]) -> Option<Sig<'t>> {
    let mut params = 0;
    let mut l = lambda_of(n);
    while let Some(f) = l {
        params += f
            .child_by_field_name("formals")
            .map_or(1, |formals| count_kind(formals, "formal"));
        l = f
            .child_by_field_name("body")
            .filter(|b| b.kind() == "function_expression");
    }
    Some(Sig::new(n, n.child_by_field_name("attrpath"), params))
}

fn nests(p: Node, role: Role, c: Node) -> Option<bool> {
    Some(match role {
        Role::If => {
            is_field(p, "consequence", c)
                || (is_field(p, "alternative", c) && c.kind() != "if_expression")
        }
        Role::Lambda => is_field(p, "body", c),
        _ => false,
    })
}

fn callee<'t, 'a>(n: Node<'t>, src: &'a [u8]) -> Option<Callee<'t, 'a>> {
    callee_span(src, n.start_byte(), n.end_byte(), None)
}

/// A literal path as a relative spec; interpolated paths are not resolvable.
fn path(n: Node, src: &[u8]) -> Option<String> {
    if n.kind() != "path_expression" || child_of(n, "interpolation").is_some() {
        return None;
    }
    let p = text(n, src);
    Some(if p.starts_with('.') || p.starts_with('/') {
        p.to_string()
    } else {
        format!("./{p}")
    })
}

/// `import ./x`, `callPackage ./x` and the paths of an `imports = [ ... ]` list.
fn imports(tree: &Tree, src: &[u8]) -> Vec<Import> {
    let mut out = Vec::new();
    each(tree, |n| match n.kind() {
        "apply_expression" => {
            let takes_path = n.child_by_field_name("function").is_some_and(|f| {
                let f = text(f, src);
                f == "import" || f == "builtins.import" || f.ends_with("callPackage")
            });
            if takes_path
                && let Some(a) = n.child_by_field_name("argument")
                && let Some(p) = path(a, src)
            {
                out.push(import(&p, line(a)));
            }
        }
        "binding"
            if n.child_by_field_name("attrpath")
                .is_some_and(|a| text(a, src) == "imports") =>
        {
            let mut list = n.child_by_field_name("expression");
            while let Some(b) = list.filter(|l| l.kind() == "binary_expression") {
                list = b.child_by_field_name("left");
            }
            if let Some(list) = list.filter(|l| l.kind() == "list_expression") {
                for e in named(list) {
                    if let Some(p) = path(e, src) {
                        out.push(import(&p, line(e)));
                    }
                }
            }
        }
        _ => {}
    });
    out
}

#[cfg(test)]
mod tests {
    use crate::langs::test::*;
    use crate::model::Lang;

    const SRC: &str = r#"{ lib, pkgs ? null, ... }:
# comment
/* block */
let
  f = x: y: if x && y || !x then import ./a.nix else if y then 1 else builtins.currentTime;
  g = { a, b ? 2 }: map (v: if v then a else b) [ 1 ];
  s = ''
    # not a comment ${if true then "a" else "b"}
  '';
in {
  imports = [ ./b.nix ../c lib.x ];
  x = callPackage ./d.nix { };
}
"#;

    #[test]
    fn metrics() {
        let m = file("a.nix", Lang::Nix, SRC);
        assert_eq!(scores(&m, "f"), (5, 5, 2, 1));
        assert_eq!(scores(&m, "g"), (2, 3, 2, 1));
        assert_eq!(func(&m, "f").clock_reads, 1);
        assert_eq!(m.functions.len(), 2);
        assert_eq!(m.lines.comment, 2);
    }

    #[test]
    fn imports_and_suppression() {
        let m = file("a.nix", Lang::Nix, SRC);
        assert_eq!(specs(&m), ["./a.nix", "./b.nix", "../c", "./d.nix"]);
        ignores("a.nix", "#");
    }
}
