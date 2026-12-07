//! `test-budget`: each package's nextest test count, and its runtime, against `.config/test-budget.toml`.
//!
//! Tests cost CI time on every pull request, so a package's test count is budgeted, measured on
//! main. The count must not rise; a package with no entry has a budget of zero. Only the packages
//! the run selects are checked, so an affected-only run checks the crates it tests.
//!
//! The gate counts with `cargo nextest list` (`ci` builds the command from its own test plan, so
//! the list has the run's package filter and no `--partition`): every test the run's legs run
//! together, so one leg sees whole packages even when nextest splits the run over several. The
//! leg that checks is the unsharded one or shard 1, on Linux CI (`CI` set), where the budget was
//! measured; a sharded leg's JUnit report holds only its share of each package.
//!
//! Runtime (the sum of a package's test times in nextest's JUnit report, `seconds` in the file)
//! is report-only, and only `cargo xtask test-budget --junit FILE` reads it: no one gate leg holds
//! a sharded run's times, and two runs of one commit differed by half, so a failed runtime check
//! would say more about the runner than the change. A runtime past the file's tolerance is printed
//! as a warning.
//!
//! An affected-only run (`ci --affected`) is held to the budget file of its base commit, and so is
//! a full run when `TEST_BUDGET_BASE` names a base, so raising the numbers in the same change does not
//! pass by itself. A full run without a base (main, the nightly run, a merge-train car) reads the
//! working tree's file. `TEST_BUDGET_ACCEPT=true` accepts a rise over the base's numbers; ci.yml
//! sets it from a maintainer's `test-budget` label. `TEST_BUDGET_RED_PROVEN=<n>` accepts a rise of
//! exactly n: the new tests `cargo xtask red-check` proved fail without the fix; on a bug fix's pull
//! request `RED_CHECK=true ci --affected` runs red-check after the tests and passes its count
//! in-process instead. Either way the change's own file must then hold the new counts (the check
//! prints the entries to paste), or main's next run, and every pull request that tests the package
//! after it, would fail on a rise it did not make. Decreases pass, with a hint to lower the budget.
//!
//! `cargo xtask test-budget --list [--base REV] [--write]` counts the whole workspace locally (builds
//! every test binary); `--junit FILE` reads a nextest JUnit report instead (`target/nextest/<profile>/junit.xml`
//! by default, the profile from `--profile`, `NEXTEST_PROFILE` or `default`), which also gives the
//! runtimes. `--write` writes the file from either.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The budget file, relative to the workspace root.
pub const FILE: &str = ".config/test-budget.toml";

/// The commit whose budget file a pull request is held to; unset, the working tree's.
static BASE: OnceLock<String> = OnceLock::new();

/// Hold this run to `sha`'s budget file (`ci --affected` sets its base).
pub fn set_base(sha: &str) {
    let _ = BASE.set(sha.to_string());
}

/// The new tests the gate's own red-check proved fail without the fix (`RED_CHECK=true ci --affected`);
/// it takes the place of `TEST_BUDGET_RED_PROVEN`.
static RED_PROVEN: OnceLock<u64> = OnceLock::new();

/// Accept a count rise of exactly `n` new tests, which red-check proved fail without the fix.
pub fn set_red_proven(n: u64) {
    let _ = RED_PROVEN.set(n);
}

/// One package's measured or budgeted numbers.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Usage {
    pub tests: u64,
    pub seconds: f64,
}

/// How far the runtime may rise above its budget: `percent` of it plus `seconds`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tolerance {
    pub percent: f64,
    pub seconds: f64,
}

impl Tolerance {
    fn limit(self, budget: f64) -> f64 {
        budget * (1.0 + self.percent / 100.0) + self.seconds
    }
}

#[derive(Debug, PartialEq)]
pub struct Budget {
    /// `report-only = true`: a provisional baseline; the check reports a rise but passes.
    pub report_only: bool,
    pub tolerance: Tolerance,
    pub packages: BTreeMap<String, Usage>,
}

/// Parse the budget file: an optional `report-only`, `[tolerance]` (`runtime-percent`, `runtime-seconds`) and one
/// `[packages.<name>]` table per package with `tests` and `seconds`.
pub fn parse_budget(text: &str) -> Result<Budget, String> {
    let table: toml::Table = text.parse().map_err(|e| format!("{FILE}: {e}"))?;
    let num = |t: &toml::Table, key: &str, what: &str| -> Result<f64, String> {
        let n = match t.get(key) {
            Some(toml::Value::Integer(i)) => *i as f64,
            Some(toml::Value::Float(f)) => *f,
            _ => return Err(format!("{FILE}: {what} needs a number `{key}`")),
        };
        // nan or inf would turn the runtime check off without a word; a negative budget means nothing.
        if n.is_finite() && n >= 0.0 { Ok(n) } else { Err(format!("{FILE}: {what} `{key}` is {n}, not a finite number of at least 0")) }
    };
    let tol = table.get("tolerance").and_then(toml::Value::as_table).ok_or_else(|| format!("{FILE}: no [tolerance] table"))?;
    let tolerance = Tolerance { percent: num(tol, "runtime-percent", "[tolerance]")?, seconds: num(tol, "runtime-seconds", "[tolerance]")? };
    let mut packages = BTreeMap::new();
    if let Some(pkgs) = table.get("packages").and_then(toml::Value::as_table) {
        for (name, v) in pkgs {
            let t = v.as_table().ok_or_else(|| format!("{FILE}: packages.{name} is not a table"))?;
            let what = format!("[packages.{name}]");
            let tests = t.get("tests").and_then(toml::Value::as_integer).and_then(|i| u64::try_from(i).ok());
            let tests = tests.ok_or_else(|| format!("{FILE}: {what} needs a whole number `tests`"))?;
            packages.insert(name.clone(), Usage { tests, seconds: num(t, "seconds", &what)? });
        }
    }
    let report_only = match table.get("report-only") {
        None => false,
        Some(v) => v.as_bool().ok_or_else(|| format!("{FILE}: `report-only` is true or false"))?,
    };
    Ok(Budget { report_only, tolerance, packages })
}

