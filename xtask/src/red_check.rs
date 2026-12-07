//! `cargo xtask red-check [--base REV] [--dry-run]`: a bug fix's new or changed tests fail
//! without the fix (AGENTS.md, docs/testing.md "Where new tests go").
//!
//! The base tree is the merge-base of REV (default `origin/main`) and `HEAD`. In a temporary
//! worktree of it, the pull request's test code replaces the base's test code, the rest stays as
//! it was on the base, and only the tests the pull request adds or changes run there.
//!
//! Test code is every file under a `tests/` directory or named `tests.rs`, and in any other Rust
//! file every top-level item marked `#[cfg(test)]` (a `mod tests { … }`, a `mod tests;`, a
//! test-only hook). A changed test is a `#[test]` function that is new or whose text changed.
//!
//! Verdicts (exit status):
//! - **proven** (0): at least one new or changed test passed on the head and failed on the base.
//! - **skipped** (0): the change touches no non-test code, so there is no fix to prove.
//! - **not proven** (1): every new or changed test passed on the base, or there is none.
//! - **inconclusive** (2): the tests do not build on the base, or none of them ran. A test that
//!   needs a new function to compile may well catch the bug, but a build error is not the
//!   asserted behaviour: the compiler output is printed for a reviewer to judge.
//!
//! The same tests run on the head first: a test that fails on the base but does not pass on the
//! head (a flaky test, one that needs its own process or a GPU) proves nothing and counts as not run.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

/// One verdict and its exit status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Proven,
    Skipped,
    NotProven,
    Inconclusive,
}

/// How one changed test did on the base tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Failed,
    Passed,
    Ignored,
    NotRun,
}

pub fn verdict(code_changed: bool, outcomes: &[Outcome], built: bool) -> Verdict {
    if !code_changed {
        Verdict::Skipped
    } else if outcomes.is_empty() {
        Verdict::NotProven
    } else if outcomes.contains(&Outcome::Failed) {
        Verdict::Proven
    } else if !built || outcomes.iter().all(|o| *o != Outcome::Passed) {
        Verdict::Inconclusive
    } else {
        Verdict::NotProven
    }
}

/// How a test counts given its result on the base and on the head: a failure on the base is proof
/// only when the same test passes on the head.
pub fn judge(base: Outcome, head: Option<Outcome>) -> Outcome {
    match (base, head) {
        (Outcome::Failed, Some(Outcome::Passed)) => Outcome::Failed,
        (Outcome::Failed, _) => Outcome::NotRun,
        (o, _) => o,
    }
}

/// Whether `path` is a test file as a whole.
pub fn is_test_path(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    parts.iter().rev().skip(1).any(|p| *p == "tests") || parts.last().is_some_and(|f| *f == "tests.rs")
}

