# difftrim

![difftrim shrinking a 55 hunk change in spf13/cobra to one line](docs/demo.gif)

`git bisect` tells you which commit broke a test. difftrim tells you which lines inside that commit did.

You give it a base, a head and a test command. It runs delta debugging (ddmin) over the diff itself, first over files, then hunks, then single lines, using several git worktrees in parallel. It hands back the smallest patch that still makes the test fail, and with `--split` it also makes a branch with everything else in the change, which passes the test and can be merged on its own.

The recording above is a real run on [spf13/cobra](https://github.com/spf13/cobra): the full v1.9.0 to v1.10.0 change (55 hunks in 20 files, including a go.mod bump) with one planted line in `args.go`. difftrim finds that line in 28 test runs, and the `difftrim/rest` branch with the other 54 hunks passes `go test`.

## Install

```
cargo install --git https://github.com/zaydmulani09/difftrim
```

Or build from a clone with `cargo build --release` and put `target/release/difftrim` on your PATH. It needs `git` at run time and nothing else. Tested on Linux.

## Usage

```
difftrim --base main --head feature --match 'FAIL: TestExactArgs' -- go test ./...
```

- `--base` is a revision where the test passes, `--head` one where it fails (default `HEAD`).
- Everything after `--` is the test command. Exit code 0 is a pass. A single quoted argument runs through `sh -c`.
- `--match REGEX` says what the original failure looks like. Without it, any run with the same exit code as the head run counts as the failure. With compiled languages you almost always want `--match`, because a build error and a test failure often share an exit code (`go test` and `cargo test` both do).
- `-j N` sets the number of workers. Each one has its own worktree.
- `--split` creates `difftrim/culprit` and `difftrim/rest` branches.
- `--retries N` runs a candidate up to N more times when it does not fail, for tests that only fail some of the time.
- `--level file|hunk` stops early if you only want the failing files or hunks.
- `--naive` tests every hunk alone on top of base and exits. It is there for comparison.
- `--plain` prints a log instead of the live view (it is also used when stderr is not a terminal). `--json PATH` writes the numbers.

Real output from the run in the recording (`--plain`, the patch goes to stdout, the log to stderr):

```
 difftrim: the failure needs 1 line in 1 file (1 hunk)
           out of 55 hunks, 536 changed lines (+391 -145) in 20 files

  diff --git a/args.go b/args.go
  index ed1e70c..ffe565b 100644
  --- a/args.go
  +++ b/args.go
  @@ -93,7 +93,7 @@ func MaximumNArgs(n int) PositionalArgs {
   // ExactArgs returns an error if there are not exactly n args.
   func ExactArgs(n int) PositionalArgs {
   	return func(cmd *Command, args []string) error {
  -		if len(args) != n {
  +		if len(args) < n {
   			return fmt.Errorf("accepts %d arg(s), received %d", n, len(args))
   		}
   		return nil

  tests run   28  (5 fail, 8 pass, 15 unresolved; 3 answered from cache, 14 widened by dependencies)
  wall time   14.5s with 4 workers (30.4s of test time)
  per-hunk    55 hunks: testing each one alone would take 55 runs and cannot see interactions
  rest        everything else passes the test (54 hunks, 534 changed lines (+390 -144) in 19 files)
  patch       difftrim.patch (applies cleanly to main)
```

To reproduce it: `bench/cobra-setup.sh /tmp/cobra` builds that repo (it clones cobra), then run the command from `docs/demo.sh`. The `-skip TestFailGen` in the demo skips one cobra test that fails when run as root, which has nothing to do with difftrim.

The live view shows the three levels as a tree with bars that shrink as units are removed, the counts of passing, failing and unresolved runs, the smallest failing set found so far, and what each worker is doing.

## How it works

1. **Reading the change.** `git diff --raw -M` gives the changed files with rename detection, and `git diff -U0` on each pair of blobs gives the hunks. Every hunk is cut into small pieces. Removed and added lines that look alike (by shared tokens) are paired as replacements, the rest become plain deletions or insertions, and neighbouring pieces are glued together until brackets balance (or, for Python, until an indented block is complete), so most pieces are valid code on their own. Renames, mode changes, symlinks and binary files are separate pieces. Before anything runs, difftrim rebuilds the head tree from the pieces in memory and checks that it matches byte for byte.

2. **Testing a candidate.** A candidate is a set of pieces applied on top of base. Each worker owns a git worktree under `.git/difftrim/`. To test a candidate it writes only the files whose content differs from what that worktree has now, so unchanged files keep their timestamps and incremental builds stay incremental (Go's build cache, Cargo's `target/` in each worktree). The worktrees are kept between runs, so the second run in a repo starts warm. Each run is classified as FAIL (same exit code as the head run and `--match` matches), PASS (exit 0) or UNRESOLVED (anything else, including timeouts). Results are cached by piece set.

3. **ddmin.** The classic algorithm from Zeller and Hildebrandt, run three times: over files, over the surviving hunks, then over the surviving pieces. With N workers it starts by splitting into N parts and evaluates candidates in waves of N, always taking the first failing one in a fixed order, so the result does not depend on which worker finishes first.

4. **Dependencies.** Plain ddmin wastes most of its runs on candidates that do not compile: a function signature change without its call sites, an import without its use, a go.mod bump without go.sum. difftrim builds a graph between pieces from what they define and use (functions, types, constants, imports, locals within a hunk; regex based, for Go, Rust, Python, JavaScript/TypeScript and C-like files) and links manifest files with their lock files. At the file and hunk levels every candidate is closed under that graph, so it does not test half of a rename. At the line level it tries the closure only after a candidate comes back unresolved. On top of that, when a run is unresolved, difftrim reads `file:line` locations from the compiler or traceback output, maps each line back to the piece it came from (or the base line it kept), and tries a repaired candidate that adds the missing piece or drops the broken one.

5. **Output.** The minimal set is written as a normal `git diff` patch (checked with `git apply --check` against base), the rest of the change is tested once, and `--split` commits both as branches.

## Measured results

All numbers are from this machine: a shared 4 core Linux box with other jobs running, so wall times are noisy. "Test runs" includes the baseline runs of head and base. The synthetic repos come from `tests/common/mod.rs`: four modules with refactors, renamed helpers used across modules, deleted and added functions, and one planted line. Run them with `cargo test --release --test bench -- --ignored --nocapture`.

| case | workers | test runs | wall | result |
|---|---|---|---|---|
| Go, 41 hunks, difftrim | 1 | 11 | 2.7s | 1 line |
| Go, 41 hunks, difftrim | 4 | 21 | 3.4s | 1 line |
| Go, 41 hunks, each hunk alone | 4 | 41 | 4.8s | finds the hunk |
| Rust, 41 hunks, difftrim | 1 | 11 | 3.8s | 1 line |
| Rust, 41 hunks, difftrim | 4 | 21 | 3.3s | 1 line |
| Rust, 41 hunks, each hunk alone | 4 | 41 | 3.9s | finds the hunk |
| Go, 817 hunks, 2859 lines, difftrim | 1 | 14 | 5.4s | 1 line |
| Go, 817 hunks, 2859 lines, difftrim | 4 | 31 | 6.2s | 1 line |
| Go, 817 hunks, each hunk alone | 4 | 817 | 115.4s | finds the hunk |
| Python, 41 hunks, test sleeps 1s, difftrim | 1 | 11 | 12.0s | 1 line |
| Python, 41 hunks, test sleeps 1s, difftrim | 4 | 21 | 7.9s | 1 line |
| Python, 41 hunks, test sleeps 1s, each hunk alone | 4 | 41 | 11.8s | finds the hunk |

On cobra (v1.9.0 to v1.10.0 plus one planted line, `bench/cobra-bench.sh`):

| mode | workers | test runs | wall |
|---|---|---|---|
| difftrim | 1 | 18 | 8.9s |
| difftrim | 4 | 28 | 13.6s |
| difftrim `--no-deps` | 1 | 21 | 7.2s |
| each hunk alone | 4 | 55 | 18.3s |
| each hunk alone | 1 | 55 | 29.5s |

Cases where the dependency handling matters (from `tests/scenarios.rs`):

- A signature change `Scale(x)` to `Scale(x, k)` with the bug in its body and three call sites in two other packages. difftrim returns exactly the 5 changed lines (10 diff lines) that are needed, in 22 runs. With `--no-deps` it takes 403 runs (349 of them do not compile) and returns 33 diff lines, because plain ddmin cannot remove a three-file rename one piece at a time.
- Two constants in different files that only fail together: difftrim returns both lines. `--naive` reports that no hunk fails on its own.

What the numbers say: on these sizes the test count grows roughly with the log of the change size (14 runs for 817 hunks against 817 for one-hunk-at-a-time). Extra workers help when the test spends its time waiting (1.5x in the sleep case), but on CPU bound tests on a busy 4 core box they mostly add runs and do not save time. `-j 1` or `-j 2` is often the better choice there. The cobra `--no-deps` run was faster than the default here because the culprit file was reachable without hitting the dependency chains; on changes that rename or re-sign things across files, plain ddmin gets much worse, as in the signature case.

## Tests

`cargo test` runs unit tests and integration tests that build real git repos and run real `go test`, `cargo test`, `python3 -m unittest` and `node --test`:

- one planted line among 41 to 44 hunks in a Go module, a Rust crate, a Python package and a JS package, asserting the patch is exactly that line,
- the two-constant interaction, the signature change with call sites, a flaky failure that shows up only every third run (`--retries 2`),
- `--split` on a change with a rename plus edit, a deleted file, an added file, a binary file, a chmod and a symlink change, asserting that `git diff difftrim/rest feature` is exactly the culprit and that the rest branch passes,
- candidates that hang until `--timeout` kills their process group,
- an 817 hunk, 2859 line change.

CI runs the same suite on ubuntu-latest.

## Limits

- The dependency graph is name based, not a parser. It links pieces that share a defined name, so a common name can tie unrelated pieces together (that only makes candidates bigger, the final line level still removes what is not needed) and a dependency it cannot see by name still costs unresolved runs. The error-location repair covers part of that gap.
- The answer is 1-minimal in the ddmin sense: removing any single remaining piece, or any dependency group, makes the failure go away. It is not guaranteed to be the globally smallest set.
- If the failure has two independent causes, you get one of them, and the report says the rest still fails.
- Tests that write into tracked files of the worktree will confuse it. Untracked output is fine.
- The first run in a repo creates one worktree per worker and does a cold build in each. Cargo projects pay that per worker.
- `--match` is close to required for compiled languages.
- Submodule changes are skipped with a warning.
- Python bytecode caching is turned off for test runs (`PYTHONDONTWRITEBYTECODE=1`) because `.pyc` files are keyed on mtime and size, and a one character change in the same second would be missed.

## Compared with other tools

- [git bisect](https://git-scm.com/docs/git-bisect) finds the first bad commit. It cannot look inside a commit. People work around that by splitting a commit with `git checkout -p` or `git add -p` into tiny commits and bisecting those by hand; difftrim automates that and also handles pieces that only fail together.
- [C-Reduce](https://github.com/csmith-project/creduce), [C-Vise](https://github.com/marxin/cvise), [Shrink Ray](https://github.com/DRMacIver/shrinkray) and [Picire](https://github.com/renatahodovan/picire) reduce an input file (a crashing C program, a test case). They shrink content, not a change between two revisions, and they do not keep the rest of the change around.
- The algorithm is from [Simplifying and Isolating Failure-Inducing Input](https://www.st.cs.uni-saarland.de/papers/tse2002/) (Zeller and Hildebrandt, 2002). Zeller's earlier work applied it to changes between program versions; difftrim is a practical take on that for git repos, with worktrees, caching, dependency grouping and the split.

## License

MIT, see [LICENSE](LICENSE).
