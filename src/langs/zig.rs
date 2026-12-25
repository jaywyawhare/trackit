use super::*;

pub(crate) static SPEC: Spec = Spec {
    language: tree_sitter_zig::LANGUAGE,
    roles: &[
        ("comment", Role::Comment),
        ("identifier", Role::Ident),
        ("integer", Role::Lit),
        ("float", Role::Lit),
        ("character", Role::Lit),
        ("string", Role::Lit),
        ("multiline_string", Role::Lit),
        ("function_declaration", Role::Func),
        ("if_statement", Role::If),
        ("if_expression", Role::Ternary),
        ("else_clause", Role::Else),
        ("for_statement", Role::Loop),
        ("while_statement", Role::Loop),
        ("for_expression", Role::Loop),
        ("while_expression", Role::Loop),
        ("switch_expression", Role::Switch),
        ("catch_expression", Role::Catch),
        ("binary_expression", Role::BinOp),
        ("call_expression", Role::Call),
        ("break_expression", Role::Jump),
        ("continue_expression", Role::Jump),
        ("block", Role::Block),
        ("parenthesized_expression", Role::Paren),
    ],
    unnamed: &[],
    ccn: &[
        "if", "for", "while", "try", "catch", "and", "or", "orelse", "=>",
    ],
    bool_ops: &["and", "or"],
    fields: &[("consequence", "body"), ("attr", "member")],
    comment: SLASH,
    clock: &[
        ("time.sleep", Kind::Sleep),
        ("Thread.sleep", Kind::Sleep),
        ("time.timestamp", Kind::Read),
        ("time.milliTimestamp", Kind::Read),
        ("time.microTimestamp", Kind::Read),
        ("time.nanoTimestamp", Kind::Read),
        ("Instant.now", Kind::Read),
        ("Timer.start", Kind::Read),
    ],
    fake: &[],
    imports: Some(imports),
    hooks: Hooks {
        sig: Some(func),
        slot: Some(slot),
        ..NO_HOOKS
    },
};

fn func<'t>(n: Node<'t>, _: &[u8]) -> Option<Sig<'t>> {
    n.child_by_field_name("body")?;
    let params = child_of(n, "parameters").map_or(0, |l| count_kind(l, "parameter"));
    Some(Sig::new(n, n.child_by_field_name("name"), params))
}

/// Switch prongs, `catch` fallbacks and `if` expression arms are unnamed in the grammar.
fn slot(_: Node, parent: Role, n: Node) -> Option<Slot> {
    let after = |kinds: &[&str]| n.prev_sibling().is_some_and(|p| kinds.contains(&p.kind()));
    match parent {
        Role::Switch => (n.kind() == "switch_case").then_some(Slot::Body),
        Role::Catch => after(&["catch", "payload"]).then_some(Slot::Body),
        Role::Ternary => after(&[")", "else", "payload"]).then_some(Slot::Consequence),
        _ => None,
    }
}

/// `@import("x.zig")` is the file `./x.zig`; other names (`std`, build modules) stay as written.
fn imports(_: &Tree, src: &[u8]) -> Vec<Import> {
    const OPEN: &[u8] = b"@import(\"";
    let mut out = Vec::new();
    for (row, line) in src.split(|&b| b == b'\n').enumerate() {
        if line.trim_ascii_start().starts_with(b"//") {
            continue;
        }
        for at in memchr::memmem::find_iter(line, OPEN) {
            let rest = &line[at + OPEN.len()..];
            let Some(end) = memchr::memchr(b'"', rest) else {
                continue;
            };
            let path = String::from_utf8_lossy(&rest[..end]);
            let spec = if path.ends_with(".zig") && !path.starts_with('.') {
                format!("./{path}")
            } else {
                path.into_owned()
            };
            out.push(import(&spec, row as u32 + 1));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use crate::langs::test::*;
    use crate::model::Lang;

    #[test]
    fn names_and_params() {
        let m = file(
            "a.zig",
            Lang::Zig,
            "pub fn f(a: u32, comptime T: type, rest: anytype) !void {}\n\
             const S = struct { pub fn m(self: *S) void {} };\n\
             extern fn e(a: u32) void;\n\
             test \"t\" {}\n",
        );
        assert_eq!(arities(&m), [("f", 3), ("m", 1)]);
    }

    #[test]
    fn complexity() {
        let f = file(
            "a.zig",
            Lang::Zig,
            "fn f(a: u32, b: bool) !void {\n\
               if (a > 0 and b or a == 3) {   // 1 + 2\n\
               } else if (b) {                // 1\n\
               } else {                       // 1\n\
                 for (items) |i| {            // 2\n\
                   while (b) : (i += 1) {     // 3\n\
                     break :outer;            // 1\n\
                   }\n\
                 }\n\
               }\n\
               switch (a) {                   // 1\n\
                 1 => if (b) {},              // 2\n\
                 else => {},\n\
               }\n\
               const y = foo() catch |e| {    // 1\n\
                 if (b) {}                    // 2\n\
               };\n\
               const q = if (b) 1 else 2;     // 1\n\
               try g();\n\
             }\n",
        )
        .functions;
        assert_eq!(f[0].cognitive, 3 + 1 + 1 + 2 + 3 + 1 + 1 + 2 + 1 + 2 + 1);
        assert_eq!(f[0].ccn, 14);
    }

    #[test]
    fn clock_and_imports() {
        let src = "const std = @import(\"std\");\nconst x = @import(\"a/x.zig\");\n\
                   fn f() void { std.time.sleep(10); std.Thread.sleep(1); _ = std.time.timestamp(); }\n";
        let m = file("a.zig", Lang::Zig, src);
        assert_eq!((m.functions[0].sleeps, m.functions[0].clock_reads), (2, 1));
        let got = specs(&m);
        assert_eq!(got, ["std", "./a/x.zig"]);
    }
}
