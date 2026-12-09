# Testing

```sh
cargo test --workspace     # everything
cargo xtask ci             # audio backend, fmt, clippy -D warnings, tests, pdf-deps, lock-patches, layers, budget file, assets, test-binaries, wasm
cargo xtask ci --affected  # the same gates, scoped to crates your change can affect
cargo xtask ci --lint      # every check except running the tests (CI's `lint` leg); --tests: the tests
```

The After Effects test projects of `crates/aep` are not in the repository; without them the
`crates/aep`, engine and ui-egui tests that need one print `SKIPPED: fixture <name> missing` and
pass. They live in [storytold/effectcraft-corpus](https://github.com/storytold/effectcraft-corpus).
`cargo xtask aep-corpus` fetches them at the commit pinned in `crates/aep/tests/fixtures/corpus.lock`,
checks every file against the SHA-256 listed there (any mismatch fails and installs nothing) and
installs them in `corpus/aep`. Point `EFFECTCRAFT_AEP_FIXTURES` at that folder to run those tests
too, and set `EFFECTCRAFT_AEP_FIXTURES_REQUIRED=1` as well to make a missing project fail its test
instead of skipping (a corpus run that must not pass by skipping):

```sh
cargo xtask aep-corpus
EFFECTCRAFT_AEP_FIXTURES=corpus/aep EFFECTCRAFT_AEP_FIXTURES_REQUIRED=1 cargo test -p effectcraft-aep
```

The PR gate (ci.yml) and the macOS leg on main (ci-macos.yml) fetch the corpus this way, cache it
under the pin and set both variables, so the corpus tests run on every pull request and on macOS.

The container and typed-view tests are in `craft-aep` ([storytold/craft-libs](https://github.com/storytold/craft-libs)),
which reads the same corpus from `CRAFT_AEP_FIXTURES` (and `CRAFT_AEP_FIXTURES_REQUIRED`).

The `dev` profile keeps debug info to line tables (fast builds, readable backtraces). To debug
interactively — local variables, parameters, column breakpoints — build with the `dev-full`
profile: `cargo run --profile dev-full -p effectcraft -- --demo` (see `CONTRIBUTING.md`).
The CI gate and the macOS leg build their tests without debug info or symbols (`dev-debug`/`dev-strip`
in `.github/workflows/ci.yml` and `.github/workflows/ci-macos.yml`): a failing test still names its file
and line, but backtrace frames there have no names; reproduce locally for a readable backtrace.

`cargo xtask ci` builds in the dev profile and runs the tests with `cargo nextest run` (plus
`cargo test --doc`) when `cargo-nextest` is installed, and with `cargo test` otherwise (no `gpu` group,
no retry profile, and `--shard` errors). The minimum nextest is 0.9.150 (`.config/nextest.toml`):
`cargo install cargo-nextest --locked --version 0.9.150` or newer. It then
runs `missing_translations_report` with `--nocapture`, which prints the interface strings each
language has no translation for. Those strings show in English; the report always passes.

Direct nextest runs, including archived coverage shards, serialise the tests that make a wgpu device
through the `gpu` test group in `.config/nextest.toml`: `effectcraft-gpu`, `effectcraft-sam2`, the
CLI's `cli::gpu_adapter` module, the ui-egui lib modules `display_gpu` and `frames`, and every ui-egui `it`
module with a test that uses `gpu_test` (`.wgpu()`, `wgpu_setup`, `Gpu::headless`,
`render_serialized`). Their process-local mutexes cannot coordinate nextest's separate processes;
competing software devices can time out during readback. The filter names modules, not tests, so
renaming a test cannot move it out of the group; the one named test is
`ui_crypto_pick::picks_on_the_gpu_viewer`, whose module's other tests are too slow to serialise.
A ui-egui `it` test that can make a device (even only when a snapshot variable is set, or
`#[ignore]`d) in a module not yet listed adds its module to that filter. `gpu_test::lock` fails a
test that takes it outside the group; a device test that does not take it gets no such check. The other UI tests run in parallel. `cargo xtask ci` still runs the GPU
library suite in one process to reuse its device. On CI (`CI` set) `cargo xtask ci` runs its build
and test commands with `EFFECTCRAFT_REQUIRE_GPU=1`; a job that sets the variable itself keeps its
value, and jobs that run nextest directly (FreeBSD, the nightly tests) do not get it. A runner that
loses its GPU adapter then fails the GPU tests instead of passing them as skips, and with them the
gate: the `effectcraft-gpu` tests; ui-egui's lib `display_gpu` and `frames` GPU tests (through
`gpu_test::require_gpu`); ui-egui's `it` modules `ui_gpu`, `ui_env_light_gpu`, `ui_web_job_gpu`,
`ui_web_gpu_storage` and `ui_crypto_pick::picks_on_the_gpu_viewer`; and the sam2 GPU tests (`gpu::tests`
and the GPU tests in `tests/it/reference.rs`). A sam2 GPU test still skips under the variable when
SAM 2 refuses the adapter on purpose (a software one such as CI's lavapipe), since SAM 2 runs on the
CPU there; only a missing adapter or device fails it. The OpenGL initialization test ignores the
variable on macOS, which has no OpenGL backend.

The `ci-retry` nextest profile reruns a failed test once and writes
`target/nextest/ci-retry/junit.xml`, where a pass on the rerun shows as flaky. It is for the
pull-request and merge-train gates (`NEXTEST_PROFILE=ci-retry`); main and the nightly keep the
default profile with no retries. Group limits apply within one nextest invocation,
not across separate invocations, and cannot prevent timeouts from other host workloads.

Each crate's integration tests are one test binary, `tests/it/main.rs`, whose modules are the
files in `tests/it/`; `cargo xtask test-binaries` (part of `cargo xtask ci` and `--affected`) fails
on any other test target, such as a `tests/<name>.rs` file. A test that needs a process of its own
re-runs itself in a child process of the `it` binary (see `crates/text/tests/it/system_font_menu.rs`). Run one file with `cargo test -p <crate> --test it <module>::`
or `cargo nextest run -p <crate> -E 'binary(it) and test(/^<module>::/)'`.

A ui-egui integration test that builds the app in an `egui_kittest::Harness` installs the headless runtime before its first frame:
`.with_context_setup(effectcraft_ui_egui::framework::install_headless)` on the harness builder.

## Affected-only CI

Use `cargo xtask ci --affected` to run the gates for the crates a change can affect. Pull request CI
runs it against the PR's base; the `full-ci` label runs everything. SonarCloud (coverage and
duplication) analyses every push to main, and a pull request only when it carries the `sonar` label;
adding the label starts the analysis and later pushes re-run it. Pushes to main run the full
`cargo xtask ci`, which is also the required check before a release and what affected mode falls
back to when a workspace-wide input changed. `--tests` (the tests) and `--lint` (every other check;
clippy still checks the test targets) split the gates in two; both run the audio backend check
first, and both flags combine with `--affected`. CI runs `--lint` on the `lint` leg (affected-only
on pull requests). A pull request that changes no library crate runs `--affected --tests` on one
`gate` leg. One that changes a crate under `crates/` reaches the engine and ui-egui (3,500 tests or
more), so it runs the same affected tests split over four `test <k>/4` legs. A full gate (pushes to
main, the nightly run, a manual `workflow_dispatch` run, a merge-train `integration-*` branch
([`ci-runbook.md`](ci-runbook.md)), the `full-ci` label, or a pull request that changes one of the
workspace-wide inputs below) runs every test on six `test <k>/6` legs: shards 1-5 split the nextest tests by name
hash, shard 6 runs the GPU library suite, the translation report and the doctests. Each leg runs
`--tests --shard K/N` (below), and `gate (<os>)` passes only when every leg did. ci.yml picks the
full gate from `FULL_CI_PATHS` in `xtask/src/affected.rs` plus each workspace member's `Cargo.toml`;
the test `ci_full_gate_paths_match_full_ci_paths` keeps them equal.

```sh
cargo xtask ci --affected                  # base: the merge-base of HEAD with main
cargo xtask ci --affected --base HEAD~3    # any git revision
cargo xtask ci --affected --dry-run        # print the plan only
```

It collects files that differ from the base (committed, staged, unstaged and untracked), preserving
Unicode and whitespace in their names. Each file maps to the workspace package whose directory
holds it and every package whose sources point at it with a `../` literal, such as
`include_bytes!("../../../assets/fonts/Inter-Regular.ttf")` or
`concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/preferences.md")`. Deleted and renamed inputs
still select their readers, including when the input's entire directory no longer exists.

The affected set is those packages plus everything that depends on them (transitively through
normal and build dependencies) and every package that uses one of them as a dev-dependency.
Clippy and tests use the same dev profile as full CI. Both modes use the same test runner:
nextest plus doctests when installed, otherwise cargo test plus doctests. GPU tests run in one
libtest process, and the translation report reruns with visible output when ui-egui is affected.
The audio-backend probe runs before building affected crates.

With nextest, the test build covers the whole workspace, as on main, and only the affected
packages' tests run (a nextest `package()` filter, and a doctest name filter on their directories).
Cargo unifies features over the packages it builds, so a package subset would turn off features other
members' dev-dependencies enable (ui-egui's `test-support`, codec and fixture features), test the
crates without them and rebuild them and everything above them; with main's cached build, unchanged
crates are fresh, so the wider build costs nothing. Clippy checks only the affected packages: the
lint leg's cache keeps no workspace crates, so it checks them either way. `--dry-run` prints the
commands.

`--tests --shard K/N` (or `--shard=K/N`, with or without `--affected`) runs leg K's share of N legs that
together run the same tests, for CI runners that each build from the cache and run a part. Nextest
splits its tests, after the package filter, by name hash (`--partition hash:K/N`). When the GPU library
suite runs (the full gate, or a change that reaches `effectcraft-gpu`), leg N runs it with the
translation report and the doctests, and nextest splits over legs 1 to N-1 instead
(`--partition hash:K/(N-1)`), so leg N runs no nextest tests. Otherwise every leg runs a nextest share
and leg N also runs the rest. With N=1 the only leg runs everything, as an unsharded gate does
(`hash:1/1` is every nextest test). Every leg works the split out from the same plan, so each test runs
on exactly one leg. It needs nextest: without it a shard fails, even for a change that selects no
tests, and so does its dry run, with the same error. `cargo xtask ci --affected --tests --shard 2/4
--dry-run` shows one leg's commands, also when the change runs the full CI.

Formatting, PDF dependency policy, lock-patch and layer checks always run. Assets are checked
when an asset, an `.attribution` sidecar or `ATTRIBUTION.md` changes. The wasm check selects
affected L0–L4 and web crates. Every step runs even when an earlier step fails; the final result
names failed steps and includes timings.

Changes to the root `Cargo.toml`, `Cargo.lock`, `.cargo/`, `xtask/`, `rust-toolchain(.toml)`,
`clippy.toml`, `.config/nextest.toml` or `.github/workflows/ci.yml` can change every crate's build or
test policy, so they run the full CI instead and say why. So does a workspace member's `Cargo.toml`:
Cargo unifies features across the workspace, so a feature or dependency edit there can change how
crates that do not depend on that member build and behave, with no `Cargo.lock` change. Changes no crate reads (most of `docs/`,
`README.md`, the rest of `.github/`, `packaging/`) only get the cheap checks.

Limits: a crate that reads a repo file at run time through a path that is not a `../` literal in its
sources is not detected, and without nextest `cargo test` builds only the affected packages, which can
unify features differently from the whole workspace. Non-UTF-8 Git paths stop the command rather than silently omitting checks.
Run the full `cargo xtask ci` before a release.

Pull request builds reuse the compiled workspace crates from main's latest CI cache entry, so they
rebuild only the crates their changes reach; the `full-ci` label does not skip that cache. The
nightly scheduled run restores nothing and rebuilds everything from source: it is the safety net
for a stale cached crate, so a failure that shows only there may be one.
On the leg that saves that entry, actions/rust-cache sets `CRAFT_CACHE_UNITS`, and the test gate
appends Cargo's JSON messages for every build that leg runs to that file (xtask and the tests; on
a leg that runs them, also the GPU and translation binaries' lookups and the doctests), so
actions/cache-trim saves only the units this build used. On a sharded gate the saving leg is leg
1, which runs only a nextest share: the units only the doctest build adds are its doctests'.

## Test budget

Every test runs on every pull request, so each crate's nextest test count and total test time (the
sum of its tests' times) are budgeted in `.config/test-budget.toml`, measured on a full CI run of
main. After the tests, the Linux CI gate runs `cargo xtask test-budget` on nextest's JUnit report for
the profile the run used (`target/nextest/<profile>/junit.xml`, the profile from `NEXTEST_PROFILE`,
`default` when unset) for the crates the run tested. When that report is missing the check prints a
warning and checks nothing. One of several `--shard` legs skips the check with a notice: its report
holds only its share of each crate's tests, so a rise would pass as under budget (an unsharded or
`1/1` leg still checks). The lint leg checks that the budget file parses:

