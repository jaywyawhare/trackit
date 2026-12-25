use super::*;

pub(crate) const SPEC: Spec = Spec {
    language: tree_sitter_c::LANGUAGE,
    roles: &[
        ("comment", Role::Comment),
        ("identifier", Role::Ident),
        ("field_identifier", Role::Ident),
        ("type_identifier", Role::Ident),
        ("namespace_identifier", Role::Ident),
        ("statement_identifier", Role::Ident),
        ("number_literal", Role::Lit),
        ("char_literal", Role::Lit),
        ("string_literal", Role::Lit),
        ("raw_string_literal", Role::Lit),
        ("system_lib_string", Role::Lit),
        ("function_definition", Role::Func),
        ("method_definition", Role::Func),
        ("lambda_expression", Role::Lambda),
        ("block_literal", Role::Lambda),
        ("class_specifier", Role::Class),
        ("struct_specifier", Role::Class),
        ("if_statement", Role::If),
        ("else_clause", Role::Else),
        ("for_statement", Role::Loop),
        ("for_range_loop", Role::Loop),
        ("while_statement", Role::Loop),
        ("do_statement", Role::Loop),
        ("switch_statement", Role::Switch),
        ("catch_clause", Role::Catch),
        ("conditional_expression", Role::Ternary),
        ("binary_expression", Role::BinOp),
        ("call_expression", Role::Call),
        ("message_expression", Role::Call),
        ("goto_statement", Role::Jump),
        ("compound_statement", Role::Block),
        ("parenthesized_expression", Role::Paren),
        ("condition_clause", Role::Paren),
    ],
    unnamed: &[("?", Role::Question)],
    ccn: &[
        "if", "for", "while", "case", "catch", "@catch", "&&", "||", "and", "or", "#if", "#ifdef",
        "#elif",
    ],
    bool_ops: &["&&", "||", "and", "or"],
    fields: &[],
    comment: SLASH,
    clock: &[
        ("sleep", Kind::Sleep),
        ("usleep", Kind::Sleep),
        ("nanosleep", Kind::Sleep),
        ("clock_nanosleep", Kind::Sleep),
        ("Sleep", Kind::Sleep),
        ("time", Kind::Read),
        ("clock_gettime", Kind::Read),
        ("gettimeofday", Kind::Read),
        ("timespec_get", Kind::Read),
    ],
    fake: &[],
    imports: Some(imports),
    hooks: Hooks {
        sig: Some(func),
        callee: Some(callee),
        ccn_skip: &[
            "reference_declarator",
            "abstract_reference_declarator",
            "ref_qualifier",
            "operator_name",
        ],
        opaque_condition: &["preproc_if", "preproc_elif"],
        mask: Some(mask),
        ..NO_HOOKS
    },
};

/// Blank macro lines, `*_AVAILABLE(..)` and block-macro string arguments that the grammar cannot read.
fn mask(src: &[u8]) -> Option<Vec<u8>> {
    let mut blank: Vec<(usize, usize)> = Vec::new();
    let word = |b: u8| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_';
    let mut at = 0;
    for line in src.split_inclusive(|&b| b == b'\n') {
        let start = at;
        at += line.len();
        if !line.first().is_some_and(u8::is_ascii_uppercase) {
            continue;
        }
        let n = line.iter().take_while(|&&b| word(b)).count();
        if n < 4 || !line[..n].contains(&b'_') {
            continue;
        }
        let rest = line[n..].trim_ascii();
        if rest.is_empty() {
            blank.push((start, start + n));
        } else if rest.starts_with(b"(")
            && rest[1..].trim_ascii_start().starts_with(b"\"")
            && let Some(open) = memchr::memchr(b'(', &src[start..]).map(|i| start + i)
            && let Some(close) = closing(src, open)
            && src[close + 1..].trim_ascii_start().starts_with(b"{")
        {
            blank.push((open + 1, close));
        }
    }
    for pat in [&b"AVAILABLE("[..], b"DEPRECATED("] {
        for hit in memchr::memmem::find_iter(src, pat) {
            let from = src[..hit]
                .iter()
                .rposition(|&b| !word(b))
                .map_or(0, |i| i + 1);
            let line = memchr::memrchr(b'\n', &src[..from]).map_or(0, |i| i + 1);
            if !src[line..].trim_ascii_start().starts_with(b"#")
                && let Some(close) = closing(src, hit + pat.len() - 1)
            {
                blank.push((from, close + 1));
            }
        }
    }
    if blank.is_empty() {
        return None;
    }
    let mut out = src.to_vec();
    for (a, b) in blank {
        for c in out[a..b].iter_mut().filter(|c| **c != b'\n') {
            *c = b' ';
        }
    }
    Some(out)
}

