use super::*;

pub(crate) static SPEC: Spec = Spec {
    language: tree_sitter_objc::LANGUAGE,
    clock: &[
        ("sleep", Kind::Sleep),
        ("usleep", Kind::Sleep),
        ("nanosleep", Kind::Sleep),
        ("dispatch_after", Kind::Sleep),
        ("NSThread sleepForTimeInterval", Kind::Sleep),
        ("NSThread sleepUntilDate", Kind::Sleep),
        ("time", Kind::Read),
        ("clock_gettime", Kind::Read),
        ("gettimeofday", Kind::Read),
        ("CACurrentMediaTime", Kind::Read),
        ("CFAbsoluteTimeGetCurrent", Kind::Read),
        ("NSDate date", Kind::Read),
    ],
    imports: Some(imports),
    hooks: Hooks {
        sig: Some(func),
        slot: Some(slot),
        callee: Some(callee),
        ..c::SPEC.hooks
    },
    ..c::SPEC
};

/// A method's parameters are its `method_parameter`s; C functions are as in C.
fn func<'t>(n: Node<'t>, src: &[u8]) -> Option<Sig<'t>> {
    if n.kind() != "method_definition" {
        return c::func(n, src);
    }
    child_of_kind(n, "compound_statement")?;
    let name = child_of_kind(n, "identifier");
    Some(Sig::new(n, name, count_kind(n, "method_parameter")))
}

/// Loop and block bodies have no `body` field.
fn slot(_: Node, parent: Role, n: Node) -> Option<Slot> {
    (matches!(parent, Role::Loop | Role::Lambda) && n.kind() == "compound_statement")
        .then_some(Slot::Body)
}

/// `[NSDate date]` reads as `NSDate date`.
fn callee<'t, 'a>(n: Node<'t>, src: &'a [u8]) -> Option<Callee<'t, 'a>> {
    if n.kind() != "message_expression" {
        return c::callee(n, src);
    }
    let from = n.child_by_field_name("receiver").map(|r| r.start_byte());
    let to = n.child_by_field_name("method").map(|m| m.end_byte());
    let name = from.zip(to).and_then(|(a, b)| src.get(a..b));
    Some((
        name.unwrap_or(b""),
        Args::List(n.child_by_field_name("arguments")),
    ))
}

fn imports(tree: &Tree, src: &[u8]) -> Vec<Import> {
    let mut out = c::includes(src);
    for n in named(tree.root_node()).filter(|n| n.kind() == "module_import") {
        if let Some(p) = n.child_by_field_name("path") {
            out.push(import(text(p, src), line(p)));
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
    fn methods_and_complexity() {
        let m = file(
            "a.m",
            Lang::ObjC,
            "@implementation Foo\n\
             - (void)initWithA:(int)a b:(int)b {\n\
               if (a > 0 && b) {            // 1 + 1\n\
               } else if (b) {              // 1\n\
               } else { }                   // 1\n\
               for (id x in arr) {          // 1\n\
                 if (x) {}                  // 2\n\
               }\n\
               @try { } @catch (NSException *e) { if (a) {} } @finally {}  // 1 + 2\n\
               void (^blk)(int) = ^(int y) { if (y) {} };  // 2\n\
             }\n\
             + (id)shared { return nil; }\n\
             @end\n\
             static void cfun(int a) {}\n",
        );
        assert_eq!(arities(&m), [("initWithA", 2), ("shared", 0), ("cfun", 1)]);
        assert_eq!(m.functions[0].cognitive, 2 + 1 + 1 + 1 + 2 + 1 + 2 + 2);
        assert_eq!(m.functions[0].ccn, 9);
    }

    #[test]
    fn clock_and_imports() {
        let src = "#import <Foundation/Foundation.h>\n#import \"AFFoo.h\"\n@import UIKit;\n\
                   void f(void) { [NSThread sleepForTimeInterval:1]; NSDate *d = [NSDate date]; [self date]; }\n";
        let m = file("a.m", Lang::ObjC, src);
        assert_eq!((m.functions[0].sleeps, m.functions[0].clock_reads), (1, 1));
        let got = specs(&m);
        assert_eq!(got, ["Foundation/Foundation.h", "./AFFoo.h", "UIKit"]);
    }
}