- the count may not rise; the time may rise by the file's tolerance (60 % plus 10 s), which absorbs
  runner noise (two runs of the same commit differed by half). A crate with no entry has a budget of zero;
- an affected-only pull request run is held to its base's budget file, so raising the numbers in the
  same change does not pass by itself. A full run reads its base's file only when
  `TEST_BUDGET_BASE` names it, and the working tree's file otherwise (today a `full-ci` pull request,
  main and the nightly run);
- `TEST_BUDGET_ACCEPT=true` accepts any rise, and `TEST_BUDGET_RED_PROVEN=<n>` a count rise of exactly
  the n new tests `cargo xtask red-check` proved fail without the fix (a runtime rise still needs
  the former); the check then prints the entries to paste into the file. ci.yml sets the first from
  a maintainer's `test-budget` label, and adding or removing the label re-runs the gate; on a bug
  fix's pull request the gate's own red-check passes its count in-process instead of the second
  (below);
- a decrease passes and prints the entries to lower.
- with `report-only = true` in the file (a provisional baseline) a rise is reported but does not
  fail.

Locally, `cargo xtask test-budget [--profile NAME]` checks the last nextest run (Mac times differ
from CI's), and `cargo xtask test-budget --junit FILE --write [--report-only]` updates the file from a
full run's report (CI's gate leg writes it to `target/nextest/<profile>/junit.xml`). `--write` keeps
the file's comments, its tolerance and the entries of packages the report did not run, and names
those packages, so regenerate from a full run.

