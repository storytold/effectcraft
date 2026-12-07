//! `test-budget`: each package's nextest test count and runtime against `.config/test-budget.toml`.
//!
//! Tests cost CI time on every pull request, so a package's count and total runtime (the sum of
//! its tests' times in nextest's JUnit report) are budgeted, measured on a full run of main. The
//! count must not rise at all; the runtime may rise by the file's tolerance, which absorbs runner
//! noise. A package with no entry has a budget of zero. Only the packages the run tested are
//! checked, so an affected-only run checks the crates it ran.
//!
//! An affected-only run (`ci --affected`) is held to the budget file of its base commit, and so is
//! a full run when `TEST_BUDGET_BASE` names a base, so raising the numbers in the same change does not
//! pass by itself. A full run without `TEST_BUDGET_BASE` (a `full-ci` pull request until the workflow
//! sets it, main, the nightly run) reads the working tree's file. `TEST_BUDGET_ACCEPT=true` accepts a
//! rise: the check prints the new numbers to paste into the file instead of failing.
//! `TEST_BUDGET_RED_PROVEN=<n>` accepts a count rise of exactly n with no runtime rise: n is the
//! number of new tests `cargo xtask red-check` proved fail without the fix; on a bug fix's pull
//! request `RED_CHECK=true ci --affected` runs red-check after the tests and passes its count in-process
//! instead. ci.yml sets `TEST_BUDGET_ACCEPT` from the `test-budget` label. Decreases always pass, with
//! a hint to lower the budget.
//!
//! The report is nextest's JUnit file for the profile the run used (`NEXTEST_PROFILE`, as nextest
//! reads it, or `--profile`; `default` otherwise): `target/nextest/<profile>/junit.xml` under the
//! workspace root, where nextest's store is whatever Cargo's target directory. The gate runs the
//! check after nextest on Linux CI (`CI` set), where the budget was measured.
//! `cargo xtask test-budget [--junit FILE] [--profile NAME] [--base REV]` checks the last local nextest
//! run; `--write` writes the budget file from a report.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::SystemTime;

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

