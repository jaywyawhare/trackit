# Import graph

`scan`, `check`, and `all` build a file-level import graph and add an `architecture` key to the JSON report. Imports are read in the same parse as the metrics and cached with them. `trackit graph PATH` prints the graph as JSON, or as Graphviz with `--format dot`.

## Resolution

Python resolves absolute and relative imports, packages, `src` layouts, and namespace packages. `from m import n` points at the submodule `m.n` when it exists.

TypeScript and JavaScript resolve `import`, `export ... from`, `require`, and literal `import()`. They probe extensions (`./x.js` finds `x.ts`), index files, tsconfig and jsconfig `paths` and `baseUrl` (following relative `extends`), and workspace packages by their `package.json` name and `exports` conditions.

Rust resolves `mod`, `use crate::`, `super::`, and `self::`, child modules, and the crate's own library name. It does not follow `#[path]`.

The other languages give each import as a path-like spec. TRACKIT tries it relative to the importing file, then as a file or directory whose path ends with the spec, then the longest tail of the spec that names a file or directory in the repo. This covers Go module paths, Java packages, and C includes.

An import that matches nothing in the repo is listed as external under its package name. A relative import that points nowhere is listed as unresolved.

## Edge kinds

Edges are `runtime`, `type` (TypeScript `import type`, Python under `if TYPE_CHECKING:`), `deferred` (Python imports inside functions, TypeScript `import()`), or `mod` (Rust `mod x;`). Teams often use type-only and deferred imports on purpose to break cycles, so only `runtime` edges count for cycles, cyclicity, and instability by default. The summary also gives `cycle_groups_all_edges` and `relative_cyclicity_all_edges`, so hidden cycles stay visible. The `type_only`, `deferred`, and `rust_mod` settings switch each kind on.

## Cycles and metrics

Cycle groups are strongly connected components. For each group, `cut` lists edges whose removal makes it acyclic. TRACKIT picks them greedily over the group's elementary cycles (capped by `max_cycles`), preferring edges that break more cycles, then fewer import statements, then churn of the importing file, and drops cuts that turn out unneeded.

Relative cyclicity is 100 times the square root of the sum of squared cycle group sizes, divided by the number of modules. Instability is Ce / (Ca + Ce) per module in `trackit graph`, and the mean in the summary. In `all`, pairs of files that change together in history but have no import path between them are listed as `modularity_violations`.

## Findings

- `architecture/cycle`: one per cycle group, a warning.
- `architecture/forbidden-dependency`: an error.
- `architecture/wide-directory`: more than 15 source files plus subdirectories, a warning.

Fingerprints use paths only, so existing violations stay in the baseline.

```toml
[architecture]
type_only = "exclude"         # or "include"
deferred = "exclude"
exclude = ["tests/fixtures"]  # path prefixes or globs left out of the graph
cycle_severity = "warning"
wide_directory = 15           # 0 turns it off
layers = [                    # top to bottom: a lower layer must not import a higher one
  { name = "api", paths = ["src/app/api/**"] },
  { name = "domain", paths = "src/app/domain" },
]
forbid = [{ from = "src/app/domain/**", to = ["requests", "src/app/api/**"], reason = "domain stays pure" }]
```

## Agreement

On five example repos in Python and TypeScript, the graph found exactly the same edges and cycle groups as established import analyzers for those languages (precision and recall 1.0).

The graph is cached by file contents, config, and config file stamps, so a warm run only hashes files.

## Known gaps

Resolution does not follow Rust `#[path]`, Python `sys.path` edits, or bundler aliases outside tsconfig. OCaml edges come only from `open`, `include`, and module aliases, not from `Foo.bar` references.
