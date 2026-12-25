use super::*;

pub(crate) static SPEC: Spec = Spec {
    language: tree_sitter_ruby::LANGUAGE,
    roles: &[
        ("comment", Role::Comment),
        ("identifier", Role::Ident),
        ("constant", Role::Ident),
        ("instance_variable", Role::Ident),
        ("class_variable", Role::Ident),
        ("global_variable", Role::Ident),
        ("hash_key_symbol", Role::Ident),
        ("integer", Role::Lit),
        ("float", Role::Lit),
        ("simple_symbol", Role::Lit),
        ("character", Role::Lit),
        ("string", Role::Tmpl),
        ("subshell", Role::Tmpl),
        ("regex", Role::Tmpl),
        ("string_content", Role::StrPart),
        ("heredoc_content", Role::StrPart),
        ("escape_sequence", Role::StrPart),
        ("method", Role::Func),
        ("singleton_method", Role::Func),
        ("class", Role::Class),
        ("module", Role::Class),
        ("block", Role::Lambda),
        ("do_block", Role::Lambda),
        ("if", Role::If),
        ("unless", Role::If),
        ("if_modifier", Role::If),
        ("unless_modifier", Role::If),
        ("elsif", Role::Elif),
        ("else", Role::Else),
        ("while", Role::Loop),
        ("until", Role::Loop),
        ("for", Role::Loop),
        ("while_modifier", Role::Loop),
        ("until_modifier", Role::Loop),
        ("case", Role::Switch),
        ("case_match", Role::Switch),
        ("rescue", Role::Catch),
        ("rescue_modifier", Role::Catch),
        ("conditional", Role::Ternary),
        ("binary", Role::BinOp),
        ("call", Role::Call),
        ("parenthesized_statements", Role::Paren),
    ],
    unnamed: &[],
    ccn: &[
        "if", "unless", "elsif", "while", "until", "for", "when", "rescue", "&&", "||", "and",
        "or", "?", "||=", "&&=",
    ],
    bool_ops: &["&&", "||", "and", "or"],
    fields: &[],
    comment: Comment {
        line: &["#"],
        block: &["=begin"],
        preamble: &[],
    },
    clock: &[
        ("sleep", Kind::Sleep),
        ("Kernel.sleep", Kind::Sleep),
        ("Time.now", Kind::Read),
        ("Time.current", Kind::Read),
        ("Time.zone.now", Kind::Read),
        ("Date.today", Kind::Read),
        ("Date.current", Kind::Read),
        ("DateTime.now", Kind::Read),
        ("Process.clock_gettime", Kind::Read),
    ],
    fake: &[
        "Timecop",
        "travel_to",
        "freeze_time",
        "ActiveSupport::Testing::TimeHelpers",
        "FakeClock",
    ],
    imports: Some(imports),
    hooks: Hooks {
        visit: Some(visit),
        slot: Some(slot),
        body: Some(|_| true),
        name: Some(name),
        params: Some(params),
        ops: Ops::Loose,
        callee: Some(callee),
        target: Some(target),
        ..NO_HOOKS
    },
};

/// The `else` of a `case` or `begin` is a default arm, not a branch of an `if`.
fn visit(_: Node, kind: Role, parent: Option<Node>, src: &[u8]) -> Visit {
    match kind {
        Role::Lambda if parent.is_some_and(|p| is_example(p, src)) => role(Role::Func),
        Role::Else if !matches!(kind_of(parent), "if" | "unless" | "elsif") => role(Role::None),
        _ => Visit::default(),
    }
}

/// An RSpec or Minitest example, `it "..." do ... end` or `it { ... }`, counts as a function.
fn is_example(call: Node, src: &[u8]) -> bool {
    call.kind() == "call"
        && call.child_by_field_name("receiver").is_none()
        && call
            .child_by_field_name("method")
            .is_some_and(|m| &src[m.byte_range()] == b"it")
        && call.child_by_field_name("block").is_some()
        && description(call).is_none_or(|a| matches!(a.kind(), "string" | "simple_symbol"))
}

fn description(call: Node) -> Option<Node> {
    call.child_by_field_name("arguments")?.named_child(0)
}

fn name<'t>(node: Node<'t>, src: &[u8]) -> Option<Option<Node<'t>>> {
    if !matches!(node.kind(), "do_block" | "block") {
        return None;
    }
    Some(
        node.parent()
            .filter(|p| is_example(*p, src))
            .and_then(description),
    )
}

/// Example blocks declare no parameters; methods use the default count.
fn params(node: Node, _: &[u8]) -> Option<u32> {
    matches!(node.kind(), "do_block" | "block").then_some(0)
}

fn slot(parent: Node, role: Role, child: Node) -> Option<Slot> {
    match role {
        Role::Switch if child.is_named() && !is_field(parent, "value", child) => Some(Slot::Body),
        Role::If if is_field(parent, "body", child) => Some(Slot::Consequence),
        Role::Catch if is_field(parent, "handler", child) => Some(Slot::Body),
        _ => None,
    }
}

/// `Time.now`, `sleep 1`: the call text up to its arguments or block.
fn callee<'t, 'a>(node: Node<'t>, src: &'a [u8]) -> Option<Callee<'t, 'a>> {
    let args = node.child_by_field_name("arguments");
    let end = args
        .or_else(|| node.child_by_field_name("block"))
        .map_or(node.end_byte(), |n| n.start_byte());
    let first = args
        .and_then(|a| a.named_child(0))
        .map(|a| &src[a.byte_range()]);
    let name = src[node.start_byte()..end].trim_ascii();
    Some((name, Args::First(first)))
}