/// Report the findings; Err when a package is over and the rise was not accepted.
pub fn report(checked: usize, findings: &[Finding], budget_from: &str, accept: Acceptance) -> Result<(), String> {
    let mut over = BTreeMap::new();
    let mut under = BTreeMap::new();
    let (mut added, mut slower) = (0, false);
    for f in findings {
        match f {
            Finding::Over { package, measured, budget, slower: s } => {
                println!("test budget: {package} is over its budget: {}", describe(*measured, *budget));
                over.insert(package, measured);
                added += measured.tests.saturating_sub(budget.tests);
                slower |= s;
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
        println!("test budget: the rise is accepted (`test-budget` label); paste these entries into {FILE}:\n\n{numbers}");
        return Ok(());
    }
    if !slower && added > 0 && added == accept.red_proven {
        println!(
            "test budget: the {added} new test(s) are the regression tests red-check proved fail without the fix; \
             paste these entries into {FILE}:\n\n{numbers}"
        );
        return Ok(());
    }
    let red = match (accept.red_proven, slower) {
        (0, _) => String::new(),
        (_, true) => " red-check's proof covers new tests, not a slower run.".to_string(),
        (n, false) => format!(" red-check proved {n} new test(s) fail without the fix, but the count rose by {added}."),
    };
    let message = format!(
        "test budget: {packages} package(s) are over the budget from {budget_from}.{red} Every test runs on every pull request, \
         so say in the PR description why the new tests earn their place (AGENTS.md, Tests) or make them cheaper. A \
         rise passes with a maintainer's `test-budget` label (TEST_BUDGET_ACCEPT=true), or, for a bug fix's regression \
         tests, with TEST_BUDGET_RED_PROVEN set to how many of them `cargo xtask red-check` proved fail without the \
         fix; no CI workflow passes either yet. Then paste these entries into {FILE}:\n\n{numbers}"
    );
    if accept.report_only {
        println!("{message}\ntest budget: {FILE} is a provisional baseline (`report-only = true`), so this does not fail");
        return Ok(());
    }
    Err(message)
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

/// Check the JUnit report at `junit` (written at or after `since`, when given).
fn check_report(root: &Path, junit: &Path, source: Source, since: Option<SystemTime>, base: Option<&str>) -> Result<(), String> {
    let modified = match std::fs::metadata(junit).and_then(|m| m.modified()) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Source::Profile(profile) = source {
                warn(&format!(
                    "no JUnit report at {} (nextest profile `{profile}`), so the budget is not checked; \
                     the profile needs a `[profile.{profile}.junit]` table, or the run selected no tests",
                    junit.display()
                ));
                return Ok(());
            }
            return Err(format!("test budget: no JUnit report at {}", junit.display()));
        }
        Err(e) => return Err(format!("test budget: {}: {e}", junit.display())),
    };
    if since.is_some_and(|since| modified < since) {
        warn(&format!("{} predates this run (no tests ran), so the budget is not checked", junit.display()));
        return Ok(());
    }
    let Some((text, from)) = budget_text(root, base)? else {
        println!("test budget: no {FILE}{}, nothing to check", base.map(|b| format!(" at {}", b.get(..9).unwrap_or(b))).unwrap_or_default());
        return Ok(());
    };
    let budget = parse_budget(&text)?;
    let xml = std::fs::read_to_string(junit).map_err(|e| format!("{}: {e}", junit.display()))?;
    let measured = parse_junit(&xml)?;
    let accept = Acceptance { report_only: budget.report_only, ..Acceptance::from_env() };
    report(measured.len(), &compare(&measured, &budget), &from, accept)
}

/// The base a gate run is held to: `ci --affected`'s, else `TEST_BUDGET_BASE`; None reads the
/// working tree's file (a full run that names no base).
fn gate_base(affected: Option<&str>, env: Option<&str>) -> Option<String> {
    affected.or(env.map(str::trim).filter(|b| !b.is_empty())).map(str::to_string)
}

/// The gate's check after the nextest run that started at `since`: Linux CI only, where the
/// budget was measured; elsewhere runtimes are not comparable.
pub fn gate_check(since: SystemTime) -> Result<(), String> {
    if !cfg!(target_os = "linux") || std::env::var_os("CI").is_none() {
        return Ok(());
    }
    let root = crate::root();
    let base = gate_base(BASE.get().map(String::as_str), std::env::var("TEST_BUDGET_BASE").ok().as_deref());
    let profile = profile(None, std::env::var("NEXTEST_PROFILE").ok().as_deref())?;
    check_report(&root, &junit_path(&root, &profile), Source::Profile(&profile), Some(since), base.as_deref())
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
    const HEADER: &str = "# Each package's nextest test count and total test time (seconds, the sum over its tests), measured on a full\n\
         # CI run of main and checked by `cargo xtask test-budget` (xtask/src/test_budget.rs). The count may not\n\
         # rise; the time may rise by the tolerance. Regenerate from a full run's JUnit report with\n\
         # `cargo xtask test-budget --junit FILE --write [--report-only]`. With `report-only = true` the baseline\n\
         # is provisional: a rise is reported, not failed.\n";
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

/// `cargo xtask test-budget [--junit FILE] [--profile NAME] [--base REV] [--write [--report-only]]`:
/// check the report, or with `--write` update the budget file with its numbers.
pub fn run(root: &Path, args: &[String]) -> Result<(), String> {
    let value = |flag: &str| args.iter().position(|a| a == flag).map(|i| args.get(i + 1).cloned().ok_or(format!("{flag} needs a value"))).transpose();
    let profile = profile(value("--profile")?.as_deref(), std::env::var("NEXTEST_PROFILE").ok().as_deref())?;
    let (junit, source) = match value("--junit")? {
        Some(p) => (PathBuf::from(p), Source::Named),
        None => (junit_path(root, &profile), Source::Profile(&profile)),
    };
    if args.iter().any(|a| a == "--write") {
        let xml = std::fs::read_to_string(&junit).map_err(|e| format!("{}: {e}", junit.display()))?;
        let measured = parse_junit(&xml)?;
        let old_text = budget_text(root, None)?.map(|(t, _)| t);
        let old = old_text.as_deref().map(|t| parse_budget(t).map(|b| (t, b))).transpose()?;
        let (text, kept) = budget_file(&measured, args.iter().any(|a| a == "--report-only"), old.as_ref().map(|(t, b)| (*t, b)));
        std::fs::write(root.join(FILE), text).map_err(|e| format!("{FILE}: {e}"))?;
        println!("test budget: wrote {} package(s) from {} to {FILE}", measured.len(), junit.display());
        if !kept.is_empty() {
            warn(&format!(
                "the report has no tests of {} package(s), so their entries were kept: {}. Regenerate from a full run's report.",
                kept.len(),
                kept.join(", ")
            ));
        }
        if old.is_some() {
            println!("test budget: the file's comments and tolerance were kept; check that the comments still hold");
        }
        return Ok(());
    }
    check_report(root, &junit, source, None, value("--base")?.as_deref())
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
    fn a_count_rise_red_check_proved_passes_without_the_label_but_a_slower_run_does_not() {
        let b = parse_budget(BUDGET).unwrap();
        let red = |n| Acceptance { red_proven: n, ..Acceptance::default() };
        let two_more = compare(&measured(&[("effectcraft-engine", 4, 40.0), ("effectcraft-time", 3, 1.0)]), &b);
        assert!(report(2, &two_more, "test", red(2)).is_ok());
        assert!(report(2, &two_more, "test", red(1)).is_err());
        let slower = compare(&measured(&[("effectcraft-engine", 4, 90.0)]), &b);
        assert!(report(1, &slower, "test", red(1)).is_err());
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
        assert!(check_report(dir.path(), &junit, Source::Named, None, Some("with")).is_err());
        assert!(check_report(dir.path(), &junit, Source::Profile("ci-retry"), None, Some("with")).is_ok());
        // A report over the base's budget fails against that base, even when the run's own tree has no file.
        std::fs::write(&junit, r#"<testsuites><testsuite name="effectcraft-engine"><testcase name="a" time="999"/></testsuite></testsuites>"#).unwrap();
        assert!(check_report(dir.path(), &junit, Source::Named, None, Some("with")).is_err());
        assert!(check_report(dir.path(), &junit, Source::Named, None, Some("nosuchrev")).is_err());
        // A report older than the run is stale: no tests ran.
        let later = SystemTime::now() + std::time::Duration::from_secs(60);
        assert!(check_report(dir.path(), &junit, Source::Profile("default"), Some(later), Some("with")).is_ok());
    }
}
