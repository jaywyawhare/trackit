# Languages

TRACKIT parses every file with tree-sitter and picks the language from the file extension, ignoring case. Every language gets the same reports: complexity and size per function, duplication, git history and hotspots, an import graph, and the real-clock-in-tests check.

## Supported languages

The last column is exact per-function agreement with an established open-source reference counter on one real repository per language, in percent: functions found, then CCN, NLOC, and parameter count. Functions are matched by file and start line. Languages the reference does not cover are checked with hand-written test cases only.

| Language | Extensions | Checked on | Found / CCN / NLOC / params |
|----------|------------|------------|-----------------------------|
| Python | `.py` `.pyi` | real repo | CCN 100 |
| TypeScript | `.ts` `.mts` `.cts` | real repo | CCN 99.7, with JavaScript |
| TSX | `.tsx` | real repo | |
| JavaScript | `.js` `.mjs` `.cjs` `.jsx` | real repo | CCN 99.7, with TypeScript |
| Rust | `.rs` | real repo | |
| Go | `.go` | cobra | 100 / 100 / 90 / 98 |
| Java | `.java` | gson | 100 / 100 / 97 / 100 |
| Kotlin | `.kt` `.kts` | real repo | 100 / 99 / 58 / 100 |
| Scala | `.scala` `.sc` | real repo | 100 / 100 / 97 / 58 |
| Groovy | `.groovy` `.gradle` `.gvy` | real repo | 100 / 98 / 99 / 100 |
| C | `.c` `.h` | hiredis | 94 / 100 / 90 / 100 |
| C++ | `.cc` `.cpp` `.cxx` `.c++` `.hh` `.hpp` `.hxx` `.h++` `.ipp` `.tpp` | spdlog | 96 / 100 / 96 / 98 |
| C# | `.cs` | real repo | 98 / 91 / 100 / 99 |
| Objective-C | `.m` `.mm` | AFNetworking | 100 / 100 / 96 / 62 |
| Swift | `.swift` | Alamofire | 100 / 99 / 100 / 98 |
| Dart | `.dart` | real repo | see below / 98 / 98 / 96 |
| Zig | `.zig` | http.zig | 99 / 99 / 99 / 100 |
| Solidity | `.sol` | openzeppelin | 100 / 99 / 100 / 99 |
| Ruby | `.rb` `.rake` `.gemspec` | real repo | 100 / 98 / 100 / 98 |
| PHP | `.php` `.phtml` | real repo | 100 / 88 / 97 / 100 |
| Lua | `.lua` | real repo | 100 / 100 / 80 / 89 |
| R | `.r` | real repo | 100 / 91 / 12 / 99 |
| Erlang | `.erl` `.hrl` | cowboy | 72 / 66 / 36 / 91 |
| OCaml | `.ml` | dune | 80 / 94 / 91 / 86 |
| F# | `.fs` `.fsi` `.fsx` | Paket | 99 / 95 / 93 / 98 |
| Bash | `.sh` `.bash` `.zsh` `.ksh` | test cases | |
| PowerShell | `.ps1` `.psm1` `.psd1` | test cases | |
| Julia | `.jl` | test cases | |
| Elixir | `.ex` `.exs` | test cases | |
| Haskell | `.hs` | test cases | |
| Elm | `.elm` | test cases | |
| Nix | `.nix` | test cases | |
| HCL and Terraform | `.tf` `.hcl` `.tfvars` | test cases | |

Most low numbers come from the reference counting differently:

- C: the reference starts a function whose name is on its own line at the name, and leaves preprocessor lines out of NLOC.
- Objective-C: the reference reports 0 parameters for every method. TRACKIT counts the selector's parameters.
- Erlang: the reference lists each clause as its own function. TRACKIT merges the clauses into one.
- Dart: TRACKIT skips generated files (`AUTO GENERATED` headers, `*.g.dart`), so recall looks low on repos with generated bindings.

Kotlin, R, and Lua NLOC, Scala parameters, and PHP and C# CCN have not been checked case by case yet.

