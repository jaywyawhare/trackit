use super::*;

pub(crate) static SPEC: Spec = Spec {
    language: tree_sitter_lua::LANGUAGE,
    roles: &[
        ("comment", Role::Comment),
        ("identifier", Role::Ident),
        ("number", Role::Lit),
        ("string", Role::Lit),
        ("nil", Role::Lit),
        ("true", Role::Lit),
        ("false", Role::Lit),
        ("function_declaration", Role::Func),
        ("function_definition", Role::Func),
        ("if_statement", Role::If),
        ("elseif_statement", Role::Elif),
        ("else_statement", Role::Else),
        ("for_statement", Role::Loop),
        ("while_statement", Role::Loop),
        ("repeat_statement", Role::Loop),
        ("binary_expression", Role::BinOp),
        ("function_call", Role::Call),
        ("break_statement", Role::Jump),
        ("parenthesized_expression", Role::Paren),
        ("block", Role::Block),
    ],
    unnamed: &[],
    ccn: &["if", "elseif", "for", "while", "repeat", "and", "or"],
    bool_ops: &["and", "or"],
    fields: &[
        ("function", "name"),
        ("object", "table"),
        ("attr", "method"),
    ],
    comment: DASH,
    clock: &[
        ("os.time", Kind::Read),
        ("os.clock", Kind::Read),
        ("socket.gettime", Kind::Read),
        ("ngx.now", Kind::Read),
        ("ngx.time", Kind::Read),
        ("uv.hrtime", Kind::Read),
        ("uv.now", Kind::Read),
        ("socket.sleep", Kind::Sleep),
        ("ngx.sleep", Kind::Sleep),
        ("uv.sleep", Kind::Sleep),
        ("os.sleep", Kind::Sleep),
    ],
    fake: &["lua_fake_timers", "stub(os, \"time\"", "stub(os, 'time'"],
    imports: Some(imports),
    hooks: Hooks {
        body: Some(|_| true),
        name: Some(name),
        ops: Ops::Loose,
        ..NO_HOOKS
    },
};

/// `f = function() end`, `M.g = function() end`, `{ h = function() end }`.
fn name<'t>(node: Node<'t>, _: &[u8]) -> Option<Option<Node<'t>>> {
    if node.kind() != "function_definition" {
        return None;
    }
    let parent = node.parent()?;
    Some(match parent.kind() {
        "field" => parent.child_by_field_name("name"),
        "expression_list" => {
            let at = named(parent).position(|k| k == node);
            parent
                .parent()
                .and_then(|a| a.named_child(0))
                .and_then(|vars| vars.named_child(at.unwrap_or(0) as u32))
        }
        _ => None,
    })
}

/// `require("a.b")` / `require "a.b"` as `a/b`.
fn imports(tree: &Tree, src: &[u8]) -> Vec<Import> {
    let mut out = Vec::new();
    each(tree, |n| {
        if n.kind() == "function_call"
            && n.child_by_field_name("name")
                .is_some_and(|f| &src[f.byte_range()] == b"require")
            && let Some(s) = n
                .child_by_field_name("arguments")
                .and_then(|a| a.named_child(0))
                .filter(|s| s.kind() == "string")
                .and_then(|s| s.child_by_field_name("content"))
        {
            out.push(import(&text(s, src).replace('.', "/"), line(n)));
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use crate::langs::test::*;
    use crate::model::Lang;

    #[test]
    fn branches_and_loops() {
        let m = file(
            "t.lua",
            Lang::Lua,
            "function a.b:c(x, y, ...)\n  if x then\n    for i = 1, 3 do\n      while x and y or z do end\n    end\n  elseif y then\n    repeat until x\n  else\n    x = 1\n  end\nend\n",
        );
        let f = func(&m, "a.b:c");
        assert_eq!(f.params, 3);
        assert_eq!(f.ccn, 8);
        assert_eq!(f.cognitive, 12);
        assert_eq!(f.max_nesting, 2);
    }

    #[test]
    fn names() {
        let m = file(
            "t.lua",
            Lang::Lua,
            "local f = function(a) end\nM.g = function() end\nt = { h = function() end }\nlocal function q() end\n",
        );
        let names: Vec<&str> = m.functions.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["f", "M.g", "h", "q"]);
    }

    #[test]
    fn recursion_and_clock() {
        let m = file(
            "t.lua",
            Lang::Lua,
            "local function r(n) return r(n - 1) end\nfunction f() os.time() socket.sleep(1) os.clock() end\n",
        );
        assert_eq!(func(&m, "r").cognitive, 1);
        let f = func(&m, "f");
        assert_eq!((f.sleeps, f.clock_reads), (1, 2));
    }

    #[test]
    fn requires() {
        let m = file(
            "t.lua",
            Lang::Lua,
            "local a = require(\"a.b\")\nlocal c = require 'c'\nrequire(x)\n",
        );
        let specs = specs(&m);
        assert_eq!(specs, ["a/b", "c"]);
    }

    #[test]
    fn ignore_comment() {
        let d = crate::suppress::parse_inline("t.lua", b"-- trackit-ignore: complexity/ccn why\n");
        assert_eq!(d.len(), 1);
    }
}