## A bug fix's test fails without the fix

`cargo xtask red-check [--base REV] [--dry-run] [--share-target]` (also `--base=REV`) checks that a fix's new or
changed tests catch the bug. On a temporary worktree of the base tree (the merge-base of REV,
default `origin/main`, and `HEAD`) it replaces the test code with the branch's: files under a
`tests/` directory or named `tests.rs`, module files declared only for tests (`#[cfg(test)] mod
x;`) and the modules below them, and in other Rust files every `#[cfg(test)]` item of a module
(test modules and test-only hooks, at the top of the file or inside an inline `mod`, which it goes
back into on the base). A `#[cfg(test)]` field, method or statement inside other code stays with
that code. The rest of the code stays as on the base. It runs only the `#[test]`
functions the branch adds or changes (attributes count, whitespace does not; a test a local macro
generates is named by the first identifier of the call), each test binary on its own and by its
exact path, first on `HEAD` and then on that tree, and prints how each did. `HEAD` and the base
tree build in separate target directories, the base in `<target>/red-check-base`: Cargo names a
workspace crate's build by its path in the workspace, which the worktree shares, so in one directory
the next build of the checkout would take the base tree's as up to date. `--share-target` builds
the base tree in the same one, reusing the dependencies' builds; use it only where nothing builds
there afterwards (a CI job). The checkout
must match `HEAD` (commit or stash first). Test files keep their exact bytes, so binary fixtures
arrive intact. The worktree is removed when the run ends; one an interrupted run left behind is
pruned and replaced by the next run.

