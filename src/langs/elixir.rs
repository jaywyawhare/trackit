use super::*;

pub(crate) static SPEC: Spec = Spec {
    language: tree_sitter_elixir::LANGUAGE,
    roles: &[
        ("comment", Role::Comment),
        ("identifier", Role::Ident),
        ("alias", Role::Ident),
        ("atom", Role::Lit),
        ("quoted_atom", Role::Lit),
        ("integer", Role::Lit),
        ("float", Role::Lit),
        ("char", Role::Lit),
        ("keyword", Role::Ident),
        ("quoted_content", Role::StrPart),
        ("escape_sequence", Role::StrPart),
        ("call", Role::Call),
        ("anonymous_function", Role::Lambda),
        ("stab_clause", Role::Arm),
        ("binary_operator", Role::BinOp),
        ("else_block", Role::Else),
    ],
    unnamed: &[],
    ccn: &["and", "or", "&&", "||", "when", "<-", "rescue", "catch"],
    bool_ops: &["and", "or", "&&", "||"],
    fields: &[("function", "target")],
    comment: HASH,
    clock: &[
        ("Process.sleep", Kind::Sleep),
        (":timer.sleep", Kind::Sleep),
        ("DateTime.utc_now", Kind::Read),
        ("DateTime.now", Kind::Read),
        ("DateTime.now!", Kind::Read),
        ("NaiveDateTime.utc_now", Kind::Read),
        ("NaiveDateTime.local_now", Kind::Read),
        ("Date.utc_today", Kind::Read),
        ("Time.utc_now", Kind::Read),
        ("System.monotonic_time", Kind::Read),
        ("System.system_time", Kind::Read),
        ("System.os_time", Kind::Read),
        (":os.system_time", Kind::Read),
        (":os.timestamp", Kind::Read),
        (":erlang.system_time", Kind::Read),
        (":erlang.monotonic_time", Kind::Read),
    ],
    fake: &[],
    imports: Some(imports),
    hooks: Hooks {
        visit: Some(visit),
        hooked: &[
            "call",
            "rescue_block",
            "catch_block",
            "stab_clause",
            "pair",
            "unary_operator",
        ],
        sig: Some(sig),
        nests: Some(nests),
        callee: Some(callee),
        merge_clauses: true,
        ..FUNCTIONAL
    },
};

fn target<'a>(n: Node, src: &'a [u8]) -> &'a str {
    n.child_by_field_name("target").map_or("", |t| {
        if t.kind() == "identifier" {
            text(t, src)
        } else {
            ""
        }
    })
}

fn is_def(word: &str) -> bool {
    matches!(word, "def" | "defp" | "defmacro" | "defmacrop")
}

/// The `do: value` or `else: value` pair of a call's keyword arguments.
fn has_do(call: Node, src: &[u8]) -> bool {
    if child_of(call, "do_block").is_some() {
        return true;
    }
    let Some(kw) = child_of(call, "arguments").and_then(|a| child_of(a, "keywords")) else {
        return false;
    };
    named(kw).any(|p| {
        p.child_by_field_name("key")
            .is_some_and(|k| text(k, src).starts_with("do:"))
    })
}

/// Whether `n` is the `name(args)` part of a definition, not a call.
fn is_head(n: Node, up: Option<Node>, src: &[u8]) -> bool {
    let Some(mut p) = up else {
        return false;
    };
    if p.kind() == "binary_operator" {
        if p.child_by_field_name("left") != Some(n) {
            return false;
        }
        match p.parent() {
            Some(up) => p = up,
            None => return false,
        }
    }
    p.kind() == "arguments" && p.parent().is_some_and(|d| is_def(target(d, src)))
}

fn visit(n: Node, _: Role, up: Option<Node>, src: &[u8]) -> Visit {
    match n.kind() {
        "call" => match target(n, src) {
            w if is_def(w) => role(if has_do(n, src) {
                Role::Func
            } else {
                Role::None
            }),
            "defmodule" | "defprotocol" | "defimpl" => role(Role::Class),
            "if" | "unless" => Visit {
                role: Some(Role::If),
                ccn: true,
                ..Default::default()
            },
            "case" | "cond" | "receive" | "with" => role(Role::Switch),
            "for" => role(Role::Loop),
            _ if is_head(n, up, src) => role(Role::None),
            _ => Visit::default(),
        },
        "rescue_block" | "catch_block" => role(Role::Catch),
        "stab_clause" if kind_of(up) == "after_block" => Visit {
            role: Some(Role::None),
            ccn: true,
            ..Default::default()
        },
        "pair"
            if n.child_by_field_name("key")
                .is_some_and(|k| text(k, src).starts_with("else:")) =>
        {
            role(Role::Else)
        }
        "unary_operator"
            if n.child_by_field_name("operand").is_some_and(|c| {
                matches!(target(c, src), "doc" | "moduledoc" | "typedoc")
                    && child_of(c, "arguments")
                        .and_then(|a| a.named_child(0))
                        .is_some_and(|s| matches!(s.kind(), "string" | "sigil"))
            }) && text(n, src).starts_with('@') =>
        {
            role(Role::Comment)
        }
        _ => Visit::default(),
    }
}

