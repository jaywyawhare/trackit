use super::*;

pub(crate) static SPEC: Spec = Spec {
    language: tree_sitter_powershell::LANGUAGE,
    roles: &[
        ("comment", Role::Comment),
        ("variable", Role::Ident),
        ("simple_name", Role::Ident),
        ("function_name", Role::Ident),
        ("command_name", Role::Ident),
        ("generic_token", Role::Ident),
        ("type_identifier", Role::Ident),
        ("command_parameter", Role::Ident),
        ("decimal_integer_literal", Role::Lit),
        ("hexadecimal_integer_literal", Role::Lit),
        ("real_literal", Role::Lit),
        ("string_literal", Role::Tmpl),
        ("function_statement", Role::Func),
        ("class_method_definition", Role::Func),
        ("class_statement", Role::Class),
        ("script_block_expression", Role::Lambda),
        ("if_statement", Role::If),
        ("elseif_clause", Role::Elif),
        ("else_clause", Role::Else),
        ("for_statement", Role::Loop),
        ("foreach_statement", Role::Loop),
        ("while_statement", Role::Loop),
        ("do_statement", Role::Loop),
        ("switch_statement", Role::Switch),
        ("switch_clause", Role::Param),
        ("catch_clause", Role::Catch),
        ("trap_statement", Role::Catch),
        ("logical_expression", Role::BinOp),
        ("pipeline_chain_tail", Role::BinOp),
        ("command", Role::Call),
        ("member_access", Role::Call),
        ("invokation_expression", Role::Call),
        ("parenthesized_expression", Role::Paren),
        ("statement_block", Role::Block),
    ],
    unnamed: &[],
    ccn: &[
        "if", "elseif", "for", "foreach", "while", "until", "catch", "trap", "-and", "-or", "-xor",
        "&&", "||",
    ],
    bool_ops: &["-and", "-or", "-xor", "&&", "||"],
    fields: &[],
    comment: Comment {
        line: &["#"],
        block: &["<#"],
        preamble: &["["],
    },
    clock: &[
        ("Start-Sleep", Kind::Sleep),
        ("Get-Date", Kind::Read),
        ("Thread.Sleep", Kind::Sleep),
        ("DateTime.Now", Kind::Read),
    ],
    fake: &["Mock Get-Date", "Mock Start-Sleep"],
    imports: Some(imports),
    hooks: Hooks {
        visit: Some(visit),
        slot: Some(slot),
        body: Some(|_| true),
        name: Some(name),
        params: Some(params),
        ops: Ops::Loose,
        operator: Some(operator),
        callee: Some(callee),
        target: Some(target),
        ..NO_HOOKS
    },
};

fn visit(node: Node, kind: Role, _: Option<Node>, src: &[u8]) -> Visit {
    let default = || {
        node.named_child(0)
            .is_some_and(|c| src[c.byte_range()].eq_ignore_ascii_case(b"default"))
    };
    match kind {
        Role::BinOp if operator(node).is_none() => role(Role::None),
        Role::Param if default() => role(Role::None),
        _ => Visit::default(),
    }
}

fn operator(node: Node) -> Option<Node> {
    match node.kind() {
        "pipeline_chain_tail" => node.child(0),
        "logical_expression" => node.child(1),
        _ => None,
    }
}

fn slot(_: Node, role: Role, child: Node) -> Option<Slot> {
    match (role, child.kind()) {
        (Role::If | Role::Elif, "statement_block") => Some(Slot::Consequence),
        (Role::Loop | Role::Catch, "statement_block") => Some(Slot::Body),
        (Role::Switch, "switch_body") => Some(Slot::Body),
        (Role::Lambda, "script_block") => Some(Slot::Body),
        _ => None,
    }
}

fn name<'t>(node: Node<'t>, _: &[u8]) -> Option<Option<Node<'t>>> {
    let kind = match node.kind() {
        "class_method_definition" => "simple_name",
        "function_statement" => "function_name",
        _ => return None,
    };
    Some(child_of(node, kind))
}

/// Parameters in the declaration parentheses, or in the body's `param(...)` block.
fn params(node: Node, _: &[u8]) -> Option<u32> {
    let list = if node.kind() == "class_method_definition" {
        child_of(node, "class_method_parameter_list")
    } else {
        child_of(node, "function_parameter_declaration")
            .and_then(|d| child_of(d, "parameter_list"))
            .or_else(|| {
                child_of(node, "script_block")
                    .and_then(|b| child_of(b, "param_block"))
                    .and_then(|p| child_of(p, "parameter_list"))
            })
    };
    Some(list.map_or(0, named_count))
}

fn command_name<'t>(node: Node<'t>) -> Option<Node<'t>> {
    node.child_by_field_name("command_name")
}

/// The first argument of a command, past separators and flags.
fn first_arg(command: Node) -> Option<Node> {
    let elements = command.child_by_field_name("command_elements")?;
    named(elements).find(|k| !matches!(k.kind(), "command_argument_sep" | "command_parameter"))
}

