# History, health, and targets

## History and hotspots

`trackit history PATH` mines git for churn, authors, fix commits, change entropy, logical coupling, and hotspots. Churn matches `git log --numstat` exactly on the example repos. Records are cached per commit, so a warm run only reads new commits.

## Line metrics

With `--lines`, `history` also tracks every line through the commit graph, the way blame does, and reports these per period (30 days, 90 days, 365 days, and all, counted back from the tip commit):

- Rework rate: changed lines that modify or delete code younger than `--rework-days`, 21 by default. Changes are split into new work, refactor, and rework.
- Survivorship: the share of lines added in the period that are still at the tip.
- Moved and copied lines: added runs of 3 or more meaningful lines deleted elsewhere in the same commit, and added blocks of 5 or more meaningful lines already present in the file or added earlier in the commit.
- An AI, human, and untracked split of all of the above. Lines come from git-ai notes (`refs/notes/ai`, authorship v3: session keys are AI, `h_` keys are human). Otherwise, a commit with an agent co-author trailer or an agent author counts as AI. Everything else is untracked, not human.
- Ownership: the main author per file and directory by added lines, fragmentation (how evenly revisions spread across authors), knowledge islands (one author owns at least `--island-threshold`, 0.95 by default, of 20 or more added lines), and truck factor per module. `--former a@x,b@y` shows what is at risk if those people leave.

Line tracking roughly doubles a cold `history` run, so it is opt-in. First-parent mode has no line metrics. Lines older than `--since` or the commit limit count as refactor.

## Co-change warnings

`trackit check --base REV` warns `history/missing-cochange` when a changed file has a strongly coupled partner that did not change. Tune it with `--cochange-degree` (0.6) and `--cochange-min-shared` (5), or turn it off with `--no-cochange`. These warnings never enter the baseline.

## Smells

The same parse records, per function, `bumps`, `cond_ops`, `distinct_names`, `sleeps`, and `clock_reads`.

| Rule | Fires when (defaults) |
|------|-----------------------|
| `smell/bumpy-road` | 3 or more separate top-level conditional chunks that each reach nesting depth 2. An if, else-if, else chain is one chunk. |
| `smell/complex-conditional` | 3 or more boolean operators in one condition (`??` does not count) |
| `smell/brain-method` | NLOC at least 70, CCN at least 15, nesting at least 3, and at least 40 distinct names |
| `test/real-clock` | a test file sleeps (warning) or reads the real clock (note) |

All four are warnings or notes, so upgrading never fails a `check --fail-on error` gate. Override them in `trackit.toml` under `[smells]`: `bumps` and `cond_ops` as `{ warn, error }`, `brain_nloc`, `brain_ccn`, `brain_nesting`, `brain_names`, `brain_severity`, and `real_clock`.

`test/real-clock` knows each language's sleep and clock calls, such as Python `time.sleep` and `datetime.now`, JavaScript `setTimeout` and `Date.now`, Rust `thread::sleep` and `Instant::now`, Go `time.Sleep` and `time.Now`, and Java `Thread.sleep` and `Instant.now`. It follows Python import aliases. It skips waits of zero, benchmarks, and code under a fake clock (`freeze_time`, `time_machine`, `useFakeTimers`, `tokio::time::pause`, and each language's equivalents). Calls in nested functions count for the outermost function. Calls at module level are not reported.

## Health

Health (formula `h1`) is a score from 1 to 10 for each file that has functions:

```
P(function) = max(ccn, cognitive) points (1 at warn, 2 at error) + long function 1 + params 0.5
            + nesting 1 + bumpy road 1 (+0.5 per extra bump, at most 2)
            + complex conditional 0.5 (1 at error) + brain method 2
P(file)     = sum of P(function) + 1 for a large file
health      = 1 + 9 * exp(-P(file) / 4), rounded to 2 decimals
```

The bands are: healthy at 9 or above, warning from 4 to 9, alert below 4. The repo gets three numbers: `average` (weighted by NLOC), `hotspot` (weighted by commit count, needs history), and `worst`. They appear in the JSON report under `health` and in the text summary.

## Refactoring targets

`trackit targets PATH` ranks the files to fix first (formula `t1`). `history` and `all` include the same list.

```
score = (10 - health) / 9 * commits / max_commits * (1 + (partners/max + authors/max + findings/max) / 3)
```

`partners` counts files with logical coupling, and `findings` counts the file's findings other than hotspots.

- X-Ray (`--xray N`, 10 hotspot files by default): every non-merge commit that changed one of those files is diffed against its first parent, and the changed lines are mapped to the functions of that revision. Functions are matched by qualified name, and renames are not followed.
- Live clones: clone pairs across two files that also change together, ranked by coupling.
- Coverage (`--coverage FILE`, LCOV or Cobertura XML, also on `all`): line coverage per function, and a list of complex, churned, untested functions ranked by `(1 - coverage) * ccn * ln(1 + commits)`. Report paths are matched as absolute paths under the repo, relative to Cobertura `<source>` roots, or by a unique path suffix. `--coverage-map FROM=TO` rewrites prefixes.

## Known gaps

- Rename tracking can split a file's history across parallel branches.
- A cold `history` run uses 400 to 500 MB of memory on large repos.
