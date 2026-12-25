use super::*;

pub(crate) static SPEC: Spec = Spec {
    language: tree_sitter_cpp::LANGUAGE,
    clock: &[
        ("sleep", Kind::Sleep),
        ("usleep", Kind::Sleep),
        ("nanosleep", Kind::Sleep),
        ("clock_nanosleep", Kind::Sleep),
        ("Sleep", Kind::Sleep),
        ("sleep_for", Kind::Sleep),
        ("sleep_until", Kind::Sleep),
        ("time", Kind::Read),
        ("clock_gettime", Kind::Read),
        ("gettimeofday", Kind::Read),
        ("timespec_get", Kind::Read),
        ("system_clock::now", Kind::Read),
        ("steady_clock::now", Kind::Read),
        ("high_resolution_clock::now", Kind::Read),
    ],
    ..c::SPEC
};

#[cfg(test)]
mod tests {
    use crate::langs::test::*;
    use crate::model::Lang;

    #[test]
    fn names_and_params() {
        let m = file(
            "a.cpp",
            Lang::Cpp,
            "class C {\n\
               C(int a = 0) : x(a) {}\n\
               ~C() {}\n\
               bool operator==(const C& o) const { return true; }\n\
               int& get() { return x; }\n\
               C(C&&) = default;\n\
             };\n\
             void A::f(int a, T&&... rest) {}\n\
             template <> void A<int>::z(std::map<int, int> m) {}\n\
             A::operator bool() const { return true; }\n",
        );
        assert_eq!(
            arities(&m),
            [
                ("C.C", 1),
                ("C.~C", 0),
                ("C.operator==", 1),
                ("C.get", 0),
                ("A::f", 2),
                ("A<int>::z", 1),
                ("A::operator bool() const", 0),
            ]
        );
        assert_eq!(m.functions[4].ccn, 1);
    }

    #[test]
    fn try_catch_lambda_and_words() {
        let f = file(
            "a.cpp",
            Lang::Cpp,
            "void f(int a) {\n\
               try { g(); }\n\
               catch (const E& e) {         // 1\n\
                 if (a and a or not a) {}   // 2 + 2 sequences\n\
               } catch (...) {}             // 1\n\
               auto l = [&](auto&& x) {\n\
                 if (x) {}                  // 2 (nested in the lambda)\n\
               };\n\
               for (auto&& v : xs) {}       // 1\n\
             }\n",
        )
        .functions;
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].cognitive, 1 + 2 + 2 + 1 + 2 + 1);
        assert_eq!(f[0].ccn, 8);
    }

    #[test]
    fn macros() {
        let f = file(
            "a.cpp",
            Lang::Cpp,
            "LIB_NAMESPACE_BEGIN\n\
             namespace a {\n\
             void g() {}\n\
             }\n\
             TEST_CASE(\"x (y)\", \"[t]\") {\n\
               if (1) {}\n\
             }\n",
        )
        .functions;
        let got: Vec<_> = f
            .iter()
            .map(|f| (f.name.as_str(), f.params, f.ccn))
            .collect();
        assert_eq!(got, [("g", 0, 1), ("TEST_CASE", 0, 2)]);
    }

    #[test]
    fn header_grammar() {
        let m = file(
            "a.h",
            Lang::C,
            "namespace a { struct S { int f() { return 1; } }; }\n",
        );
        assert_eq!(m.functions[0].name, "S.f");
    }

    #[test]
    fn clock() {
        let f = file("a.cpp", Lang::Cpp, 
            "void f() { std::this_thread::sleep_for(1s); auto t = std::chrono::steady_clock::now(); o.time(); }\n",
        ).functions;
        assert_eq!((f[0].sleeps, f[0].clock_reads), (1, 1));
    }
}