/// The `)` matching the `(` at `open`, skipping string literals.
fn closing(src: &[u8], open: usize) -> Option<usize> {
    let (mut depth, mut quoted, mut i) = (0u32, false, open);
    while i < src.len() && i - open < 2000 {
        match src[i] {
            b'\\' if quoted => i += 1,
            b'"' => quoted = !quoted,
            b'(' if !quoted => depth += 1,
            b')' if !quoted => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// The name and parameters under a `function_definition`'s declarator chain.
pub(super) fn func<'t>(n: Node<'t>, src: &[u8]) -> Option<Sig<'t>> {
    n.child_by_field_name("body")?;
    let mut cur = n.child_by_field_name("declarator")?;
    let mut decl = None;
    loop {
        if cur.kind() == "function_declarator" {
            decl = Some(cur);
        }
        let mut leaf = cur;
        while leaf.kind() == "qualified_identifier" {
            leaf = leaf.child_by_field_name("name")?;
        }
        if leaf.kind() == "operator_cast" {
            decl = leaf.child_by_field_name("declarator");
            break;
        }
        let next = cur
            .child_by_field_name("declarator")
            .or_else(|| match cur.kind() {
                "reference_declarator" | "parenthesized_declarator" | "attributed_declarator" => {
                    named(cur).find(|c| c.kind() != "comment")
                }
                _ => None,
            });
        match next {
            Some(x) => cur = x,
            None => break,
        }
    }
    let params = decl?.child_by_field_name("parameters").map_or(0, |list| {
        named(list)
            .filter(|p| match p.kind() {
                "comment" | "variadic_parameter" => false,
                "parameter_declaration" => {
                    p.child_by_field_name("declarator").is_some() || &src[p.byte_range()] != b"void"
                }
                _ => true,
            })
            .count() as u32
    });
    Some(Sig::new(n, Some(cur), params))
}

/// The called name; member calls (`x->time()`) are never the C library's.
pub(super) fn callee<'t, 'a>(n: Node<'t>, src: &'a [u8]) -> Option<Callee<'t, 'a>> {
    let name = n
        .child_by_field_name("function")
        .filter(|f| matches!(f.kind(), "identifier" | "qualified_identifier"))
        .map_or(&b""[..], |f| &src[f.byte_range()]);
    Some((name, Args::List(n.child_by_field_name("arguments"))))
}

/// `#include` and `#import` lines: `"x.h"` is relative (`./x.h`), `<x.h>` is kept as written.
pub(super) fn includes(src: &[u8]) -> Vec<Import> {
    let mut out = Vec::new();
    let mut comment = false;
    for (row, line) in src.split(|&b| b == b'\n').enumerate() {
        let line = line.trim_ascii_start();
        if comment {
            comment = memchr::memmem::find(line, b"*/").is_none();
            continue;
        }
        if line.starts_with(b"/*") {
            comment = memchr::memmem::find(&line[2..], b"*/").is_none();
            continue;
        }
        let Some(d) = line.strip_prefix(b"#") else {
            continue;
        };
        let d = d.trim_ascii_start();
        let Some(rest) = d
            .strip_prefix(b"include")
            .or_else(|| d.strip_prefix(b"import"))
        else {
            continue;
        };
        let rest = rest
            .strip_prefix(b"_next")
            .unwrap_or(rest)
            .trim_ascii_start();
        let (close, quoted) = match rest.first() {
            Some(b'"') => (b'"', true),
            Some(b'<') => (b'>', false),
            _ => continue,
        };
        let Some(end) = memchr::memchr(close, &rest[1..]) else {
            continue;
        };
        let path = String::from_utf8_lossy(&rest[1..1 + end]);
        let spec = if quoted && !path.starts_with("../") && !path.starts_with("./") {
            format!("./{path}")
        } else {
            path.into_owned()
        };
        out.push(import(&spec, row as u32 + 1));
    }
    out
}

fn imports(_: &Tree, src: &[u8]) -> Vec<Import> {
    includes(src)
}

#[cfg(test)]
mod tests {
    use crate::langs::test::*;
    use crate::model::Lang;

    #[test]
    fn names_and_params() {
        let m = file(
            "a.c",
            Lang::C,
            "static const char *f(int a, b_t *b, ...) { return 0; }\n\
             void g(void) {}\n\
             int (*h(int))(char) { return 0; }\n\
             int k(a, b) int a; int b; { return 0; }\n\
             int proto(int);\n",
        );
        assert_eq!(arities(&m), [("f", 2), ("g", 0), ("h", 1), ("k", 2)]);
    }

    #[test]
    fn complexity() {
        let f = file(
            "a.c",
            Lang::C,
            "void f(int a, int b) {\n\
               if (a && b && a || b) {      // 1 + 2 sequences = 3\n\
               } else if (a) {              // 1\n\
               } else {                     // 1\n\
                 for (;;) {                 // 2\n\
                   while (a) {              // 3\n\
                     do {} while (b);       // 4\n\
                   }\n\
                 }\n\
               }\n\
               switch (a) {                 // 1\n\
                 case 1: break;\n\
                 case 2: a = b ? 1 : 2;     // 2\n\
                 default: break;\n\
               }\n\
               goto end;                    // 1\n\
             end: ;\n\
             }\n",
        )
        .functions;
        assert_eq!(f[0].cognitive, 3 + 1 + 1 + 2 + 3 + 4 + 1 + 2 + 1);
        assert_eq!(f[0].ccn, 12);
        assert_eq!(f[0].max_nesting, 4);
        assert_eq!(f[0].nloc, 18);
    }

    #[test]
    fn recursion_and_preprocessor() {
        let f = file("a.c", Lang::C, 
            "int fact(int n) {\n#ifdef X\n  if (n) return n * fact(n - 1);\n#endif\n  return 1;\n}\n",
        ).functions;
        assert_eq!((f[0].ccn, f[0].cognitive), (3, 2));
    }

    #[test]
    fn clock_and_suppression() {
        let f = file(
            "a.c",
            Lang::C,
            "void f(struct s *x) { sleep(1); usleep(0); time(0); x->sleep(1); }\n",
        )
        .functions;
        assert_eq!((f[0].sleeps, f[0].clock_reads), (1, 1));
        let comment = crate::langs::spec(Lang::C).unwrap().comment.line;
        assert_eq!(comment, ["//"]);
    }

    #[test]
    fn include_specs() {
        let src = "#include <stdio.h>\n  # include \"a/b.h\"\n/* #include \"no.h\"\n */\n#include \"../c.h\"\n";
        let got: Vec<_> = file("a.c", Lang::C, src)
            .imports
            .into_iter()
            .map(|i| (i.spec, i.line))
            .collect();
        let want = [("stdio.h", 1), ("./a/b.h", 2), ("../c.h", 5)];
        assert_eq!(got, want.map(|(s, l)| (s.to_string(), l)));
    }
}