/// Which bytes of `src` are code, not inside a comment, string or character literal.
fn code_mask(src: &str) -> Vec<bool> {
    let b = src.as_bytes();
    let mut mask = vec![true; b.len()];
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let mut i = 0;
    while i < b.len() {
        let start = i;
        if b[i..].starts_with(b"//") {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if b[i..].starts_with(b"/*") {
            let mut depth = 0;
            while i < b.len() {
                if b[i..].starts_with(b"/*") {
                    depth += 1;
                    i += 2;
                } else if b[i..].starts_with(b"*/") {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
        } else if b[i] == b'r' && (i == 0 || !ident(b[i - 1]) || (b[i - 1] == b'b' && (i < 2 || !ident(b[i - 2])))) && {
            let mut j = i + 1;
            while j < b.len() && b[j] == b'#' {
                j += 1;
            }
            j < b.len() && b[j] == b'"'
        } {
            let mut j = i + 1;
            while b[j] == b'#' {
                j += 1;
            }
            let closing: Vec<u8> = std::iter::once(b'"').chain(std::iter::repeat_n(b'#', j - i - 1)).collect();
            i = j + 1;
            i = b[i..].windows(closing.len()).position(|w| w == closing.as_slice()).map_or(b.len(), |p| i + p + closing.len());
        } else if b[i] == b'"' {
            i += 1;
            while i < b.len() && b[i] != b'"' {
                i += if b[i] == b'\\' { 2 } else { 1 };
            }
            i = (i + 1).min(b.len());
        } else if b[i] == b'\'' {
            // A character literal, or a lifetime or label (left as code).
            let close = if b.get(i + 1) == Some(&b'\\') {
                b[i + 2..].iter().position(|c| *c == b'\'').map(|p| i + 2 + p)
            } else {
                src[i + 1..].chars().next().map(|c| i + 1 + c.len_utf8()).filter(|j| b.get(*j) == Some(&b'\''))
            };
            match close {
                Some(j) => i = j + 1,
                None => {
                    i += 1;
                    continue;
                }
            }
        } else {
            i += 1;
            continue;
        }
        for m in &mut mask[start..i.min(b.len())] {
            *m = false;
        }
    }
    mask
}

/// The byte ranges of the top-level `#[cfg(test)]` items of `src`, with the doc comments and
/// attributes right above them.
fn test_item_ranges(src: &str) -> Vec<(usize, usize)> {
    let mask = code_mask(src);
    let b = src.as_bytes();
    let mut ranges = Vec::new();
    let mut line_start = 0;
    let mut skip_to = 0;
    for line in src.split_inclusive('\n') {
        let at = line_start;
        line_start += line.len();
        if at < skip_to || !mask.get(at).copied().unwrap_or(false) {
            continue;
        }
        let t = line.trim_end();
        if !(t.starts_with("#[cfg(test)]") || t.starts_with("#[cfg(all(test,") || t.starts_with("#[cfg(all(test ,")) {
            continue;
        }
        // Walk to the item's end: a `;` at depth 0, or the `}` closing its body (and a `;` after it).
        let mut depth = 0i32;
        let mut i = at + t.find(']').map_or(0, |p| p + 1);
        let mut end = src.len();
        while i < b.len() {
            if mask[i] {
                match b[i] {
                    b'(' | b'[' | b'{' => depth += 1,
                    b')' | b']' => depth -= 1,
                    b'}' => {
                        depth -= 1;
                        if depth == 0 {
                            let mut j = i + 1;
                            while j < b.len() && b[j].is_ascii_whitespace() && b[j] != b'\n' {
                                j += 1;
                            }
                            end = if b.get(j) == Some(&b';') { j + 1 } else { i + 1 };
                            break;
                        }
                    }
                    b';' if depth == 0 => {
                        end = i + 1;
                        break;
                    }
                    _ => {}
                }
            }
            i += 1;
        }
        if b.get(end) == Some(&b'\n') {
            end += 1;
        }
        // Take in the doc comments and attributes right above.
        let mut start = at;
        while start > 0 {
            let prev = src[..start - 1].rfind('\n').map_or(0, |p| p + 1);
            let l = &src[prev..start];
            if l.starts_with("///") || l.starts_with("#[") || l.starts_with("#!") {
                start = prev;
            } else {
                break;
            }
        }
        ranges.push((start, end));
        skip_to = end;
    }
    ranges
}

/// `src` split into its non-test code and its top-level `#[cfg(test)]` items.
pub fn split(src: &str) -> (String, String) {
    let (mut code, mut tests, mut at) = (String::new(), String::new(), 0);
    for (s, e) in test_item_ranges(src) {
        code.push_str(&src[at..s]);
        tests.push_str(&src[s..e]);
        at = e;
    }
    code.push_str(&src[at..]);
    (code, tests)
}

/// The `#[test]` functions of `src` (also `#[tokio::test]` and the like, and those inside
/// `proptest!`): name → text with whitespace removed.
pub fn test_fns(src: &str) -> BTreeMap<String, String> {
    let mask = code_mask(src);
    let b = src.as_bytes();
    let mut fns = BTreeMap::new();
    let mut i = 0;
    while let Some(p) = src[i..].find("#[") {
        let at = i + p;
        i = at + 2;
        if !mask[at] {
            continue;
        }
        let attr_end = src[at..].find(']').map_or(src.len(), |e| at + e);
        let attr = &src[at + 2..attr_end];
        let attr_name = attr.split(['(', ' ']).next().unwrap_or_default();
        if attr_name != "test" && !attr_name.ends_with("::test") {
            continue;
        }
        let Some(f) = src[attr_end..].find("fn ").map(|f| attr_end + f) else { break };
        let name: String = src[f + 3..].trim_start().chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
        let Some(open) = (f..b.len()).find(|j| mask[*j] && b[*j] == b'{') else { break };
        let mut depth = 0;
        let mut close = b.len();
        for j in open..b.len() {
            if mask[j] {
                match b[j] {
                    b'{' => depth += 1,
                    b'}' => {
                        depth -= 1;
                        if depth == 0 {
                            close = j + 1;
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
        fns.insert(name, src[f..close].chars().filter(|c| !c.is_whitespace()).collect());
        i = close;
    }
    fns
}

/// The names of the tests in `head` that are new or changed against `base`.
pub fn changed_tests(base: &str, head: &str) -> Vec<String> {
    let old = test_fns(base);
    test_fns(head).into_iter().filter(|(n, body)| old.get(n) != Some(body)).map(|(n, _)| n).collect()
}

/// A test's outcome from `cargo test` output lines: `test <path> ... ok|FAILED|ignored`.
pub fn outcomes(output: &str) -> BTreeMap<String, Outcome> {
    let mut m = BTreeMap::new();
    for line in output.lines() {
        let Some(rest) = line.strip_prefix("test ") else { continue };
        let Some((path, result)) = rest.rsplit_once(" ... ") else { continue };
        let path = path.trim_end_matches(" - should panic").trim();
        let o = match result.trim() {
            "ok" => Outcome::Passed,
            "FAILED" => Outcome::Failed,
            r if r.starts_with("ignored") => Outcome::Ignored,
            _ => continue,
        };
        m.insert(path.to_string(), o);
    }
    m
}

fn git_bytes(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = Command::new("git").current_dir(root).args(args).output().map_err(|e| format!("git: {e}"))?;
    if !out.status.success() {
        return Err(format!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(out.stdout)
}

fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    git_bytes(root, args).map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// A file's bytes at `rev`, unchanged (a test fixture may be binary).
fn show_bytes(root: &Path, rev: &str, path: &str) -> Option<Vec<u8>> {
    git_bytes(root, &["show", &format!("{rev}:{path}")]).ok()
}

fn show(root: &Path, rev: &str, path: &str) -> Option<String> {
    show_bytes(root, rev, path).map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// Files that are neither code nor tests: a change to them alone is not a fix to prove.
fn is_doc(path: &str) -> bool {
    path.ends_with(".md") || path.starts_with("docs/") || path.ends_with(".txt") || path.starts_with("fragments/")
}

/// What the pull request changes, and what the base tree gets.
#[derive(Default)]
struct Plan {
    code_changed: bool,
    /// Files written into (`Some`) or removed from (`None`) the base tree.
    writes: Vec<(String, Option<Vec<u8>>)>,
    /// (file, test name) of every new or changed test.
    tests: Vec<(String, String)>,
    notes: Vec<String>,
}

fn plan(root: &Path, base: &str, head: &str) -> Result<Plan, String> {
    let mut p = Plan::default();
    let diff = git(root, &["diff", "-M", "--name-status", "-z", base, head])?;
    let mut fields = diff.split('\0').filter(|f| !f.is_empty());
    while let Some(status) = fields.next() {
        let (old, new) = if status.starts_with('R') || status.starts_with('C') {
            let o = fields.next().unwrap_or_default();
            (Some(o.to_string()), fields.next().unwrap_or_default().to_string())
        } else {
            let f = fields.next().unwrap_or_default().to_string();
            (if status.starts_with('A') { None } else { Some(f.clone()) }, f)
        };
        let deleted = status.starts_with('D');
        let head_src = if deleted { None } else { show(root, head, &new) };
        let base_src = old.as_deref().and_then(|o| show(root, base, o));
        if is_test_path(&new) {
            if let Some(o) = old.as_ref().filter(|o| **o != new) {
                p.writes.push((o.clone(), None));
            }
            p.writes.push((new.clone(), if deleted { None } else { show_bytes(root, head, &new) }));
            if new.ends_with(".rs") {
                for t in changed_tests(base_src.as_deref().unwrap_or_default(), head_src.as_deref().unwrap_or_default()) {
                    p.tests.push((new.clone(), t));
                }
            }
            continue;
        }
        if !new.ends_with(".rs") {
            p.code_changed |= !is_doc(&new);
            continue;
        }
        let (base_code, base_tests) = split(base_src.as_deref().unwrap_or_default());
        let (head_code, head_tests) = split(head_src.as_deref().unwrap_or_default());
        p.code_changed |= base_code != head_code;
        let changed = changed_tests(&base_tests, &head_tests);
        if base_src.is_none() {
            if !changed.is_empty() {
                p.notes.push(format!("{new}: a new file; its tests ({}) need its code and are not run on the base", changed.join(", ")));
            }
            continue;
        }
        if base_tests != head_tests && !deleted {
            let mut spliced = base_code.clone();
            if !spliced.ends_with('\n') {
                spliced.push('\n');
            }
            spliced.push_str(&head_tests);
            p.writes.push((old.clone().unwrap_or_else(|| new.clone()), Some(spliced.into_bytes())));
        }
        for t in changed {
            p.tests.push((new.clone(), t));
        }
    }
    Ok(p)
}

/// The workspace package each file belongs to (the deepest package directory above it), with its
/// target kinds.
fn packages(md: &Value, root: &Path) -> Vec<(String, String, BTreeSet<String>)> {
    let mut v: Vec<(String, String, BTreeSet<String>)> = md["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let dir = Path::new(p["manifest_path"].as_str()?).parent()?;
            let rel = dir.strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/");
            let kinds = p["targets"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|t| t["kind"].as_array().into_iter().flatten().filter_map(|k| k.as_str().map(str::to_string)))
                .collect();
            Some((p["name"].as_str()?.to_string(), rel, kinds))
        })
        .collect();
    v.sort_by_key(|(_, dir, _)| std::cmp::Reverse(dir.len()));
    v
}

fn package_of<'a>(pkgs: &'a [(String, String, BTreeSet<String>)], file: &str) -> Option<&'a (String, String, BTreeSet<String>)> {
    pkgs.iter().find(|(_, dir, _)| dir.is_empty() || file.starts_with(&format!("{dir}/")))
}

/// Runs `tests` of `pkg` in `dir`: the outcomes read from the output, whether anything ran or the
/// run succeeded, and the compiler errors when nothing ran.
fn cargo_test(
    dir: &Path,
    target: &Path,
    pkg: &str,
    kinds: &BTreeSet<String>,
    tests: &BTreeSet<&str>,
    which: &str,
) -> Result<(BTreeMap<String, Outcome>, Vec<String>), String> {
    let mut c = Command::new(env!("CARGO"));
    c.current_dir(dir).env("CARGO_TARGET_DIR", target).args(["test", "-p", pkg]);
    for (kind, flag) in [("lib", "--lib"), ("bin", "--bins"), ("test", "--tests")] {
        if kinds.contains(kind) {
            c.arg(flag);
        }
    }
    c.args(["--no-fail-fast", "--"]).args(tests.iter());
    println!("$ ({which}) cargo test -p {pkg} … -- {}", tests.iter().copied().collect::<Vec<_>>().join(" "));
    let out = c.output().map_err(|e| format!("cargo test: {e}"))?;
    let ran = outcomes(&String::from_utf8_lossy(&out.stdout));
    let errors = if !out.status.success() && ran.is_empty() {
        String::from_utf8_lossy(&out.stderr)
            .lines()
            .filter(|l| l.starts_with("error") || l.trim_start().starts_with("-->"))
            .take(40)
            .map(str::to_string)
            .collect()
    } else {
        Vec::new()
    };
    Ok((ran, errors))
}

/// Removes the temporary worktree however the run ends.
struct Worktree<'a> {
    root: &'a Path,
    path: PathBuf,
}

impl Drop for Worktree<'_> {
    fn drop(&mut self) {
        let _ = git(self.root, &["worktree", "remove", "--force", &self.path.to_string_lossy()]);
    }
}

/// Runs in the checkout the command is started from (its `HEAD` is the change to check).
pub fn run(args: &[String]) -> Result<(), String> {
    let top = PathBuf::from(git(Path::new("."), &["rev-parse", "--show-toplevel"])?.trim());
    let root = top.as_path();
    let dry = args.iter().any(|a| a == "--dry-run");
    let rev = match args.iter().position(|a| a == "--base") {
        Some(i) => args.get(i + 1).map(String::as_str).ok_or("--base needs a revision")?,
        None => "origin/main",
    };
    let head = git(root, &["rev-parse", "HEAD"])?.trim().to_string();
    let base = git(root, &["merge-base", rev, &head])?.trim().to_string();
    println!("red-check: base {} (merge-base of {rev} and HEAD), head {}", &base[..9.min(base.len())], &head[..9.min(head.len())]);
    let p = plan(root, &base, &head)?;
    for n in &p.notes {
        println!("  note: {n}");
    }
    if !p.code_changed {
        println!("red-check: skipped: the change touches only tests and docs, so there is no fix to prove");
        return Ok(());
    }
    if p.tests.is_empty() {
        return finish(Verdict::NotProven, "the change adds or changes no test; a bug fix should come with one that fails without it");
    }
    println!("  new or changed tests:");
    for (f, t) in &p.tests {
        println!("    {f}: {t}");
    }
    let md = crate::metadata()?;
    let pkgs = packages(&md, root);
    let mut by_pkg: BTreeMap<&str, (BTreeSet<String>, BTreeSet<&str>)> = BTreeMap::new();
    for (f, t) in &p.tests {
        match package_of(&pkgs, f) {
            Some((name, _, kinds)) => {
                let e = by_pkg.entry(name).or_default();
                e.0.extend(kinds.iter().cloned());
                e.1.insert(t);
            }
            None => println!("  note: {f} belongs to no workspace package; {t} is not run"),
        }
    }
    if dry {
        for (pkg, (_, tests)) in &by_pkg {
            println!("  would run in {pkg}: {}", tests.iter().copied().collect::<Vec<_>>().join(" "));
        }
        return Ok(());
    }

    let target = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| root.join("target"));
    // The head first: a failure on the base counts only for a test that passes here.
    let mut on_head: BTreeMap<&str, BTreeMap<String, Outcome>> = BTreeMap::new();
    for (pkg, (kinds, tests)) in &by_pkg {
        let (ran, errors) = cargo_test(root, &target, pkg, kinds, tests, "head")?;
        if !errors.is_empty() {
            println!("  {pkg}: the tests do not build on the head; compiler errors:");
            for l in &errors {
                println!("    {l}");
            }
        }
        on_head.insert(pkg, ran);
    }

    // Inside the checkout's own (ignored) `target/`, so the checkout's Cargo configuration applies.
    let path = root.join("target").join("red-check").join(&base[..12.min(base.len())]);
    if path.exists() {
        let _ = git(root, &["worktree", "remove", "--force", &path.to_string_lossy()]);
        let _ = std::fs::remove_dir_all(&path);
    }
    git(root, &["worktree", "add", "--detach", "--quiet", &path.to_string_lossy(), &base])?;
    let tree = Worktree { root, path };
    for (f, content) in &p.writes {
        let dest = tree.path.join(f);
        match content {
            Some(c) => {
                if let Some(d) = dest.parent() {
                    std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
                }
                std::fs::write(&dest, c).map_err(|e| format!("{}: {e}", dest.display()))?;
            }
            None => {
                let _ = std::fs::remove_file(&dest);
            }
        }
    }

    let mut results: Vec<(String, Outcome)> = Vec::new();
    let mut built = true;
    for (pkg, (kinds, tests)) in &by_pkg {
        let (ran, errors) = cargo_test(&tree.path, &target, pkg, kinds, tests, "base tree")?;
        if !errors.is_empty() {
            built = false;
            println!("  {pkg}: the tests do not build on the base tree; compiler errors:");
            for l in &errors {
                println!("    {l}");
            }
        }
        let head_ran = on_head.get(pkg);
        for t in tests {
            let hits: Vec<(&String, &Outcome)> = ran.iter().filter(|(path, _)| path.rsplit("::").next() == Some(t)).collect();
            if hits.is_empty() {
                results.push((t.to_string(), Outcome::NotRun));
            }
            for (path, o) in hits {
                let head = head_ran.and_then(|h| h.get(path)).copied();
                let judged = judge(*o, head);
                if judged != *o {
                    println!("  note: {pkg}: {path} fails on the base but did not pass on the head, so it proves nothing");
                }
                results.push((format!("{pkg}: {path}"), judged));
            }
        }
    }
    println!("  on the base tree (the fix left out):");
    for (t, o) in &results {
        let what = match o {
            Outcome::Failed => "FAILED (passes on head)",
            Outcome::Passed => "passed (does not catch it)",
            Outcome::Ignored => "ignored",
            Outcome::NotRun => "did not run",
        };
        println!("    {what:<28} {t}");
    }
    drop(tree);
    let outcomes: Vec<Outcome> = results.iter().map(|(_, o)| *o).collect();
    match verdict(true, &outcomes, built) {
        Verdict::Proven => finish(Verdict::Proven, "at least one new or changed test fails without the fix"),
        Verdict::Inconclusive if !built => finish(
            Verdict::Inconclusive,
            "the new tests do not build without the fix; a reviewer should judge whether they would catch the bug (a build error is not the asserted behaviour)",
        ),
        Verdict::Inconclusive => finish(Verdict::Inconclusive, "none of the new or changed tests ran on the base tree; a reviewer should judge"),
        v => finish(v, "every new or changed test passes without the fix, so none of them shows the bug"),
    }
}

fn finish(v: Verdict, why: &str) -> Result<(), String> {
    match v {
        Verdict::Proven | Verdict::Skipped => {
            println!("red-check: {}: {why}", if v == Verdict::Proven { "proven" } else { "skipped" });
            Ok(())
        }
        Verdict::NotProven => Err(format!("red-check: not proven: {why}")),
        Verdict::Inconclusive => {
            eprintln!("red-check: inconclusive: {why}");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = r##"use std::sync::Mutex;

/// Doc for code.
pub fn take(m: &Mutex<Vec<u8>>) -> Vec<u8> {
    let s = "#[cfg(test)] { not an item";
    std::mem::take(&mut *m.lock().unwrap())
}

/// A hook only tests set.
#[cfg(test)]
thread_local! {
    pub static HOOK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
mod more;

pub fn after() -> char {
    '}'
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_everything() {
        let m = Mutex::new(vec![1]);
        assert_eq!(take(&m), [1]);
    }

    #[tokio::test]
    async fn waits() { let _ = "}"; }
}
"##;

    #[test]
    fn split_moves_every_top_level_cfg_test_item_and_only_those() {
        let (code, tests) = split(FILE);
        assert!(code.contains("pub fn take") && code.contains("pub fn after") && code.contains("not an item"), "{code}");
        assert!(!code.contains("HOOK") && !code.contains("mod more") && !code.contains("mod tests") && !code.contains("A hook only"), "{code}");
        assert!(tests.contains("/// A hook only tests set.") && tests.contains("mod more;") && tests.trim_end().ends_with('}'), "{tests}");
        assert_eq!(format!("{code}{tests}").len(), FILE.len(), "nothing lost or doubled");
    }

    #[test]
    fn a_test_is_changed_when_new_or_its_text_differs_not_when_reformatted() {
        let (_, base) = split(FILE);
        assert_eq!(test_fns(&base).keys().collect::<Vec<_>>(), ["takes_everything", "waits"]);
        let reformatted = base.replace("assert_eq!(take(&m), [1]);", "assert_eq!(\n            take(&m),\n            [1]\n        );");
        assert!(changed_tests(&base, &reformatted).is_empty());
        let head = base.replace("[1]);", "[1, 2]);").replace("mod tests {", "mod tests {\n    #[test]\n    fn added() {}\n");
        assert_eq!(changed_tests(&base, &head), ["added", "takes_everything"]);
    }

    #[test]
    fn test_paths_are_files_under_a_tests_directory_or_named_tests() {
        assert!(is_test_path("crates/time/tests/it/main.rs") && is_test_path("crates/engine/src/tests/track.rs") && is_test_path("crates/a/src/tests.rs"));
        assert!(!is_test_path("crates/engine/src/tests_util.rs") && !is_test_path("crates/time/src/lib.rs") && !is_test_path("tests"));
    }

    #[test]
    fn outcomes_are_read_per_test_path() {
        let out = "running 3 tests\ntest a::tests::x ... ok\ntest b::y - should panic ... FAILED\ntest c ... ignored, slow\ntest result: FAILED.";
        let o = outcomes(out);
        assert_eq!(o.get("a::tests::x"), Some(&Outcome::Passed));
        assert_eq!(o.get("b::y"), Some(&Outcome::Failed));
        assert_eq!(o.get("c"), Some(&Outcome::Ignored));
        assert_eq!(o.len(), 3);
    }

    #[test]
    fn a_base_failure_counts_only_when_the_test_passes_on_the_head() {
        use Outcome::*;
        assert_eq!(judge(Failed, Some(Passed)), Failed);
        assert_eq!(judge(Failed, Some(Failed)), NotRun);
        assert_eq!(judge(Failed, None), NotRun);
        assert_eq!(judge(Passed, Some(Passed)), Passed);
        assert_eq!(judge(Ignored, None), Ignored);
    }

    #[test]
    fn only_a_failure_on_the_base_proves_the_fix() {
        use Outcome::*;
        assert_eq!(verdict(false, &[Passed], true), Verdict::Skipped);
        assert_eq!(verdict(true, &[], true), Verdict::NotProven);
        assert_eq!(verdict(true, &[Passed, Failed], true), Verdict::Proven);
        assert_eq!(verdict(true, &[Passed, Passed], true), Verdict::NotProven);
        assert_eq!(verdict(true, &[NotRun], false), Verdict::Inconclusive);
        assert_eq!(verdict(true, &[NotRun, Ignored], true), Verdict::Inconclusive);
    }
}
