use super::*;

pub(crate) static SPEC: Spec = Spec {
    language: tree_sitter_hcl::LANGUAGE,
    roles: &[
        ("comment", Role::Comment),
        ("identifier", Role::Ident),
        ("numeric_lit", Role::Lit),
        ("bool_lit", Role::Lit),
        ("null_lit", Role::Lit),
        ("template_literal", Role::Lit),
        ("conditional", Role::Ternary),
        ("for_expr", Role::Loop),
        ("function_call", Role::Call),
    ],
    unnamed: &[],
    ccn: &["&&", "||"],
    bool_ops: &[],
    fields: &[],
    comment: HCL,
    clock: &[],
    fake: &[],
    imports: Some(imports),
    hooks: Hooks {
        visit: Some(visit),
        hooked: &[
            "conditional",
            "for_expr",
            "for_cond",
            "template_if",
            "template_for",
            "binary_operation",
        ],
        sig: Some(sig),
        nests: Some(nests),
        ..FUNCTIONAL
    },
};

fn operator<'a>(n: Node, src: &'a [u8]) -> Option<&'a str> {
    if n.kind() != "binary_operation" {
        return None;
    }
    let mut c = n.walk();
    n.children(&mut c)
        .filter(|k| !k.is_named())
        .map(|k| text(k, src))
        .find(|o| matches!(*o, "&&" | "||"))
}

fn visit(n: Node, _: Role, _: Option<Node>, src: &[u8]) -> Visit {
    match n.kind() {
        "conditional" | "for_expr" | "for_cond" | "template_if" | "template_for" => decision(None),
        "binary_operation" => Visit {
            cog: operator(n, src).and_then(|o| sequence(n, o, operator, src)),
            ..Default::default()
        },
        _ => Visit::default(),
    }
}

fn sig<'t>(n: Node<'t>, _: &[u8]) -> Option<Sig<'t>> {
    Some(Sig::new(n, None, 0))
}

fn nests(_: Node, _: Role, _: Node) -> Option<bool> {
    Some(false)
}

/// The string of a `source = "..."` attribute.
fn source<'a>(block: Node, src: &'a [u8]) -> Option<(&'a str, u32)> {
    let body = child_of(block, "body")?;
    let attr = named(body).find(|a| {
        a.kind() == "attribute" && a.named_child(0).is_some_and(|k| text(k, src) == "source")
    })?;
    let value = attr.named_child(1)?;
    let v = text(value, src)
        .trim()
        .strip_prefix('"')?
        .strip_suffix('"')?;
    (!v.contains("${")).then_some((v, line(attr)))
}

/// `source` of each `module` block: a local directory, or a registry or remote module.
fn imports(tree: &Tree, src: &[u8]) -> Vec<Import> {
    let mut out = Vec::new();
    let Some(body) = child_of(tree.root_node(), "body") else {
        return out;
    };
    for b in named(body) {
        if b.kind() == "block"
            && b.named_child(0).is_some_and(|k| text(k, src) == "module")
            && let Some((v, at)) = source(b, src)
        {
            out.push(import(v.trim_end_matches('/'), at));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use crate::langs::test::*;
    use crate::model::Lang;

    const SRC: &str = r#"# comment
// comment
/* block */
module "vpc" {
  source = "./modules/vpc"
  count  = var.a && var.b ? 1 : 0
  x      = [for s in var.l : upper(s) if s != ""]
}

module "eks" {
  source = "terraform-aws-modules/eks/aws"
}
"#;

    #[test]
    fn lines_and_imports() {
        let m = file("a.tf", Lang::Hcl, SRC);
        assert_eq!(m.functions.len(), 0);
        assert_eq!((m.lines.code, m.lines.comment, m.lines.blank), (8, 3, 1));
        assert_eq!(
            specs(&m),
            ["./modules/vpc", "terraform-aws-modules/eks/aws"]
        );
        ignores("a.tf", "#");
        ignores("a.tf", "//");
    }
}
