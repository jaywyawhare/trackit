# Rules

Every finding has a rule id, a severity (`error`, `warning`, or `note`), a file, and a line range. `check --fail-on` sets the lowest severity that fails, `error` by default.

## Rules

| Rule | Fires when (defaults) | Severity |
|------|-----------------------|----------|
| `complexity/ccn` | A function's cyclomatic complexity is at least 15, or 25 | warning, error |
| `complexity/cognitive` | A function's cognitive complexity is at least 15, or 25 | warning, error |
| `size/function-nloc` | A function has more than 80 lines of code | warning |
| `size/params` | A function takes more than 6 parameters | warning |
| `size/nesting` | Blocks nest deeper than 4 levels | warning |
| `size/file-nloc` | A file has more than 1000 lines of code | warning |
| `duplication/clone` | Two places share at least 100 tokens of the same code | warning |
| `history/hotspot` | A file is among the 10 with the most churn and complexity, with at least 5 commits | note |
| `history/missing-cochange` | `check --base`: a changed file's strongly coupled partner did not change | warning |
| `architecture/cycle` | Files import each other in a cycle | warning |
| `architecture/forbidden-dependency` | An import breaks a `layers` or `forbid` rule | error |
| `architecture/wide-directory` | A directory holds more than 15 source files and subdirectories | warning |
| `smell/bumpy-road` | 3 or more separate conditional chunks reach nesting depth 2 | warning |
| `smell/complex-conditional` | 3 or more boolean operators in one condition | warning |
| `smell/brain-method` | Long, complex, deeply nested, and touching many names at once | warning |
| `test/real-clock` | A test sleeps, or reads the real clock | warning, note |

[History, health, and targets](history.md#smells) has the exact smell definitions. [Import graph](architecture.md) has the architecture rules.

## Settings

Thresholds go in `trackit.toml` at the repo root. Each key is optional and falls back to its default.

| Key | Default | Meaning |
|-----|---------|---------|
| `ccn` | `{ warn = 15, error = 25 }` | Cyclomatic complexity per function |
| `cognitive` | `{ warn = 15, error = 25 }` | Cognitive complexity per function |
| `function_nloc` | `{ warn = 80 }` | Lines of code per function |
| `params` | `{ warn = 6 }` | Parameters per function |
| `nesting` | `{ warn = 4 }` | Nesting depth |
| `file_nloc` | `{ warn = 1000 }` | Lines of code per file |
| `clone_tokens` | `{ warn = 100 }` | Shortest clone, in tokens |
| `[hotspot]` | `top = 10`, `min_commits = 5`, `severity = "note"` | How many hotspots to report, and from how many commits |
| `[smells]` | see [smells](history.md#smells) | `bumps`, `cond_ops`, `brain_nloc`, `brain_ccn`, `brain_nesting`, `brain_names`, `brain_severity`, `real_clock` |
| `[architecture]` | see [import graph](architecture.md#findings) | Edge kinds, excludes, layers, and forbidden imports |
| `[gate]` | `no_decline = false`, `changed_lines = false` | See [the gate](gate.md#the-gate) |
| `[policy]` | none | Rules and thresholds per path, see [policy](gate.md#policy) |

A level with only `warn` never reaches `error`. Set `error` to add it:

```toml
function_nloc = { warn = 80, error = 200 }
```

## Metrics

| Metric | Definition |
|--------|------------|
| `ccn` | McCabe cyclomatic complexity: 1 plus each branch, loop, case, catch, and short-circuit operator. |
| `cognitive` | Cognitive complexity: branches and loops cost 1 plus their nesting depth, and each run of the same boolean operator costs 1. |
| `nloc` | Lines that hold code, not blank lines or comments. |
| `params` | Declared parameters. |
| `max_nesting` | Deepest nesting of blocks inside the function. |
| duplication | Token runs of at least `clone_tokens` that appear in two places. Literals are normalized, so code that differs only in strings or numbers still matches. |
