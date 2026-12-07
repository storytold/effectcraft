//! `test-budget`: each package's nextest test count and runtime against `.config/test-budget.toml`.
//!
//! Tests cost CI time on every pull request, so a package's count and total runtime (the sum of
//! its tests' times in nextest's JUnit report) are budgeted, measured on a full run of main. The
//! count must not rise at all; the runtime may rise by the file's tolerance, which absorbs runner
//! noise. A package with no entry has a budget of zero. Only the packages the run tested are
//! checked, so an affected-only run checks the crates it ran.
//!
//! A pull request is held to the budget of its base commit (the `--base` of `ci --affected`, or
//! `TEST_BUDGET_BASE` for a full run), so
//! raising the numbers in the same change does not pass by itself: a maintainer accepts a rise with
//! the `test-budget` label, which CI passes as `TEST_BUDGET_ACCEPT=true`. Then the check prints
//! the new numbers to paste into the file instead of failing. A bug fix's regression tests need no
//! label: when the count rise equals the number of new tests `cargo xtask red-check` proved to fail
//! without the fix (CI passes it as `TEST_BUDGET_RED_PROVEN`), the count passes; a runtime rise
//! still needs the label. Decreases always pass, with a hint to lower the budget.
//!
//! The gate runs the check after nextest on Linux CI (`CI` set), where the budget was measured.
//! `cargo xtask test-budget [--junit FILE] [--base REV]` checks the last local nextest run; `--write`
//! writes the budget file from a report.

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
        match t.get(key) {
            Some(toml::Value::Integer(i)) => Ok(*i as f64),
            Some(toml::Value::Float(f)) => Ok(*f),
            _ => Err(format!("{FILE}: {what} needs a number `{key}`")),
        }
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
            usage.seconds += case.attribute("time").and_then(|t| t.parse::<f64>().ok()).unwrap_or(0.0);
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
    (s * 10.0).ceil() / 10.0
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
        Acceptance {
            label: std::env::var("TEST_BUDGET_ACCEPT").is_ok_and(|v| matches!(v.trim(), "true" | "1")),
            red_proven: std::env::var("TEST_BUDGET_RED_PROVEN").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0),
            report_only: false,
        }
    }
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
                under.insert(package, measured);
            }
        }
    }
    if !under.is_empty() {
        println!("test budget: lower these entries in {FILE} so the budget keeps up:\n\n{}", entries(under));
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
         bug fix's regression tests pass when red-check proves each fails without the fix; any other rise needs a \
         maintainer's `test-budget` label. Then paste these entries into {FILE}:\n\n{numbers}"
    );
    if accept.report_only {
        println!("{message}\ntest budget: {FILE} is a provisional baseline (`report-only = true`), so this does not fail");
        return Ok(());
    }
    Err(message)
}

/// The JUnit report of the default nextest profile (`.config/nextest.toml`).
fn junit_path(root: &Path) -> Result<PathBuf, String> {
    let md = crate::metadata()?;
    let target = md["target_directory"].as_str().map(PathBuf::from).unwrap_or_else(|| root.join("target"));
    Ok(target.join("nextest/default/junit.xml"))
}

/// The budget file text from `base`, or the working tree's; None when there is none.
fn budget_text(root: &Path, base: Option<&str>) -> Result<Option<(String, String)>, String> {
    match base {
        Some(sha) => {
            let short = sha.get(..9).unwrap_or(sha);
            let out =
                std::process::Command::new("git").arg("-C").arg(root).args(["show", &format!("{sha}:{FILE}")]).output().map_err(|e| format!("git: {e}"))?;
            Ok(out.status.success().then(|| (String::from_utf8_lossy(&out.stdout).into_owned(), format!("{FILE} at {short}"))))
        }
        None => match std::fs::read_to_string(root.join(FILE)) {
            Ok(text) => Ok(Some((text, FILE.to_string()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{FILE}: {e}")),
        },
    }
}

/// Check the JUnit report at `junit` (written at or after `since`, when given).
fn check_report(root: &Path, junit: &Path, since: Option<SystemTime>, base: Option<&str>) -> Result<(), String> {
    let modified = std::fs::metadata(junit).and_then(|m| m.modified());
    match (modified, since) {
        (Err(_), _) => {
            println!("test budget: no JUnit report at {}, nothing to check", junit.display());
            return Ok(());
        }
        (Ok(t), Some(since)) if t < since => {
            println!("test budget: {} predates this run (no tests ran), nothing to check", junit.display());
            return Ok(());
        }
        _ => {}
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

/// The gate's check after the nextest run that started at `since`: Linux CI only, where the
/// budget was measured; elsewhere runtimes are not comparable.
pub fn gate_check(since: SystemTime) -> Result<(), String> {
    if !cfg!(target_os = "linux") || std::env::var_os("CI").is_none() {
        return Ok(());
    }
    let root = crate::root();
    // A full run of a pull request (the `full-ci` label) names its base in the environment.
    let base = BASE.get().cloned().or_else(|| std::env::var("TEST_BUDGET_BASE").ok().filter(|b| !b.trim().is_empty()));
    check_report(&root, &junit_path(&root)?, Some(since), base.as_deref())
}

/// The budget file for `measured`, with the default tolerance.
pub fn budget_file(measured: &BTreeMap<String, Usage>, report_only: bool) -> String {
    format!(
        "# Each package's nextest test count and total test time (seconds, the sum over its tests), \
         measured on a full\n# CI run of main and checked by `cargo xtask test-budget` (xtask/src/test_budget.rs). \
         The count may not\n# rise; the time may rise by the tolerance. Regenerate from a full run's JUnit report with\n\
         # `cargo xtask test-budget --junit FILE --write [--report-only]`. With `report-only = true` the baseline\n\
         # is provisional: a rise is reported, not failed.\n\nreport-only = {report_only}\n\n\
         [tolerance]\nruntime-percent = 60\nruntime-seconds = 10\n\n{}",
        entries(measured)
    )
}

/// `cargo xtask test-budget [--junit FILE] [--base REV] [--write [--report-only]]`: check the
/// report, or with `--write` replace the budget file with its numbers.
pub fn run(root: &Path, args: &[String]) -> Result<(), String> {
    let value = |flag: &str| args.iter().position(|a| a == flag).map(|i| args.get(i + 1).cloned().ok_or(format!("{flag} needs a value"))).transpose();
    let junit = match value("--junit")? {
        Some(p) => PathBuf::from(p),
        None => junit_path(root)?,
    };
    if args.iter().any(|a| a == "--write") {
        let xml = std::fs::read_to_string(&junit).map_err(|e| format!("{}: {e}", junit.display()))?;
        let measured = parse_junit(&xml)?;
        std::fs::write(root.join(FILE), budget_file(&measured, args.iter().any(|a| a == "--report-only"))).map_err(|e| format!("{FILE}: {e}"))?;
        println!("test budget: wrote {} package(s) to {FILE}", measured.len());
        return Ok(());
    }
    check_report(root, &junit, None, value("--base")?.as_deref())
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
        let b = parse_budget(&budget_file(&m, false)).unwrap();
        assert_eq!(b.packages.len(), 2);
        assert!(compare(&m, &b).iter().all(|f| !matches!(f, Finding::Over { .. })));
    }

    #[test]
    fn a_budget_without_tolerance_or_with_a_fractional_count_is_rejected() {
        assert!(parse_budget("[packages.a]\ntests = 1\nseconds = 1\n").is_err());
        assert!(parse_budget("[tolerance]\nruntime-percent = 60\nruntime-seconds = 10\n[packages.a]\ntests = 1.5\nseconds = 1\n").is_err());
    }
}