Perl is not supported. Its tree-sitter grammar needs an older tree-sitter than the one TRACKIT builds with.

## Pick languages

Set `TRACKIT_LANGS` to a comma-separated list to analyze only those languages:

```sh
TRACKIT_LANGS=go,java trackit scan .
```

Names: `python`, `typescript`, `tsx`, `javascript`, `rust`, `go`, `java`, `kotlin`, `scala`, `groovy`, `c`, `cpp`, `csharp`, `objc`, `swift`, `dart`, `zig`, `solidity`, `ruby`, `php`, `lua`, `r`, `erlang`, `ocaml`, `fsharp`, `bash`, `powershell`, `julia`, `elixir`, `haskell`, `elm`, `nix`, `hcl`.

A C++ header that ends in `.h` is parsed as C++ but reported as `c`, so `TRACKIT_LANGS=cpp` alone skips it. Use `c,cpp`.

## Add a language

Each language beyond Python, TypeScript, JavaScript, and Rust is one file in `src/langs/`. The file maps the grammar's node kinds to roles (function, branch, loop, call, and so on), lists the tokens that add to CCN, and gives the comment syntax, the clock calls, and import extraction. `src/langs/go.rs` is the smallest complete example. Add the extension to `detect` in `src/lang.rs` and the variant to `Lang` in `src/model.rs`.

## What is skipped

TRACKIT honors `.gitignore`, but still reads files that are committed despite it. It skips nested git repositories, files over 1 MiB, and minified `*.min.*` files.

It never scans these directories: `node_modules`, `bower_components`, `vendor`, `dist`, `build`, `target`, `.venv`, `venv`, `__pycache__`, `.tox`, `.nox`, `Pods`, `Carthage`, `.gradle`, `.build`, `.dart_tool`, `_build`, `.stack-work`, `dist-newstyle`, `.terraform`, `zig-cache`, `.zig-cache`, `zig-out`. It also skips `obj/` for C# and F#, and `deps/` for Elixir and Erlang. It does scan `bin/` and `out/`, since they often hold real source.

## Test, generated, and vendored files

Policy classes and the real-clock check use these path conventions.

| Class | Conventions |
|-------|-------------|
| test | `test/`, `tests/`, `__tests__/`, `__mocks__/`, Gradle `src/*Test/` and `src/testFixtures/`, `*_test.*`, `*.test.*`, `*.spec.*` |
| test, by language | Python `test_*.py` and `conftest.py`. Go `testdata/`. Java, Kotlin, Scala, and Groovy `*Test`, `*Tests`, `*Spec`, `*Suite.scala`, `*IT.java`. C# and F# `*Test`, `*Tests`, `*Tests/`, `*.Test/`. Swift and Objective-C `*Tests` and `*Tests/`. Ruby and Lua `spec/` and `*_spec`. PHP `*Test.php`. C and C++ `*_unittest`, `*_tests`, `test_*`. Haskell `*Spec.hs`. Erlang `*_SUITE.erl` and `*_tests.erl`. Julia `runtests.jl`. PowerShell `*.Tests.ps1`. Solidity `*.t.sol`. Terraform `*.tftest.hcl`. |
| generated | `generated/`, `__generated__/`, `*.generated.*`, `*_generated.*`, `*.gen.*`, `zz_generated.*`, protobuf output (`*_pb2.py`, `*.pb.go`, `*.pb.cc`, `*.pb.h`, `*_pb.ts`, `*_pb.rb`), Dart `*.g.dart`, `*.freezed.dart`, `*.mocks.dart`, .NET `*.Designer.cs` and `*.g.cs`, and any file with an `@generated` or `DO NOT EDIT` header |
| vendored | `vendor/`, `vendored/`, `_vendor/`, `third_party/`, `third-party/`, `thirdparty/`, `deps/` |

Tests are found by path only. Tests inside source files, such as Rust `#[cfg(test)]` modules or Zig `test` blocks, do not count as tests.
