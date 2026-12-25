<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/trackit-banner-dark.svg" />
    <img src="assets/trackit-banner-light.svg" alt="TRACKIT: code quality for any repo, in one fast binary" width="100%" />
  </picture>
</p>

TRACKIT measures the code in a repository: complexity and size per function, duplicated code, git hotspots, and the import graph. It keeps a baseline, so CI fails only when a change makes things worse. It runs locally as one binary and makes no network calls.

## Install

You need a Rust toolchain.

```bash
cargo install --path .     # or: cargo build --release, then use target/release/trackit
trackit --help
```

## Quickstart

```bash
trackit scan .
```

On [cobra](https://github.com/spf13/cobra) this prints:

```text
files 36  functions 802  nloc 12624  avg ccn 2.79  max ccn 47
duplication 28.82% (3638 of 12624 lines, 204 clone pairs)
health avg 5.10  hotspot n/a  (21 healthy, 10 warning, 4 alert)  worst 1.04 completions_test.go

findings: 10 error, 86 warning, 0 note
  error   complexity/cognitive   completions.go:316   `getCompletions` has cognitive complexity 106 (limit 25)
  error   complexity/cognitive   command.go:905       `execute` has cognitive complexity 60 (limit 25)
  ...
timings: scan 43ms  dup 3ms  arch 0ms  rules 1ms  total 60ms
```

To gate on it, accept today's findings once and commit the baseline:

```bash
trackit check . --update-baseline   # writes .trackit-baseline.json
trackit check .                     # exit 1 only on findings the baseline does not have
```

`check` exits with 0 when nothing new fails, 1 when something does, and 2 when the run is incomplete. See [the gate](docs/gate.md).

## Commands

| Command | What it does |
|---------|--------------|
| `scan` | Metrics per function and file, duplication, and findings |
| `check` | `scan` compared with the baseline. `--base origin/main` limits it to what a branch changed. |
| `history` | Churn, authors, fix commits, coupling, and hotspots from git |
| `trend` | Metrics at past commits, `--daily` for one per day |
| `all` | `scan`, `history`, and duplication in one run |
| `graph` | The import graph as JSON, or Graphviz with `--format dot` |
| `targets` | Files to fix first, function hotspots, and untested complex code with `--coverage FILE` |
| `hook install` | A pre-commit hook that runs `check --staged` |
| `mcp` | `check` and `scan` as MCP tools over stdio |

Add `--json FILE` to any report, with `-` for stdout. `scan`, `check`, and `all` also write SARIF with `--sarif FILE`. Run any command with `--help` for its flags.

## Languages

TRACKIT reads 33 languages with tree-sitter and gives each the same reports:

Python, TypeScript, TSX, JavaScript, Rust, Go, Java, Kotlin, Scala, Groovy, C, C++, C#, Objective-C, Swift, Dart, Zig, Solidity, Ruby, PHP, Lua, R, Erlang, OCaml, F#, Bash, PowerShell, Julia, Elixir, Haskell, Elm, Nix, and HCL.

```bash
TRACKIT_LANGS=go,java trackit scan .   # only these languages
```

On real repositories in Go, Java, Swift, Zig, Solidity, Groovy, and Ruby, 98 to 100 percent of functions get the same CCN as an established reference counter. See [languages](docs/languages.md) for every language, where the numbers differ and why, and which files are skipped.

## CI

```bash
trackit check . --policy-from origin/main... --base origin/main --changed-lines --sarif trackit.sarif
```

`--policy-from` reads `trackit.toml` and the baseline from the base branch, so a pull request cannot loosen its own gate. `--changed-lines` counts only findings on lines the branch touched. The action in `action.yml` runs the same and annotates new findings in the diff:

```yaml
- uses: actions/checkout@v4
  with: { fetch-depth: 0 }
- uses: jaywyawhare/trackit@main
  with: { fail-on: error, upload-sarif: "true" }
```

## Agents

```bash
trackit check --for-agent   # one JSON line with each new finding and a fix hint
trackit hook install        # check staged changes before every commit
trackit mcp                 # serve check and scan as MCP tools
```

A finding from `--for-agent` looks like this:

```json
{"rule":"complexity/cognitive","file":"completions.go","line":316,"end_line":585,"symbol":"getCompletions",
 "message":"`getCompletions` has cognitive complexity 106 (limit 25)","severity":"error","state":"new",
 "hint":"Hard to follow. Ask what a reader must hold in their head: flatten nesting with early returns, ..."}
```

[The gate](docs/gate.md#agents-and-hooks) has a snippet for `AGENTS.md`.

## Config

Thresholds go in `trackit.toml` at the repo root. Every key is optional:

```toml
ccn = { warn = 15, error = 25 }
cognitive = { warn = 15, error = 25 }
function_nloc = { warn = 80 }
params = { warn = 6 }
nesting = { warn = 4 }
file_nloc = { warn = 1000 }
clone_tokens = { warn = 100 }
```

To accept a finding, add a comment with a reason on its line or the line above:

```python
def legacy(a, b, c, d, e, f, g):  # trackit-ignore: size/params public API, kept for callers
```

See [rules](docs/rules.md) for every rule and setting, and [the gate](docs/gate.md#policy) for settings per path.

## Documentation

[Rules](docs/rules.md), [languages](docs/languages.md), [the gate](docs/gate.md), [import graph](docs/architecture.md), and [history, health, and targets](docs/history.md).
