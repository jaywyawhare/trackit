# Gate, suppressions, and policy

## The gate

`trackit check` compares findings with the baseline in `.trackit-baseline.json` and fails only on new ones. Create the baseline once with `trackit check --update-baseline` and commit it. The JSON report gets a `check` object with the details.

A baselined finding whose metric moved is `worse` or `better`, not absent plus new. CCN going from 16 to 17 is the same finding, now worse.

A finding that went away is `fixed` when the code is still there and no longer triggers the rule. It is `removed` when the file or function was deleted, the file was excluded, the rule changed, or a threshold change hid it. Removed findings should not count toward a fix rate.

Entries follow files that git sees renamed since the baseline's commit, and functions that moved or were renamed, matched by a hash of the body without whitespace. A passing run rewrites carried entries to their new place. `fingerprint_version` records the fingerprint scheme.

Options:

- `--no-decline`, or `[gate] no_decline = true`, also fails when a baselined finding at or above `--fail-on` gets worse, and on any worsening inside a top hotspot. The stored values tighten when they improve.
- `--base REF` with `--changed-lines`, or `[gate] changed_lines = true`, counts a finding as new only when its span touches a changed line. Old debt in a touched file is reported but does not fail. A change under 20 lines is flagged `small_change`, and ratio checks are skipped for it.
- `--policy-from REF` reads `trackit.toml` and the baseline from a git ref instead of the checkout, so a pull request cannot loosen thresholds or edit the baseline to pass. `A...` means the merge base of `A` and HEAD. In this mode the checkout's baseline is never rewritten.

The baseline records the rule set. Findings from a rule the baseline has never seen are reported but do not fail until `--update-baseline`. A baseline written before rules were recorded counts as having seen the original eight rules.

## Pull requests

`trackit check --base origin/main` also takes:

- `--markdown FILE`: the verdict, counts of new, fixed, unchanged, and suppressed findings, the new findings, hotspots touched, and metric changes in changed files.
- `--github-annotations`: workflow commands for new findings, anchored on a changed line inside the function so GitHub shows them in the diff.
- `--badge FILE`: shields.io endpoint JSON.
- `--sarif FILE`: SARIF 2.1.0 with `automationDetails.id`, `primaryLocationLineHash`, rule severity, precision, and tags, and related locations for clone partners.

The composite action in `action.yml` builds TRACKIT, runs `check` in diff mode on pull requests, writes the job summary and annotations, and can upload SARIF:

```yaml
- uses: actions/checkout@v4
  with: { fetch-depth: 0 }
- uses: jaywyawhare/trackit@main
  with: { fail-on: error, upload-sarif: "true", badge: badge.json }
```

Without the action, fetch enough history for the merge base and run:

```sh
trackit check . --policy-from origin/main... --base origin/main --changed-lines --sarif trackit.sarif
```

To publish a badge, push `badge.json` from the default branch to a `badges` branch and point shields at `https://img.shields.io/endpoint?url=https://raw.githubusercontent.com/OWNER/REPO/badges/badge.json`.

## Suppressions

Put a directive in a comment, in the language's own comment syntax:

```python
# trackit-ignore: complexity/ccn dispatch table, flat by design
def handle(op): ...

def legacy(a, b, c, d, e, f, g):  # trackit-ignore: size/params public API expires=2027-06-30
```

The comment goes on the finding's line or above it, with only comments, decorators, or attributes in between. `trackit-ignore-file: RULE REASON` anywhere in a file covers the whole file. RULE is a rule id, a glob such as `complexity/*`, or `*`, and several are separated by commas. A reason is required. A directive without one is ignored with a warning.

Suppressions that cover many files go in `.trackit-suppress.toml`:

```toml
[[suppress]]
rule = "complexity/*"
path = "src/parser/**"
symbol = "Parser.parse_*"     # optional
reason = "generated grammar tables, rewrite tracked in #123"
author = "ann"                # optional
expires = "2027-03-31"        # optional, YYYY-MM-DD
```

A suppressed finding never fails the gate. It moves from `findings` to `suppressed` in JSON, shows up in SARIF with a justification, and the text and markdown output say how many findings each suppression hides. An expired entry stops applying and prints a warning. An invalid date or a missing reason is an error.

## Policy

`trackit.toml` can turn rules off or change their severity per path. Nothing applies unless you configure it.

```toml
[policy.rules]                 # by rule id or glob
"size/params" = "warn"         # off, warn, or error

[policy.classes.test]          # built-in classes: test, generated, vendored
mode = "warn"
thresholds = { ccn = { warn = 25, error = 40 }, function_nloc = { warn = 200 } }

[policy.classes.generated]
mode = "off"

[[policy.paths]]               # later entries win
glob = ["src/legacy/**"]
rules = { "complexity/cognitive" = "off" }
thresholds = { ccn = { warn = 30 } }
```

`off` removes findings from every output and the exit code, and keeps their baseline entries. `warn` and `error` set the severity. A class's `glob` adds patterns to the built-in ones listed in [languages](languages.md#test-generated-and-vendored-files). A clone threshold set per path can only drop or regrade clones found with the global `clone_tokens`.

## Agents and hooks

- `trackit check --staged` analyzes the git index instead of the worktree.
- `trackit hook install` writes a pre-commit hook that runs `check --staged`. Running it again changes nothing. It refuses to replace another hook unless you pass `--force`, which moves the old hook aside, and `hook uninstall` puts it back. Commit a baseline first, or every existing finding counts as new.
- `trackit check --for-agent` prints one line of JSON: `ok`, `failing`, and the new findings with file, line range, rule, message, and a fix hint.
- `trackit mcp` serves `check` and `scan` as MCP tools over stdio.

A snippet for `AGENTS.md` or `CLAUDE.md`:

```markdown
Before committing, run `trackit check --for-agent` (or the `check` MCP tool) and fix every
new finding. Do not move code around only to hide it from the metric.
- complexity/ccn, complexity/cognitive: return early, name conditions, split by responsibility.
  A helper that holds the same tangle is not a fix.
- size/function-nloc, size/file-nloc: give each separate job its own name and place.
  Do not split into numbered parts that share state.
- size/params: group arguments that travel together into a type, not a dict.
- size/nesting: invert conditions and extract the loop body.
- duplication/clone: extract one copy if both change for the same reason. Otherwise keep both
  and add `trackit-ignore: duplication/clone <why>`.
- smell/*: name each separate step or condition, and move logic to the code that owns the data.
- test/real-clock: inject a clock or a fake timer instead of sleeping.
If a finding is intended, suppress it with a reason.
```