- **proven** (exit 0): at least one of them passes on `HEAD` and fails without the fix, a crash of
  its test process included (one that fails on both, a flaky or isolation-sensitive test, counts
  as not run);
- **skipped** (exit 0): the branch changes only tests and docs;
- **not proven** (exit 1): every one that ran passes without the fix, or the branch adds no test;
- **inconclusive** (exit 2): they do not build without the fix (a test calling a function the fix
  adds), or some did not run (a test in a file the base lacks, a test that fails on
  both sides). The compiler errors are printed; a reviewer judges whether the test would catch the
  bug, since a build error is not the behaviour it asserts;
- exit 3: the check itself failed (an unknown argument, a git or cargo error, uncommitted changes,
  tests that do not build on `HEAD`).

`--dry-run` lists the tests it would run without building anything.

In CI, ci.yml sets `RED_CHECK=true` on a pull request labelled `bug` or titled `fix(…)`, `fix:` or
`fix!:`, unless a maintainer added `red-check-exempt` (a fix whose test cannot fail on the base, such
as a race forced N/N). `cargo xtask ci --affected` then runs red-check against its own base after the
tests, with `--share-target`, on the unsharded test leg or on leg 1 of a sharded gate. Only "not
proven" fails the gate; "inconclusive" and a check that could not run pass with a warning
annotation giving the reason. The number of tests it proves goes to the test budget, which accepts
a count rise of exactly that many. Adding or removing either label re-runs the gate; a run with the
`full-ci` label does not run red-check.