/// Bare and `self.` calls can recurse; calls on any other receiver cannot.
fn target<'t>(
    node: Node<'t>,
    _: Ancestors<'t>,
    in_class: bool,
    src: &[u8],
) -> Option<(bool, Node<'t>)> {
    let receiver = node.child_by_field_name("receiver");
    if receiver.is_some_and(|r| &src[r.byte_range()] != b"self") {
        return None;
    }
    node.child_by_field_name("method").map(|m| (in_class, m))
}

/// `require 'a/b'` and `require_relative 'x'` (as `./x`) with a literal argument.
fn imports(tree: &Tree, src: &[u8]) -> Vec<Import> {
    let mut out = Vec::new();
    each(tree, |n| {
        if n.kind() == "call"
            && n.child_by_field_name("receiver").is_none()
            && let Some(m) = n.child_by_field_name("method")
            && let relative @ (b"require_relative" | b"require" | b"load" | b"autoload") =
                &src[m.byte_range()]
            && let Some(args) = n.child_by_field_name("arguments")
            && let Some(s) = literal(args, src)
        {
            let s = s.strip_suffix(".rb").unwrap_or(s);
            let spec = if relative == b"require_relative" && !s.starts_with('.') {
                format!("./{s}")
            } else {
                s.to_string()
            };
            out.push(import(&spec, line(n)));
        }
    });
    out
}

/// The last plain (non-interpolated) string argument (`autoload :X, 'x'`).
fn literal<'s>(args: Node, src: &'s [u8]) -> Option<&'s str> {
    let s = named(args).filter(|k| k.kind() == "string").last()?;
    if s.named_child_count() != 1 {
        return None;
    }
    let t = s.named_child(0)?;
    (t.kind() == "string_content").then(|| text(t, src))
}

#[cfg(test)]
mod tests {
    use crate::langs::test::*;
    use crate::model::Lang;

    #[test]
    fn branches() {
        let m = file(
            "t.rb",
            Lang::Ruby,
            "class A\n  def self.f(a, b = 1, *c, d:, &e)\n    return unless a\n    if a\n      1\n    elsif b\n      2\n    else\n      3\n    end\n    x = a && b || c\n    y = a ? 1 : 2\n  end\nend\n",
        );
        let f = func(&m, "A.f");
        assert_eq!(f.params, 5);
        assert_eq!(f.ccn, 7);
        assert_eq!(f.cognitive, 7);
        assert_eq!(f.max_nesting, 1);
    }

    #[test]
    fn loops_case_rescue_blocks() {
        let m = file(
            "t.rb",
            Lang::Ruby,
            "def g(xs)\n  xs.each do |x|\n    while x\n      case x\n      when 1 then a if b\n      when 2 then c\n      else d\n      end\n    end\n  end\nrescue Foo\n  nil\nend\n",
        );
        let f = func(&m, "g");
        assert_eq!(f.ccn, 6);
        assert_eq!(f.cognitive, 10);
        assert_eq!(f.max_nesting, 3);
    }

    #[test]
    fn modifiers_and_lambdas() {
        let m = file(
            "t.rb",
            Lang::Ruby,
            "def h(a)\n  b until a\n  c while a\n  d rescue nil\n  f = ->(x) { x if a and x or a }\nend\ndef e\nend\n",
        );
        let f = func(&m, "h");
        assert_eq!(f.ccn, 7);
        assert_eq!(f.cognitive, 7);
        assert_eq!(func(&m, "e").ccn, 1);
    }

    #[test]
    fn examples_are_functions() {
        let m = file(
            "t.rb",
            Lang::Ruby,
            "describe X do\n  it 'works' do\n    sleep 1\n  end\n  it { a }\nend\n",
        );
        assert_eq!(m.functions.len(), 2);
        assert_eq!(m.functions[0].sleeps, 1);
    }

    #[test]
    fn recursion() {
        let m = file(
            "t.rb",
            Lang::Ruby,
            "class A\n  def f(n)\n    f(n - 1)\n  end\n  def g(n)\n    other.g(n)\n  end\nend\n",
        );
        assert_eq!(func(&m, "A.f").cognitive, 1);
        assert_eq!(func(&m, "A.g").cognitive, 0);
    }

    #[test]
    fn clock() {
        let m = file(
            "t.rb",
            Lang::Ruby,
            "def f\n  sleep 2\n  Kernel.sleep(1)\n  sleep 0\n  Time.now\n  Process.clock_gettime(Process::CLOCK_MONOTONIC)\nend\n",
        );
        let f = func(&m, "f");
        assert_eq!((f.sleeps, f.clock_reads), (2, 2));
        let m = file(
            "t.rb",
            Lang::Ruby,
            "def f\n  Timecop.freeze\n  sleep 2\nend\n",
        );
        assert_eq!(func(&m, "f").sleeps, 0);
    }

    #[test]
    fn requires() {
        let m = file(
            "t.rb",
            Lang::Ruby,
            "require_relative 'x'\nrequire 'a/b'\nautoload :C, 'd/c'\nrequire \"#{y}\"\n",
        );
        let specs = specs(&m);
        assert_eq!(specs, ["./x", "a/b", "d/c"]);
    }

    #[test]
    fn ignore_comment() {
        let d = crate::suppress::parse_inline("t.rb", b"# trackit-ignore: complexity/ccn why\n");
        assert_eq!(d.len(), 1);
    }
}