/// Each package's test count and summed test time from a nextest JUnit report. A test suite is
/// one test binary, named by its binary id (`<package>` or `<package>::<binary>`).
pub fn parse_junit(xml: &str) -> Result<BTreeMap<String, Usage>, String> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| format!("JUnit report: {e}"))?;
    let mut out: BTreeMap<String, Usage> = BTreeMap::new();
    for suite in doc.descendants().filter(|n| n.has_tag_name("testsuite")) {
        let name = suite.attribute("name").ok_or("JUnit report: a testsuite has no name")?;
        let package = name.split("::").next().unwrap_or(name).to_string();
        let usage = out.entry(package).or_default();
        for case in suite.children().filter(|n| n.has_tag_name("testcase")) {
            if case.children().any(|c| c.has_tag_name("skipped")) {
                continue;
            }
            usage.tests += 1;
            let time = case.attribute("time").and_then(|t| t.trim().parse::<f64>().ok()).filter(|t| t.is_finite() && *t >= 0.0);
            let test = case.attribute("name").unwrap_or("?");
            usage.seconds += time.ok_or_else(|| format!("JUnit report: {name} {test} has no valid `time`"))?;
        }
    }
    Ok(out)
}

/// Each package's count of the tests a nextest run would run, from `cargo nextest list
/// --message-format json`: the test cases whose `filter-match` status is `matches` (so not the
/// `#[ignore]`d ones, the ones another package's filter leaves out, or the default filter's), summed
/// over the package's binaries. A package with no such test has no entry, as it has no test suite in
/// a JUnit report.
pub fn parse_list(json: &str) -> Result<BTreeMap<String, u64>, String> {
    let doc: serde_json::Value = serde_json::from_str(json).map_err(|e| format!("nextest list: {e}"))?;
    let suites = doc["rust-suites"].as_object().ok_or("nextest list: no `rust-suites` object")?;
    let mut out: BTreeMap<String, u64> = BTreeMap::new();
    for (id, suite) in suites {
        let package = suite["package-name"].as_str().ok_or_else(|| format!("nextest list: {id} has no `package-name`"))?;
        // A binary nextest did not list (`status: skipped`, no filter could match it) has no cases.
        let Some(cases) = suite["testcases"].as_object() else { continue };
        let n = cases.values().filter(|c| c["filter-match"]["status"] == "matches").count() as u64;
        if n > 0 {
            *out.entry(package.to_string()).or_default() += n;
        }
    }
    Ok(out)
}

/// The gate's numbers: each package's listed count, with the runtime its budget already has (the
/// gate measures no runtime), so only the count is compared.
pub fn counted(counts: &BTreeMap<String, u64>, budget: &Budget) -> BTreeMap<String, Usage> {
    counts.iter().map(|(p, &tests)| (p.clone(), Usage { tests, seconds: budget.packages.get(p).map_or(0.0, |u| u.seconds) })).collect()
}

/// What the check found for one package.
#[derive(Debug, PartialEq)]
pub enum Finding {
    /// Above the budget: more tests, or a runtime past the tolerance (`slower`).
    Over { package: String, measured: Usage, budget: Usage, slower: bool },
    /// Well below the budget: fewer tests, or a runtime below it by more than the tolerance.
    Under { package: String, measured: Usage, budget: Usage },
}

/// Compare each measured package with its budget (zero when it has none).
pub fn compare(measured: &BTreeMap<String, Usage>, budget: &Budget) -> Vec<Finding> {
    let mut out = vec![];
    for (package, &m) in measured {
        let b = budget.packages.get(package).copied().unwrap_or_default();
        let slower = m.seconds > budget.tolerance.limit(b.seconds);
        let under = m.tests < b.tests || budget.tolerance.limit(m.seconds) < b.seconds;
        let (package, measured, budget) = (package.clone(), m, b);
        if m.tests > b.tests || slower {
            out.push(Finding::Over { package, measured, budget, slower });
        } else if under {
            out.push(Finding::Under { package, measured, budget });
        }
    }
    out
}