fn sig<'t>(n: Node<'t>, src: &[u8]) -> Option<Sig<'t>> {
    let sig = |name, params| Some(Sig::new(n, name, params));
    let Some(mut head) = child_of(n, "arguments").and_then(|a| a.named_child(0)) else {
        return sig(None, 0);
    };
    if !is_def(target(n, src)) {
        return sig(Some(head), 0);
    }
    if head.kind() == "binary_operator"
        && head
            .child_by_field_name("operator")
            .is_some_and(|o| o.kind() == "when")
    {
        head = head.child_by_field_name("left").unwrap_or(head);
    }
    match head.kind() {
        "call" => sig(
            head.child_by_field_name("target"),
            child_of(head, "arguments").map_or(0, named_count),
        ),
        "binary_operator" => sig(head.child_by_field_name("operator"), 2),
        _ => sig(Some(head), 0),
    }
}

fn nests(_: Node, role: Role, c: Node) -> Option<bool> {
    Some(match role {
        Role::If | Role::Switch | Role::Loop => {
            c.kind() == "do_block" || (c.kind() == "arguments" && child_of(c, "keywords").is_some())
        }
        Role::Lambda | Role::Catch => c.kind() == "stab_clause",
        _ => false,
    })
}

fn callee<'t, 'a>(n: Node<'t>, src: &'a [u8]) -> Option<Callee<'t, 'a>> {
    let t = n.child_by_field_name("target")?;
    let args = child_of(n, "arguments");
    callee_span(src, t.start_byte(), t.end_byte(), args)
}

/// `Foo.BarBaz` as `foo/bar_baz`, the file the module conventionally lives in.
fn path_of(module: &str) -> String {
    let mut out = String::with_capacity(module.len() + 4);
    let c: Vec<char> = module.chars().collect();
    for (i, &ch) in c.iter().enumerate() {
        if ch == '.' {
            out.push('/');
            continue;
        }
        if ch.is_ascii_uppercase()
            && i > 0
            && c[i - 1] != '.'
            && (!c[i - 1].is_ascii_uppercase()
                || c.get(i + 1).is_some_and(char::is_ascii_lowercase))
        {
            out.push('_');
        }
        out.push(ch.to_ascii_lowercase());
    }
    out
}

/// `alias`, `import`, `require`, `use` and `@behaviour`, including `alias A.{B, C}`.
fn imports(tree: &Tree, src: &[u8]) -> Vec<Import> {
    let mut out = Vec::new();
    each(tree, |n| {
        if n.kind() != "call"
            || !matches!(
                target(n, src),
                "alias" | "import" | "require" | "use" | "behaviour"
            )
        {
            return;
        }
        let Some(a) = child_of(n, "arguments").and_then(|a| a.named_child(0)) else {
            return;
        };
        match a.kind() {
            "alias" => out.push(import(&path_of(text(a, src)), line(n))),
            "dot" => {
                let (Some(base), Some(group)) = (
                    a.child_by_field_name("left"),
                    a.child_by_field_name("right"),
                ) else {
                    return;
                };
                for m in named(group).filter(|m| m.kind() == "alias") {
                    let full = format!("{}.{}", text(base, src), text(m, src));
                    out.push(import(&path_of(&full), line(m)));
                }
            }
            _ => {}
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use crate::langs::test::*;
    use crate::model::Lang;

    const SRC: &str = r#"defmodule Foo.Bar do
  @moduledoc """
  Docs.
  """
  alias A.{BazQux, C}
  import Plug.Conn
  # comment
  def f(x, y) when is_integer(x) and y > 0 do
    case x do
      1 -> :a
      n when n > 1 -> :b
      _ -> if y && x || n, do: 1, else: 2
    end
  end

  def g(0), do: 1
  def g(n), do: n * g(n - 1)

  defp h(x) do
    with {:ok, a} <- x,
         {:ok, b} <- a do
      Enum.map(b, fn
        1 -> 2
        _ -> if a, do: 3
      end)
    else
      :error -> nil
      _ -> nil
    end
  end

  def t do
    try do
      Process.sleep(10)
      DateTime.utc_now()
    rescue
      e -> e
    after
      :ok
    end
    receive do
      :a -> 1
    after
      10 -> 2
    end
  end
end
"#;

    #[test]
    fn metrics() {
        let m = file("a.ex", Lang::Elixir, SRC);
        assert_eq!(scores(&m, "Foo.Bar.f"), (9, 7, 2, 2));
        assert_eq!(scores(&m, "Foo.Bar.g"), (2, 2, 1, 0));
        assert_eq!(scores(&m, "Foo.Bar.h"), (6, 5, 1, 2));
        assert_eq!(scores(&m, "Foo.Bar.t"), (3, 2, 0, 1));
        let t = func(&m, "Foo.Bar.t");
        assert_eq!((t.sleeps, t.clock_reads), (1, 1));
        assert_eq!(m.functions.len(), 4);
        assert_eq!(m.lines.comment, 4);
    }

    #[test]
    fn imports_and_suppression() {
        let m = file("a.ex", Lang::Elixir, SRC);
        assert_eq!(specs(&m), ["a/baz_qux", "a/c", "plug/conn"]);
        assert_eq!(super::path_of("HTTPServer.URI"), "http_server/uri");
        ignores("a.ex", "#");
    }
}