## What the tests cover

- **Engine commands** (`crates/engine/src/tests*.rs`): every command family, including undo and
  redo, and that every menu entry resolves to a registered command.
- **Rendering** (`crates/render`): pixel checks on small compositions, for blend modes, masks,
  mattes, time remapping, 3D projection, lighting and shadows. Fast paths (the layer cache, the
  affine compositor, blurs, motion blur accumulation) are checked against their reference
  implementations.
- **Effects** (`crates/effects`): each effect has a determinism test and at least one behaviour
  test (identity at neutral settings, known pixel results, or simulations giving the same frame
  whether you seek straight to it or play up to it). A registry-wide test checks that effects
  which read the clock are declared time-dependent. `crates/effects/tests/it/sim_golden.rs` pins
  exact pixel hashes of the simulation effects the GPU shares plans with (CC Rainfall … Card
  Wipe) at several settings, times, bit depths and resolutions, so any change to their CPU output
  fails. `particle_golden.rs`, `gen_golden.rs` and `timewarp_golden.rs` do the same for the
  particle, plan-drawn and Timewarp effects (see [Golden hashes](#golden-hashes)).
- **Export** (`crates/export/tests`): every format is encoded and decoded back, checking frame
  count, size and pixels. When `ffmpeg`/`ffprobe` are installed they are used as an outside
  check; they are never linked or shipped. Without them (or a codec a check needs) those checks
  skip; `EFFECTCRAFT_FFMPEG_REQUIRED=1` makes them fail instead. The PR gate has no ffmpeg:
  `nightly-tests.yml` runs the export and media tests with it nightly.
- **Media** (`crates/media/tests`): the footage, downmix and open-in-place tests decode movies
  that `ffmpeg` makes on the fly, so they skip the same way without it (or without an H.264
  encoder) and honour `EFFECTCRAFT_FFMPEG_REQUIRED` too.
- **Windows-only** (`crates/engine`): the cfg(windows) output-guard unit tests (overwrite
  protection for drive-letter, UNC and `\\?\` paths naming a source file) compile on no Linux or
  macOS leg; `nightly-tests.yml` runs them nightly on a Windows runner.
- **Automation** (`crates/automation`, `apps/effectcraft-cli/tests`): MCP protocol round trips and
  the command-line tool's JSON output.
- **Interface** (`crates/ui-egui`): headless egui_kittest tests for panels and dialogs.

## Golden hashes

The CPU golden tests in `crates/effects/tests/it` hash each rendered frame's `f32` bits. The bits
follow the platform's libm (`sin`, `cos`, `powf`…), so each platform has its own table in
`crates/effects/tests/it/golden/<test>.<platform>.txt`:

- `linux-x86_64`: glibc on the PR gate's runner image (`ubuntu-24.04`). The table's
  `# glibc <release>` line names the release it was rendered with, and the table applies only
  under that release. On another glibc (a contributor's distribution, or another workflow's
  runner image, such as SonarCloud's coverage run on `ubuntu-latest`) the tests check
  determinism only and print a note. The gate sets `GOLDEN_GLIBC_STRICT=1` (ci.yml), and there
  a different glibc fails instead, so the gate cannot stop checking when its runner image
  moves. The gate runs these tests whenever a change can
  affect `effectcraft-effects` (affected-only, see above) and on every full gate.
- `macos-aarch64`: checked by the macOS legs, which run on main at most every 120 minutes
  (`ci-macos.yml`) and on a pull request only when that workflow changes.

On any other platform the tests only check that every case renders deterministically. A hash
another libm release gives for unchanged code goes in `LIBM_VARIANTS`
(`crates/effects/tests/it/golden.rs`, read by all four tests) instead of the table;
`sim_golden.rs` says how to tell a libm difference from a change in the code.

To re-pin after an intended change, write the new tables and commit them with the change.
`GOLDEN_BLESS=1` (exactly `1`) makes the tests write this platform's tables instead of checking
them; a case that renders one of its variants keeps its pinned hash, and a comment stays above
its case.

- macOS: `GOLDEN_BLESS=1 cargo test -p effectcraft-effects --test it golden` on an Apple-silicon
  Mac.
- Linux: the same command on x86_64 Linux whose glibc is the gate's (Ubuntu 24.04, glibc 2.39,
  for example an `ubuntu:24.04` container on an x86_64 host). It records that glibc in the
  tables. glibc picks some libm implementations by CPU feature, so a table blessed on one
  machine is confirmed by the gate's runners: push, and the PR gate checks it, or run the full
  gate on the branch with `gh workflow run ci.yml --ref <branch>`. A gate failure lists every
  changed case with its new hash (`case: 0xnew (pinned 0xold)`), so a table can also be fixed
  from the gate's log.
- When the gate's runner image moves to a new glibc, re-pin the Linux tables the same way on that
  release.

Review a table diff like code: only the cases the change should affect may move.

## Looking at the interface without a window

```sh
cargo run -p effectcraft-ui-egui --example snapshot -- --out ui.png \
  --step '{"method":"engine.execute","params":{"command":"layer.select","params":{"layers":["#2"]}}}'
```

Each `--step` is a control-channel request; `{"method":"snap","params":{"path":"x.png"}}` writes an
intermediate image.

## Benchmarks

```sh
cargo run --release -p effectcraft-cli -- bench --n 10 --play 30
```

prints per-layer and per-effect timings for one frame, and playback timings with and without the
layer cache.

### Render benchmark (`cargo xtask bench`)

```sh
nice -n 10 cargo xtask bench --bin target/release/effectcraft-cli   # or no --bin: one `--release` build into target/bench
nice -n 10 cargo xtask bench --quick --compare before.jsonl        # 8 frames instead of 60, % change against an earlier run
cargo xtask bench --project F.ecproj --comp "Main"                 # any project's comp
```

measures memory, CPU and wall time of whole `effectcraft-cli` runs, so every optimisation has a
before and after number. It generates four deterministic scenarios into `target/bench/projects`
with engine commands (no committed media): `demo` (the built-in demo comp), `layers` (1080p,
100 solid, text and shape layers with Gaussian Blur, Glow, Levels, Curves, Drop Shadow and
keyframes), `precomps` (static and animated precomps nested three deep, each used several times)
and `footage` (a rendered PNG sequence and H.264 clip on several 1080p layers, plus a 4K still).
Each is opened (`open`), rendered at Full and Half (PNG sequence, deleted afterwards) and as one
frame. `/usr/bin/time -l` on macOS gives peak memory footprint, max RSS, user + sys CPU and
instructions retired; `/usr/bin/time -v` on Linux gives max RSS and CPU; elsewhere wall time only.

It prints a table and appends one JSON line per run to `target/bench/results.jsonl` (git rev,
date, load average, scenario, settings, metrics); `--compare OLD.jsonl` prints the % change against
the latest matching runs there, `--compare OLD --with NEW` compares two files without rendering.
`--repeat N` runs every scenario N times; with N > 1, one `"kind": "summary"` line per key follows
the runs. Its `metrics` are the medians of the successful runs (byte and instruction counts
rounded), `summary` holds `runs`, `failed` and median/p90/min/max per metric (p90 is the nearest
rank, so it equals the max for N < 10), and its other fields (`date`, `load`, ...) are those of the
key's last run; scripts that average runs should skip `kind: summary` lines. One failed run marks
the summary failed. Comparisons use the latest line per key, so a key is a median only if its
summary is the latest line (a later single run, or a batch that aborted before its summaries,
leaves a raw run latest). The table labels each side `median of N` or `1 run` and warns when they
differ; `--fail-over` refuses such keys.
The table notes the 1-minute load average: on a busy machine wall time is noise, so compare
peak memory and instructions retired, and rerun when the load differs a lot.

Results files allow blank lines; corrupt records or invalid comparison fields report the file
and line instead of being discarded. `--fail-over PCT` requires the same run keys on both sides,
successful latest runs, and at least one comparable resource metric per run. Failed latest runs,
missing coverage, empty results and wall-time-only measurements cannot pass the gate. Omit
`--fail-over` for an exploratory partial comparison; failed latest runs remain visible.

## Unexpected desktop exit diagnostics

The desktop starts a separate, lightweight reporter before loading fonts, projects or the GPU.
A normal exit (including a handled startup error) sends a clean marker only after desktop
teardown. macOS finishes at the end of its successful exit hook because its native event loop
terminates without returning to main; other platforms finish after the event loop returns.
A teardown panic leaves reporting armed. An abort or other unexpected process termination
closes the pipe without that marker.
The helper saves a local report under the session log folder's `Crash Reports` directory and
shows a native error dialog. Control-server launches save the report without a modal dialog.
Reports contain version/platform, UTC detection and observer-start times, observed duration,
GUI uptime at the last target-present sample, and at most the last 64 KiB of the matching
session's log. A separate ring retains the last 32 timestamped, fixed-vocabulary backend and
GPU observations even if startup messages have fallen out of the log tail. `WGPU_BACKEND`
values are normalized to known backend names; arbitrary environment text is not copied.
Logging filters and the session file size cap can omit later events from the log tail.
They are never uploaded automatically. Review logs for private project paths before sharing.

On Windows the helper acquires a process handle before acknowledging readiness and retains
it until the GUI exits. It records the real OS exit status in unsigned hexadecimal, with a
small lookup of known status names. These bits are **not a verified exception record**:
software can explicitly set the same code, and an access violation does not identify the
faulting module or prove a driver crash. Other platforms report exit status as unavailable.
A lost pipe while the GUI is still present, or a failed/absent process refresh, is not reported
as confirmed termination.

The helper samples only the target process and system RAM at roughly one-second intervals,
retaining a count, last-attempt time, sampled resident-memory maximum, Windows private-commit
maximum (virtual memory on other platforms), and system available-RAM minimum. This is a
fixed-size summary, not a memory dump. OS query failure can leave stale or zero values, and
sampling misses short spikes. System commit limits/usage and GPU VRAM budgets are not captured.
No threshold is treated as proof of memory exhaustion. Typed wgpu OOM, internal/validation
errors and device-loss notifications are observations; device destruction is distinguished
from unknown loss, and neither establishes why the process later exited.

Run `cargo test -p effectcraft crash_report::tests` for bounded protocol, normal shutdown,
actual subprocess abort, unrelated child handles, concurrent sessions, missing log/helper,
log rotation, bounded retained events, live-GUI pipe loss, and report-write failure coverage.
Windows also tests a real subprocess exit with explicit `0xC0000017` bits, without exhausting
memory or pretending that the exit was an actual OOM exception. The three ignored tests are subprocess entry
points launched by these tests, not manual tests.

These are observations, not memory recovery or a causal diagnosis: a pipe closing does not
prove an out-of-memory failure. System-wide exhaustion, killing the whole process tree,
or an unavailable native dialog service can also prevent the helper from reporting. Existing
auto-save recovery remains responsible for restoring previously saved work.

Native exception records, faulting-module attribution and driver/TDR confirmation require
separately collected OS event evidence or a native dump. They are deliberately not gathered
here: dumps can contain document contents and credentials. Any future dump workflow must be
explicitly opt-in, bounded, local-first and separately reviewed before sharing. This reporter
must remain useful when those sources are unavailable.