/// The budget entries for `measured`, ready to paste into the file.
pub fn entries<'a>(measured: impl IntoIterator<Item = (&'a String, &'a Usage)>) -> String {
    measured
        .into_iter()
        .map(|(name, u)| format!("[packages.{name}]\ntests = {}\nseconds = {:.1}\n", u.tests, round_up(u.seconds)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Round up to a tenth, so a budget written from a run holds that run.
fn round_up(s: f64) -> f64 {
    // 4.4 * 10.0 can land a hair above 44; that noise must not round a written budget up again.
    ((s * 10.0) - 1e-6).ceil() / 10.0
}

fn describe(m: Usage, b: Usage) -> String {
    format!("{} tests in {:.1} s (budget {} tests, {:.1} s)", m.tests, m.seconds, b.tests, b.seconds)
}

/// What lets a rise pass without changing the budget at its base.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Acceptance {
    /// A maintainer's `test-budget` label (`TEST_BUDGET_ACCEPT=true`): any rise.
    pub label: bool,
    /// New tests `cargo xtask red-check` proved fail without the fix (`TEST_BUDGET_RED_PROVEN`): a
    /// count rise of exactly this many, with no runtime rise.
    pub red_proven: u64,
    /// The budget is provisional (`report-only = true`): report a rise, never fail.
    pub report_only: bool,
}

impl Acceptance {
    fn from_env() -> Acceptance {
        let red = std::env::var("TEST_BUDGET_RED_PROVEN").ok();
        let red_proven = RED_PROVEN.get().copied().unwrap_or_else(|| {
            red_proven(red.as_deref()).unwrap_or_else(|bad| {
                warn(&format!("TEST_BUDGET_RED_PROVEN={bad:?} is not a whole number, so no rise counts as red-check proven"));
                0
            })
        });
        Acceptance { label: std::env::var("TEST_BUDGET_ACCEPT").is_ok_and(|v| matches!(v.trim(), "true" | "1")), red_proven, report_only: false }
    }
}

/// `TEST_BUDGET_RED_PROVEN`: unset or empty is 0; anything but a whole number is Err with the value.
fn red_proven(v: Option<&str>) -> Result<u64, String> {
    match v.map(str::trim) {
        None | Some("") => Ok(0),
        Some(v) => v.parse().map_err(|_| v.to_string()),
    }
}

/// A warning people see: an annotation on GitHub Actions, a `warning:` line elsewhere.
fn warn(msg: &str) {
    if std::env::var_os("GITHUB_ACTIONS").is_some() {
        println!("::warning::test budget: {msg}");
    } else {
        eprintln!("warning: test budget: {msg}");
    }
}

/// The entry a package under its budget may drop to: lower only, since a count can fall while the
/// time rises within the tolerance.
fn lowered(measured: Usage, budget: Usage) -> Usage {
    Usage { tests: measured.tests.min(budget.tests), seconds: measured.seconds.min(budget.seconds) }
}

/// Report the findings; Err when a package has more tests than its budget and the rise was not
/// accepted. A runtime past the tolerance is a warning only (the module doc says why).
pub fn report(checked: usize, findings: &[Finding], budget_from: &str, accept: Acceptance) -> Result<(), String> {
    let mut over = BTreeMap::new();
    let mut under = BTreeMap::new();
    let mut added = 0;
    for f in findings {
        match f {
            Finding::Over { package, measured, budget, .. } if measured.tests > budget.tests => {
                println!("test budget: {package} is over its budget: {}", describe(*measured, *budget));
                over.insert(package, measured);
                added += measured.tests - budget.tests;
            }
            Finding::Over { package, measured, budget, .. } => {
                warn(&format!("{package} ran slower than its budget allows: {} (runtime is report-only)", describe(*measured, *budget)));
            }
            Finding::Under { package, measured, budget } => {
                println!("test budget: {package} is under its budget: {}", describe(*measured, *budget));
                under.insert(package.clone(), lowered(*measured, *budget));
            }
        }
    }
    if !under.is_empty() {
        println!("test budget: lower these entries in {FILE} so the budget keeps up:\n\n{}", entries(&under));
    }
    println!("test budget: {} of {checked} package(s) within the budget from {budget_from}", checked - over.len());
    if over.is_empty() {
        return Ok(());
    }
    let packages = over.len();
    let numbers = entries(over);
    if accept.label {
        println!("test budget: the rise is accepted (`test-budget` label); paste these entries into {FILE} in this change:\n\n{numbers}");
        return Ok(());
    }
    if added == accept.red_proven {
        println!(
            "test budget: the {added} new test(s) are the regression tests red-check proved fail without the fix; \
             paste these entries into {FILE} in this change:\n\n{numbers}"
        );
        return Ok(());
    }
    let red = match accept.red_proven {
        0 => String::new(),
        n => format!(" red-check proved {n} new test(s) fail without the fix, but the count rose by {added}."),
    };
    let message = format!(
        "test budget: {packages} package(s) have {added} more test(s) than the budget from {budget_from} allows.{red} \
         Every test runs on every pull request, so fold the new tests into existing ones or make them cheaper, or say in \
         the PR description why they earn their place (AGENTS.md, Tests) and ask a maintainer to add the `test-budget` \
         label, which re-runs the gate and accepts the rise (TEST_BUDGET_ACCEPT=true; a bug fix's regression tests that \
         red-check proves fail without the fix pass without it). Either way paste these entries into {FILE} in this \
         change:\n\n{numbers}"
    );
    if accept.report_only {
        println!("{message}\ntest budget: {FILE} is a provisional baseline (`report-only = true`), so this does not fail");
        return Ok(());
    }
    Err(message)
}

/// After the base's budget passed, a change held to its base must also carry the counts in its own
/// file (`tree`): a rise it was allowed to make has to reach main's file with it, or main's next
/// run, and every pull request that tests the package after it, fails on a rise it did not make.
pub fn tree_holds(measured: &BTreeMap<String, Usage>, tree: &Budget, tree_from: &str) -> Result<(), String> {
    let short: BTreeMap<&String, Usage> = measured
        .iter()
        .filter_map(|(p, m)| {
            let b = tree.packages.get(p).copied().unwrap_or_default();
            (m.tests > b.tests).then_some((p, Usage { tests: m.tests, seconds: m.seconds.max(b.seconds) }))
        })
        .collect();
    if short.is_empty() || tree.report_only {
        return Ok(());
    }
    Err(format!(
        "test budget: {tree_from} in this change holds fewer tests than this run counted for {} package(s); paste these \
         entries into it, so main's budget keeps up with the tests this change adds:\n\n{}",
        short.len(),
        entries(short.iter().map(|(p, u)| (*p, u)))
    ))
}

/// The nextest profile whose report to read: `--profile`, else `NEXTEST_PROFILE` (which nextest
/// itself reads, and CI sets to `ci-retry` on pull requests), else `default`.
fn profile(arg: Option<&str>, env: Option<&str>) -> Result<String, String> {
    let name = [arg, env].into_iter().flatten().map(str::trim).find(|p| !p.is_empty()).unwrap_or("default");
    if name.contains(['/', '\\']) || name.starts_with('.') {
        return Err(format!("nextest profile {name:?} is not a profile name"));
    }
    Ok(name.to_string())
}

/// The JUnit report of nextest profile `profile` (`.config/nextest.toml`). nextest's store is
/// `target/nextest` under the workspace root even when Cargo's target directory is elsewhere.
fn junit_path(root: &Path, profile: &str) -> PathBuf {
    root.join("target/nextest").join(profile).join("junit.xml")
}

fn git(root: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    std::process::Command::new("git").arg("-C").arg(root).args(args).output().map_err(|e| format!("git: {e}"))
}

/// The budget file text from `base`, or the working tree's; None when there is none. A base that
/// does not resolve, or a `git show` that fails for any other reason than the file being absent at
/// that commit, is an error, not "no budget".
fn budget_text(root: &Path, base: Option<&str>) -> Result<Option<(String, String)>, String> {
    match base {
        Some(sha) => {
            let short = sha.get(..9).unwrap_or(sha);
            if !git(root, &["rev-parse", "--verify", "--quiet", &format!("{sha}^{{commit}}")])?.status.success() {
                return Err(format!("test budget: base {sha} is not a commit in {}", root.display()));
            }
            let path = format!("{sha}:{FILE}");
            if !git(root, &["cat-file", "-e", &path])?.status.success() {
                return Ok(None);
            }
            let out = git(root, &["show", &path])?;
            if !out.status.success() {
                return Err(format!("test budget: git show {path}: {}", String::from_utf8_lossy(&out.stderr).trim()));
            }
            Ok(Some((String::from_utf8_lossy(&out.stdout).into_owned(), format!("{FILE} at {short}"))))
        }
        None => match std::fs::read_to_string(root.join(FILE)) {
            Ok(text) => Ok(Some((text, FILE.to_string()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{FILE}: {e}")),
        },
    }
}

/// Where the report comes from: a file the user named must exist; the profile's default path may
/// be missing (a run that selected no tests writes none), which is a warning, not a pass in silence.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Source<'a> {
    Named,
    Profile(&'a str),
}

/// Each package's numbers from the JUnit report at `junit`; None when the profile's default report
/// is missing (with a warning).
fn read_report(junit: &Path, source: Source) -> Result<Option<BTreeMap<String, Usage>>, String> {
    match std::fs::read_to_string(junit) {
        Ok(xml) => parse_junit(&xml).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => match source {
            Source::Profile(profile) => {
                warn(&format!(
                    "no JUnit report at {} (nextest profile `{profile}`), so the budget is not checked; \
                     the profile needs a `[profile.{profile}.junit]` table, or the run selected no tests",
                    junit.display()
                ));
                Ok(None)
            }
            Source::Named => Err(format!("test budget: no JUnit report at {}", junit.display())),
        },
        Err(e) => Err(format!("test budget: {}: {e}", junit.display())),
    }
}

/// Run `cargo nextest list --message-format json` (`list`) and count each package's tests.
fn list_counts(list: &mut std::process::Command) -> Result<BTreeMap<String, u64>, String> {
    eprintln!("$ {list:?}");
    let out = list.stderr(std::process::Stdio::inherit()).output().map_err(|e| format!("test budget: cargo nextest list: {e}"))?;
    if !out.status.success() {
        return Err(format!("test budget: `cargo nextest list` exited with {}, so the budget is not checked", out.status));
    }
    let counts = parse_list(&String::from_utf8_lossy(&out.stdout))?;
    println!("test budget: `cargo nextest list` counts {} test(s) in {} package(s)", counts.values().sum::<u64>(), counts.len());
    Ok(counts)
}

/// Check the numbers `measure` gives (None: nothing to check) against the budget file at `base`, or
/// the working tree's; held to a base, the working tree's file must then hold them too (`tree_holds`).
/// `accept` is the label and red-check's count (`Acceptance::from_env`); the file sets `report_only`.
fn check(
    root: &Path,
    base: Option<&str>,
    accept: Acceptance,
    measure: impl FnOnce(&Budget) -> Result<Option<BTreeMap<String, Usage>>, String>,
) -> Result<(), String> {
    let Some((text, from)) = budget_text(root, base)? else {
        println!("test budget: no {FILE}{}, nothing to check", base.map(|b| format!(" at {}", b.get(..9).unwrap_or(b))).unwrap_or_default());
        return Ok(());
    };
    let budget = parse_budget(&text)?;
    let Some(measured) = measure(&budget)? else { return Ok(()) };
    report(measured.len(), &compare(&measured, &budget), &from, Acceptance { report_only: budget.report_only, ..accept })?;
    if base.is_some()
        && let Some((text, from)) = budget_text(root, None)?
    {
        tree_holds(&measured, &parse_budget(&text)?, &from)?;
    }
    Ok(())
}

/// The base a gate run is held to: `ci --affected`'s, else `TEST_BUDGET_BASE`; None reads the
/// working tree's file (a full run that names no base).
fn gate_base(affected: Option<&str>, env: Option<&str>) -> Option<String> {
    affected.or(env.map(str::trim).filter(|b| !b.is_empty())).map(str::to_string)
}

/// The gate's check on the leg that counts (`ci` passes its plan's `cargo nextest list`): Linux CI
/// only, where the budget was measured (some tests are `cfg`'d per platform).
pub fn gate_check(mut list: std::process::Command) -> Result<(), String> {
    if !cfg!(target_os = "linux") || std::env::var_os("CI").is_none() {
        return Ok(());
    }
    let root = crate::root();
    let base = gate_base(BASE.get().map(String::as_str), std::env::var("TEST_BUDGET_BASE").ok().as_deref());
    check(&root, base.as_deref(), Acceptance::from_env(), |budget| Ok(Some(counted(&list_counts(&mut list)?, budget))))
}

/// The lint gate's check that the working tree's budget file parses: the test gate reads the base's
/// file, so a broken edit would otherwise merge green and fail every run after it.
pub fn check_file(root: &Path) -> Result<(), String> {
    match budget_text(root, None)? {
        Some((text, _)) => parse_budget(&text).map(|_| ()),
        None => Ok(()),
    }
}

/// The budget file for `measured`. With an existing file (`old`), its tolerance and the comment
/// lines before its first table are kept, and so are the entries of packages the report did not run
/// (`kept` names them), so a partial report cannot drop them.
pub fn budget_file(measured: &BTreeMap<String, Usage>, report_only: bool, old: Option<(&str, &Budget)>) -> (String, Vec<String>) {
    const HEADER: &str = "# Each package's nextest test count, measured on main and checked by `cargo xtask test-budget`\n\
         # (xtask/src/test_budget.rs), and its total test time in seconds (the sum over its tests; report-only).\n\
         # The count may not rise. Regenerate with `cargo xtask test-budget --list --write` (counts) or\n\
         # `--junit FILE --write` (counts and times). With `report-only = true` a rise is reported, not failed.\n";
    let header = match old {
        Some((text, _)) => {
            let lines: Vec<&str> =
                text.lines().take_while(|l| !l.trim_start().starts_with('[')).filter(|l| !l.trim_start().starts_with("report-only")).collect();
            let mut h = lines.join("\n").trim_end().to_string();
            h.push('\n');
            h
        }
        None => HEADER.to_string(),
    };
    let tolerance = old.map_or(Tolerance { percent: 60.0, seconds: 10.0 }, |(_, b)| b.tolerance);
    let mut all = measured.clone();
    let mut kept = vec![];
    if let Some((_, b)) = old {
        for (name, u) in &b.packages {
            if !all.contains_key(name) {
                all.insert(name.clone(), *u);
                kept.push(name.clone());
            }
        }
    }
    let text = format!(
        "{header}\nreport-only = {report_only}\n\n[tolerance]\nruntime-percent = {}\nruntime-seconds = {}\n\n{}",
        tolerance.percent,
        tolerance.seconds,
        entries(&all)
    );
    (text, kept)
}

/// A budget with no entries and the default tolerance, for a first `--write`.
fn empty_budget() -> Budget {
    Budget { report_only: false, tolerance: Tolerance { percent: 60.0, seconds: 10.0 }, packages: BTreeMap::new() }
}

/// `cargo xtask test-budget [--list | --junit FILE] [--profile NAME] [--base REV] [--write [--report-only]]`:
/// check the numbers, or with `--write` update the budget file with them. `--list` counts the whole
/// workspace's tests as the full gate runs them; a count from it keeps each entry's `seconds`.
pub fn run(root: &Path, args: &[String]) -> Result<(), String> {
    let value = |flag: &str| args.iter().position(|a| a == flag).map(|i| args.get(i + 1).cloned().ok_or(format!("{flag} needs a value"))).transpose();
    let by_list = args.iter().any(|a| a == "--list");
    let named = value("--junit")?;
    if by_list && named.is_some() {
        return Err("test-budget: pass --list or --junit, not both".into());
    }
    let profile = profile(value("--profile")?.as_deref(), std::env::var("NEXTEST_PROFILE").ok().as_deref())?;
    let (junit, source) = match named {
        Some(p) => (PathBuf::from(p), Source::Named),
        None => (junit_path(root, &profile), Source::Profile(&profile)),
    };
    let measure = |budget: &Budget| -> Result<Option<BTreeMap<String, Usage>>, String> {
        if by_list {
            let plan = crate::tests_plan(None);
            if !plan.nextest {
                return Err("test-budget --list needs cargo-nextest (cargo install cargo-nextest --locked)".into());
            }
            Ok(Some(counted(&list_counts(&mut plan.list_command())?, budget)))
        } else {
            read_report(&junit, source)
        }
    };
    if args.iter().any(|a| a == "--write") {
        let old_text = budget_text(root, None)?.map(|(t, _)| t);
        let old = old_text.as_deref().map(|t| parse_budget(t).map(|b| (t, b))).transpose()?;
        let Some(measured) = measure(old.as_ref().map_or(&empty_budget(), |(_, b)| b))? else { return Ok(()) };
        let (text, kept) = budget_file(&measured, args.iter().any(|a| a == "--report-only"), old.as_ref().map(|(t, b)| (*t, b)));
        std::fs::write(root.join(FILE), text).map_err(|e| format!("{FILE}: {e}"))?;
        let from = if by_list { "`cargo nextest list`".to_string() } else { junit.display().to_string() };
        println!("test budget: wrote {} package(s) from {from} to {FILE}", measured.len());
        if !kept.is_empty() {
            warn(&format!(
                "the numbers have no tests of {} package(s), so their entries were kept: {}. Regenerate from a full run.",
                kept.len(),
                kept.join(", ")
            ));
        }
        if old.is_some() {
            println!("test budget: the file's comments and tolerance were kept; check that the comments still hold");
        }
        return Ok(());
    }
    check(root, value("--base")?.as_deref(), Acceptance::from_env(), measure)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUDGET: &str = r#"
[tolerance]
runtime-percent = 25
runtime-seconds = 10

[packages.effectcraft-engine]
tests = 3
seconds = 40.0

[packages.effectcraft-time]
tests = 2
seconds = 1
"#;

    // The shape nextest writes: one testsuite per binary id, failures and flaky reruns as children.
    const JUNIT: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<testsuites name="nextest-run" tests="5" failures="1" errors="0" uuid="x" timestamp="2026-12-07T00:00:00Z" time="9.0">
    <testsuite name="effectcraft-engine" tests="2" disabled="0" errors="0" failures="1">
        <testcase name="a::one" classname="effectcraft-engine" timestamp="t" time="10.5"/>
        <testcase name="a::two" classname="effectcraft-engine" timestamp="t" time="20.0"><failure type="test failure">boom</failure></testcase>
    </testsuite>
    <testsuite name="effectcraft-engine::it" tests="1" disabled="0" errors="0" failures="0">
        <testcase name="b::three" classname="effectcraft-engine::it" timestamp="t" time="5.25"><flakyFailure type="test failure"/></testcase>
    </testsuite>
    <testsuite name="effectcraft-time" tests="2" disabled="0" errors="0" failures="0">
        <testcase name="c" classname="effectcraft-time" timestamp="t" time="0.5"/>
        <testcase name="d" classname="effectcraft-time" timestamp="t" time="0.1"><skipped/></testcase>
    </testsuite>
</testsuites>
"#;

    fn usage(tests: u64, seconds: f64) -> Usage {
        Usage { tests, seconds }
    }

    fn measured(v: &[(&str, u64, f64)]) -> BTreeMap<String, Usage> {
        v.iter().map(|(n, t, s)| (n.to_string(), usage(*t, *s))).collect()
    }

    #[test]
    fn junit_sums_each_package_across_its_binaries_and_leaves_out_skipped_tests() {
        let m = parse_junit(JUNIT).unwrap();
        assert_eq!(m.len(), 2);
        assert_eq!(m["effectcraft-engine"].tests, 3);
        assert!((m["effectcraft-engine"].seconds - 35.75).abs() < 1e-9);
        assert_eq!(m["effectcraft-time"].tests, 1);
    }

    #[test]
    fn one_more_test_is_over_but_runtime_noise_within_the_tolerance_is_not() {
        let b = parse_budget(BUDGET).unwrap();
        // 40 s budget: the limit is 40 * 1.25 + 10 = 60 s.
        assert!(compare(&measured(&[("effectcraft-engine", 3, 59.0)]), &b).is_empty());
        assert!(matches!(compare(&measured(&[("effectcraft-engine", 3, 61.0)]), &b)[..], [Finding::Over { .. }]));
        assert!(matches!(compare(&measured(&[("effectcraft-engine", 4, 30.0)]), &b)[..], [Finding::Over { .. }]));
    }

    #[test]
    fn a_package_without_an_entry_is_over() {
        let b = parse_budget(BUDGET).unwrap();
        assert!(matches!(compare(&measured(&[("effectcraft-new", 1, 0.1)]), &b)[..], [Finding::Over { .. }]));
    }

    #[test]
    fn fewer_tests_or_a_much_faster_run_passes_with_a_hint() {
        let b = parse_budget(BUDGET).unwrap();
        for m in [measured(&[("effectcraft-engine", 2, 40.0)]), measured(&[("effectcraft-engine", 3, 20.0)])] {
            let f = compare(&m, &b);
            assert!(matches!(f[..], [Finding::Under { .. }]));
            assert!(report(1, &f, "test", Acceptance::default()).is_ok());
        }
    }

    #[test]
    fn a_rise_fails_with_the_label_and_new_numbers_and_passes_when_accepted() {
        let b = parse_budget(BUDGET).unwrap();
        let f = compare(&measured(&[("effectcraft-engine", 5, 41.23)]), &b);
        let e = report(1, &f, "test", Acceptance::default()).unwrap_err();
        assert!(e.contains("`test-budget` label"), "{e}");
        assert!(e.contains("[packages.effectcraft-engine]\ntests = 5\nseconds = 41.3"), "{e}");
        assert!(report(1, &f, "test", Acceptance { label: true, ..Acceptance::default() }).is_ok());
    }

    #[test]
    fn a_count_rise_red_check_proved_passes_without_the_label() {
        let b = parse_budget(BUDGET).unwrap();
        let red = |n| Acceptance { red_proven: n, ..Acceptance::default() };
        let two_more = compare(&measured(&[("effectcraft-engine", 4, 40.0), ("effectcraft-time", 3, 1.0)]), &b);
        assert!(report(2, &two_more, "test", red(2)).is_ok());
        assert!(report(2, &two_more, "test", red(1)).is_err());
        assert!(report(2, &two_more, "test", red(3)).is_err());
    }

    #[test]
    fn a_slower_run_is_reported_but_only_a_count_rise_fails() {
        let b = parse_budget(BUDGET).unwrap();
        let slower = compare(&measured(&[("effectcraft-engine", 3, 90.0)]), &b);
        assert!(matches!(slower[..], [Finding::Over { slower: true, .. }]));
        assert!(report(1, &slower, "test", Acceptance::default()).is_ok());
        let both = compare(&measured(&[("effectcraft-engine", 4, 90.0)]), &b);
        assert!(report(1, &both, "test", Acceptance::default()).is_err());
        assert!(report(1, &both, "test", Acceptance { red_proven: 1, ..Acceptance::default() }).is_ok());
    }

    // The shape `cargo nextest list --message-format json` writes (nextest 0.9.15x), cut down: two
    // binaries of one package, an ignored test, a test another filter leaves out, and a binary
    // nextest skipped because no filter could match it.
    const LIST: &str = r#"{"rust-build-meta": {}, "test-count": 7, "rust-suites": {
        "effectcraft-engine": {"package-name": "effectcraft-engine", "binary-id": "effectcraft-engine", "kind": "lib", "status": "listed",
            "testcases": {"a": {"kind": "test", "ignored": false, "filter-match": {"status": "matches"}},
                          "b": {"kind": "test", "ignored": true, "filter-match": {"status": "mismatch", "reason": "ignored"}}}},
        "effectcraft-engine::it": {"package-name": "effectcraft-engine", "binary-id": "effectcraft-engine::it", "kind": "test", "status": "listed",
            "testcases": {"c": {"kind": "test", "ignored": false, "filter-match": {"status": "matches"}},
                          "d": {"kind": "test", "ignored": false, "filter-match": {"status": "matches"}}}},
        "effectcraft-time": {"package-name": "effectcraft-time", "binary-id": "effectcraft-time", "kind": "lib", "status": "listed",
            "testcases": {"e": {"kind": "test", "ignored": false, "filter-match": {"status": "mismatch", "reason": "expression"}}}},
        "effectcraft-gpu": {"package-name": "effectcraft-gpu", "binary-id": "effectcraft-gpu", "kind": "lib", "status": "skipped"}
    }}"#;

    #[test]
    fn the_list_counts_each_package_s_matching_tests_across_its_binaries() {
        let counts = parse_list(LIST).unwrap();
        assert_eq!(counts.into_iter().collect::<Vec<_>>(), [("effectcraft-engine".to_string(), 3)]);
        assert!(parse_list("{}").is_err());
        assert!(parse_list(r#"{"rust-suites": {"x": {"testcases": {}}}}"#).is_err());
    }

    #[test]
    fn a_listed_count_is_checked_against_the_count_and_never_the_runtime() {
        let b = parse_budget(BUDGET).unwrap();
        let counts: BTreeMap<String, u64> = [("effectcraft-engine".to_string(), 3), ("effectcraft-new".to_string(), 1)].into();
        let m = counted(&counts, &b);
        assert_eq!(m["effectcraft-engine"], usage(3, 40.0));
        let f = compare(&m, &b);
        // engine is at its budget; the package with no entry is over by its one test, and nothing is slower
        assert!(matches!(&f[..], [Finding::Over { package, slower: false, .. }] if package == "effectcraft-new"), "{f:?}");
    }

    #[test]
    fn an_accepted_rise_must_also_be_in_the_change_s_own_file() {
        let base = parse_budget(BUDGET).unwrap();
        let m = measured(&[("effectcraft-engine", 4, 40.0)]);
        let e = tree_holds(&m, &base, "tree").unwrap_err();
        assert!(e.contains("[packages.effectcraft-engine]\ntests = 4\nseconds = 40.0"), "{e}");
        let pasted = parse_budget(&BUDGET.replace("tests = 3", "tests = 4")).unwrap();
        assert!(tree_holds(&m, &pasted, "tree").is_ok());
        let provisional = parse_budget(&format!("report-only = true\n{BUDGET}")).unwrap();
        assert!(tree_holds(&m, &provisional, "tree").is_ok());
    }

    #[test]
    fn a_provisional_baseline_reports_a_rise_without_failing() {
        let m = measured(&[("effectcraft-engine", 9, 40.0)]);
        let b = parse_budget(&format!("report-only = true\n{BUDGET}")).unwrap();
        let f = compare(&m, &b);
        assert!(matches!(f[..], [Finding::Over { .. }]));
        assert!(report(1, &f, "test", Acceptance { report_only: b.report_only, ..Acceptance::default() }).is_ok());
    }

    #[test]
    fn written_entries_parse_back_and_hold_the_run_they_came_from() {
        let m = parse_junit(JUNIT).unwrap();
        let b = parse_budget(&budget_file(&m, false, None).0).unwrap();
        assert_eq!(b.packages.len(), 2);
        assert!(compare(&m, &b).iter().all(|f| !matches!(f, Finding::Over { .. })));
    }

    #[test]
    fn a_budget_without_tolerance_or_with_a_fractional_count_is_rejected() {
        assert!(parse_budget("[packages.a]\ntests = 1\nseconds = 1\n").is_err());
        assert!(parse_budget("[tolerance]\nruntime-percent = 60\nruntime-seconds = 10\n[packages.a]\ntests = 1.5\nseconds = 1\n").is_err());
    }

    #[test]
    fn the_report_follows_the_nextest_profile_the_run_used() {
        assert_eq!(profile(None, None).unwrap(), "default");
        assert_eq!(profile(None, Some(" ")).unwrap(), "default");
        assert_eq!(profile(None, Some("ci-retry")).unwrap(), "ci-retry");
        assert_eq!(profile(Some("local"), Some("ci-retry")).unwrap(), "local");
        assert!(profile(Some("../x"), None).is_err());
        let root = Path::new("/w");
        assert_eq!(junit_path(root, "ci-retry"), Path::new("/w/target/nextest/ci-retry/junit.xml"));
        assert_eq!(junit_path(root, &profile(None, None).unwrap()), Path::new("/w/target/nextest/default/junit.xml"));
    }

    #[test]
    fn a_budget_of_nan_inf_or_below_zero_is_rejected() {
        for bad in ["nan", "inf", "-1"] {
            assert!(parse_budget(&format!("[tolerance]\nruntime-percent = {bad}\nruntime-seconds = 10\n")).is_err(), "{bad}");
            assert!(
                parse_budget(&format!("[tolerance]\nruntime-percent = 1\nruntime-seconds = 1\n[packages.a]\ntests = 1\nseconds = {bad}\n")).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_test_without_a_valid_time_is_an_error() {
        for case in [r#"<testcase name="t" time="abc"/>"#, r#"<testcase name="t"/>"#, r#"<testcase name="t" time="NaN"/>"#] {
            let xml = format!(r#"<testsuites><testsuite name="p">{case}</testsuite></testsuites>"#);
            assert!(parse_junit(&xml).is_err(), "{case}");
        }
    }

    #[test]
    fn the_lower_hint_never_raises_an_entry_and_written_numbers_do_not_creep_up() {
        assert_eq!(lowered(usage(2, 45.0), usage(3, 40.0)), usage(2, 40.0));
        assert_eq!(lowered(usage(3, 10.0), usage(3, 40.0)), usage(3, 10.0));
        assert_eq!(round_up(4.4), 4.4);
        assert_eq!(round_up(4.41), 4.5);
    }

    #[test]
    fn a_malformed_red_proven_count_is_named() {
        assert_eq!(red_proven(None), Ok(0));
        assert_eq!(red_proven(Some(" 3 ")), Ok(3));
        assert_eq!(red_proven(Some("two")), Err("two".into()));
    }

    #[test]
    fn the_gate_uses_the_affected_base_then_the_environment_then_the_working_tree() {
        assert_eq!(gate_base(Some("abc"), Some("def")).as_deref(), Some("abc"));
        assert_eq!(gate_base(None, Some("HEAD^1")).as_deref(), Some("HEAD^1"));
        assert_eq!(gate_base(None, Some(" ")), None);
        assert_eq!(gate_base(None, None), None);
    }

    #[test]
    fn writing_keeps_the_tolerance_the_notes_and_the_packages_the_report_did_not_run() {
        let old = format!("# a note\nreport-only = true\n{BUDGET}");
        let b = parse_budget(&old).unwrap();
        let (text, kept) = budget_file(&measured(&[("effectcraft-engine", 4, 41.0)]), false, Some((&old, &b)));
        assert!(text.starts_with("# a note\n"), "{text}");
        assert_eq!(kept, ["effectcraft-time"]);
        let new = parse_budget(&text).unwrap();
        assert!(!new.report_only);
        assert_eq!(new.tolerance, b.tolerance);
        assert_eq!(new.packages["effectcraft-engine"], usage(4, 41.0));
        assert_eq!(new.packages["effectcraft-time"], b.packages["effectcraft-time"]);
    }

    /// A git repository with the budget file in its first commit and without it in the second.
    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .arg("-C")
                .arg(dir.path())
                .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        git(&["init", "-q"]);
        std::fs::create_dir_all(dir.path().join(".config")).unwrap();
        std::fs::write(dir.path().join(FILE), BUDGET).unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "with"]);
        git(&["branch", "with"]);
        git(&["rm", "-q", FILE]);
        git(&["commit", "-q", "-m", "without"]);
        git(&["branch", "without"]);
        dir
    }

    #[test]
    fn the_base_budget_is_read_from_git_and_a_bad_base_is_an_error() {
        let dir = repo();
        let (text, from) = budget_text(dir.path(), Some("with")).unwrap().unwrap();
        assert_eq!(text, BUDGET);
        assert!(from.contains("at with"), "{from}");
        assert_eq!(budget_text(dir.path(), Some("without")).unwrap(), None);
        assert!(budget_text(dir.path(), Some("nosuchrev")).is_err());
        // The working tree (the second commit) has no file: nothing to check, and the lint check passes.
        assert_eq!(budget_text(dir.path(), None).unwrap(), None);
        assert!(check_file(dir.path()).is_ok());
        std::fs::create_dir_all(dir.path().join(".config")).unwrap();
        std::fs::write(dir.path().join(FILE), "oops =").unwrap();
        assert!(check_file(dir.path()).is_err());
    }

    #[test]
    fn a_missing_report_fails_when_named_and_warns_for_the_profile_path() {
        let dir = repo();
        let junit = dir.path().join("nope.xml");
        assert!(read_report(&junit, Source::Named).is_err());
        assert_eq!(read_report(&junit, Source::Profile("ci-retry")), Ok(None));
        let none = Acceptance::default();
        assert!(check(dir.path(), Some("with"), none, |_| read_report(&junit, Source::Profile("ci-retry"))).is_ok());
    }

    #[test]
    fn a_pull_request_is_held_to_its_base_and_an_accepted_rise_to_its_own_file() {
        let dir = repo();
        let none = Acceptance::default();
        let label = Acceptance { label: true, ..none };
        let one_more = |_: &Budget| Ok(Some(measured(&[("effectcraft-engine", 4, 1.0)])));
        // Over the base's count: fails without the label, even when the run's own tree has no file.
        let e = check(dir.path(), Some("with"), none, one_more).unwrap_err();
        assert!(e.contains("`test-budget`") && e.contains("tests = 4"), "{e}");
        assert!(check(dir.path(), Some("nosuchrev"), label, one_more).is_err());
        // With the label: passes once the change's own file holds the new count, and not before.
        std::fs::create_dir_all(dir.path().join(".config")).unwrap();
        std::fs::write(dir.path().join(FILE), BUDGET).unwrap();
        assert!(check(dir.path(), Some("with"), label, one_more).unwrap_err().contains("paste these"));
        std::fs::write(dir.path().join(FILE), BUDGET.replace("tests = 3", "tests = 4")).unwrap();
        assert!(check(dir.path(), Some("with"), label, one_more).is_ok());
        // Raising the file in the same change does not pass by itself.
        assert!(check(dir.path(), Some("with"), none, one_more).is_err());
        // A run with no base (main) reads the working tree's file.
        assert!(check(dir.path(), None, none, one_more).is_ok());
    }
}