/// Cmdlet names are case-insensitive, so they are mapped to one spelling.
fn callee<'t, 'a>(node: Node<'t>, src: &'a [u8]) -> Option<Callee<'t, 'a>> {
    let found = |name: &'static [u8]| Some((name, Args::First(None)));
    let text = &src[node.byte_range()];
    if node.kind() != "command" {
        let has = |p: &[u8]| text.windows(p.len()).any(|w| w.eq_ignore_ascii_case(p));
        return found(if has(b"Thread]::Sleep") {
            b"Thread.Sleep"
        } else if has(b"DateTime]::Now") || has(b"DateTime]::UtcNow") {
            b"DateTime.Now"
        } else {
            b""
        });
    }
    let name = &src[command_name(node)?.byte_range()];
    if name.eq_ignore_ascii_case(b"Start-Sleep") {
        let arg = first_arg(node).map(|a| &src[a.byte_range()]);
        return Some((b"Start-Sleep", Args::First(arg)));
    }
    found(if name.eq_ignore_ascii_case(b"Get-Date") {
        b"Get-Date"
    } else {
        b""
    })
}

fn target<'t>(node: Node<'t>, _: Ancestors<'t>, _: bool, _: &[u8]) -> Option<(bool, Node<'t>)> {
    command_name(node).map(|n| (false, n))
}

/// Dot-sourcing (`. $PSScriptRoot\x.ps1`) and `Import-Module`.
fn imports(tree: &Tree, src: &[u8]) -> Vec<Import> {
    scan(tree, |n, out| {
        if n.kind() == "command"
            && let Some(spec) = imported(n, src)
        {
            out.push(import(&spec, line(n)));
        }
        true
    })
}

fn imported(n: Node, src: &[u8]) -> Option<String> {
    let name = text(command_name(n)?, src);
    if child_of(n, "command_invokation_operator").is_some_and(|o| text(o, src) == ".") {
        return path(name).filter(|p| p.contains('/') || p.ends_with(".ps1"));
    }
    if !name.eq_ignore_ascii_case("Import-Module") {
        return None;
    }
    let arg = text(first_arg(n)?, src);
    match arg.strip_prefix("(Join-Path $PSScriptRoot ") {
        Some(rest) => path(rest.trim_end_matches(')')).map(|p| format!("./{p}")),
        None => path(arg),
    }
}

/// Strips quotes and `$PSScriptRoot` (the script's directory); other variables are unresolvable.
fn path(arg: &str) -> Option<String> {
    let s = arg.trim_matches(['"', '\'']).replace('\\', "/");
    let s = match s.get(..13) {
        Some(p) if p.eq_ignore_ascii_case("$PSScriptRoot") => format!(".{}", &s[13..]),
        _ => s,
    };
    (!s.is_empty() && !s.contains('$') && !s.contains('(')).then_some(s)
}

#[cfg(test)]
mod tests {
    use crate::langs::test::*;
    use crate::model::Lang;

    #[test]
    fn branches() {
        let m = file(
            "t.ps1",
            Lang::PowerShell,
            "function Get-Foo([int]$a, $b = 1) {\n  if ($a -and $b -or -not $a) {\n  } elseif ($b) {\n  } else {\n  }\n}\n",
        );
        let f = func(&m, "Get-Foo");
        assert_eq!(f.params, 2);
        assert_eq!(f.ccn, 5);
        assert_eq!(f.cognitive, 5);
    }

    #[test]
    fn loops_switch_catch_blocks() {
        let m = file(
            "t.ps1",
            Lang::PowerShell,
            "function f {\n  param($x, $y)\n  foreach ($i in $x) {\n    while ($i) {\n      switch ($i) {\n        1 { if ($y) { } }\n        2 { }\n        default { }\n      }\n    }\n  }\n  try { } catch { }\n  trap { continue }\n  do { } until ($x)\n  $x | ForEach-Object { if ($_) { } }\n}\n",
        );
        let f = func(&m, "f");
        assert_eq!(f.params, 2);
        assert_eq!(f.ccn, 10);
        assert_eq!(f.cognitive, 15);
        assert_eq!(f.max_nesting, 4);
    }

    #[test]
    fn methods_recursion_clock() {
        let m = file(
            "t.ps1",
            Lang::PowerShell,
            "class C { [void] M([int]$a) { } }\nfunction r { r }\nfunction f {\n  Start-Sleep -Seconds 1\n  start-sleep 0\n  Get-Date\n  [DateTime]::Now\n  [System.Threading.Thread]::Sleep(5)\n}\n",
        );
        assert_eq!(func(&m, "M").params, 1);
        assert_eq!(func(&m, "r").cognitive, 1);
        let f = func(&m, "f");
        assert_eq!((f.sleeps, f.clock_reads), (2, 2));
    }

    #[test]
    fn imports_dot_source_and_modules() {
        let m = file(
            "t.ps1",
            Lang::PowerShell,
            ". .\\x.ps1\nImport-Module Foo\n. \"$PSScriptRoot\\y.ps1\"\n. $other\nImport-Module -Name $PSScriptRoot/z.psm1\n. Invoke-Thing\nImport-Module (Join-Path $PSScriptRoot 'h.psm1')\n",
        );
        let specs = specs(&m);
        assert_eq!(specs, ["./x.ps1", "Foo", "./y.ps1", "./z.psm1", "./h.psm1"]);
    }

    #[test]
    fn ignore_comment() {
        for c in [
            "# trackit-ignore: complexity/ccn why\n",
            "<# trackit-ignore: complexity/ccn why #>\n",
        ] {
            assert_eq!(
                crate::suppress::parse_inline("t.ps1", c.as_bytes()).len(),
                1
            );
        }
    }
}
