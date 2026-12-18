//! `cargo xtask red-check [--base REV] [--dry-run] [--share-target]`: a bug fix's new or changed tests fail
//! without the fix (AGENTS.md, docs/testing.md "A bug fix's test fails without the fix").
//!
//! The base tree is the merge-base of REV (default `origin/main`) and `HEAD`. In a temporary
//! worktree of it, the pull request's test code replaces the base's test code, the rest stays as
//! it was on the base, and only the tests the pull request adds or changes run there.
//!
//! Test code is every file under a `tests/` directory or named `tests.rs`, every module file
//! declared only for tests (`#[cfg(test)] mod x;`, and the modules below it), and in any other
//! Rust file every item of a module marked `#[cfg(test)]` (a `mod tests { … }`, a `mod tests;`, a
//! test-only hook), at the top of the file or inside an inline `mod`. A changed test is a `#[test]` function that is new or whose text, its
//! attributes included, changed (whitespace is ignored). A test a local `macro_rules!` generates is
//! named by the first identifier of each call of that macro.
//!
//! Verdicts (exit status):
//! - **proven** (0): at least one new or changed test passed on the head and failed on the base.
//! - **skipped** (0): the change touches no non-test code, so there is no fix to prove.
//! - **not proven** (1): every new or changed test that ran passed on the base, or there is none.
//! - **inconclusive** (2): the tests do not build on the base, or some of them did not run. A
//!   test that needs a new function to compile may well catch the bug, but a build error is not
//!   the asserted behaviour: the compiler output is printed for a reviewer to judge.
//! - 3: the check itself failed (bad arguments, a git or cargo error, uncommitted changes, tests
//!   that do not build on the head).
//!
//! The same tests run on the head first: a test that fails on the base but does not pass on the
//! head (a flaky test, one that needs its own process or a GPU) proves nothing and counts as not run.
//! A test whose process crashes (an abort, a stack overflow) counts as failed. Each test binary
//! runs on its own, and the head and the base tree build in separate target directories (the same
//! one with `--share-target`, for a CI job).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use serde_json::Value;

/// One verdict and its exit status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Proven,
    Skipped,
    NotProven,
    Inconclusive,
}

impl Verdict {
    fn exit_code(self) -> u8 {
        match self {
            Verdict::Proven | Verdict::Skipped => 0,
            Verdict::NotProven => 1,
            Verdict::Inconclusive => 2,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Verdict::Proven => "proven",
            Verdict::Skipped => "skipped",
            Verdict::NotProven => "not proven",
            Verdict::Inconclusive => "inconclusive",
        }
    }
}

/// The exit status when the check itself fails, so a CI job can tell it from a verdict.
const TOOL_ERROR: u8 = 3;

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
    } else if outcomes.contains(&Outcome::Failed) {
        Verdict::Proven
    } else if !built || outcomes.contains(&Outcome::NotRun) || !outcomes.contains(&Outcome::Passed) {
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

/// Whether `path` is a test file as a whole by its path alone.
pub fn is_test_path(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    parts.iter().rev().skip(1).any(|p| *p == "tests") || parts.last().is_some_and(|f| *f == "tests.rs")
}

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// The identifier starting at `at` (empty when there is none).
fn ident_at(src: &str, at: usize) -> &str {
    let at = at.min(src.len());
    let end = src.as_bytes()[at..].iter().position(|c| !is_ident(*c)).map_or(src.len(), |p| at + p);
    &src[at..end]
}

/// The first byte at or after `at` that is not whitespace.
fn skip_ws(src: &str, at: usize) -> usize {
    let rest = &src[at.min(src.len())..];
    src.len() - rest.trim_start().len()
}

/// The start of the line holding byte `at`.
fn line_start(src: &str, at: usize) -> usize {
    src[..at].rfind('\n').map_or(0, |p| p + 1)
}

/// The first `word` at or after `from` that is code and stands alone (no identifier character
/// right before or after it).
fn find_word(src: &str, mask: &[bool], from: usize, word: &str) -> Option<usize> {
    let b = src.as_bytes();
    let mut i = from;
    while let Some(p) = src.get(i..)?.find(word) {
        let at = i + p;
        let end = at + word.len();
        if mask[at] && (at == 0 || !is_ident(b[at - 1])) && (end >= b.len() || !is_ident(b[end])) {
            return Some(at);
        }
        i = end;
    }
    None
}

/// The byte after the bracket that closes the one at `open` (counting `()`, `[]` and `{}` in code).
fn close_of(b: &[u8], mask: &[bool], open: usize) -> usize {
    let mut depth = 0i32;
    for j in open..b.len() {
        if mask[j] {
            match b[j] {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return j + 1;
                    }
                }
                _ => {}
            }
        }
    }
    b.len()
}

/// Which bytes of `src` are code, not inside a comment, string or character literal.
fn code_mask(src: &str) -> Vec<bool> {
    let b = src.as_bytes();
    let mut mask = vec![true; b.len()];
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
        } else if b[i] == b'r' && (i == 0 || !is_ident(b[i - 1]) || (b[i - 1] == b'b' && (i < 2 || !is_ident(b[i - 2])))) && {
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
            // A character literal, or a lifetime or label (left as code). An escape (`'\''`,
            // `'\\'`, `'\u{…}'`) closes at the first quote after the escaped character.
            let close = if b.get(i + 1) == Some(&b'\\') {
                b.get(i + 3..).and_then(|r| r.iter().position(|c| *c == b'\'')).map(|p| i + 3 + p)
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

/// Where the doc comments and attributes right above the line starting at `start` begin,
/// multi-line attributes included (inner `#!` attributes are not the item's).
fn attrs_above(src: &str, mask: &[bool], mut start: usize) -> usize {
    let b = src.as_bytes();
    while start > 0 {
        let prev = line_start(src, start - 1);
        let l = src[prev..start].trim();
        if l.starts_with("///") || l.starts_with("#[") {
            start = prev;
            continue;
        }
        if !l.ends_with(']') {
            break;
        }
        // The last line of a multi-line attribute: walk back to its `#[`.
        let close = prev + src[prev..start].rfind(']').unwrap_or(0);
        let mut depth = 0i32;
        let mut open = None;
        for j in (0..=close).rev() {
            if mask[j] {
                match b[j] {
                    b']' | b')' | b'}' => depth += 1,
                    b'[' | b'(' | b'{' => {
                        depth -= 1;
                        if depth == 0 {
                            open = Some(j);
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
        match open {
            Some(o) if o > 0 && b[o - 1] == b'#' && src[line_start(src, o)..o - 1].trim().is_empty() => start = line_start(src, o),
            _ => break,
        }
    }
    start
}

/// Whether the item after `at` (past its other attributes and comments) is a `static` or a `const`
/// value, which can go on after a `}` (`S { a: 1 }.build();`) and so ends only at its `;`.
fn ends_at_semicolon(src: &str, mask: &[bool], mut at: usize) -> bool {
    loop {
        at = skip_ws(src, at);
        if src[at..].starts_with("#[") {
            at = close_of(src.as_bytes(), mask, at + 1);
        } else if src[at..].starts_with("//") {
            at = src[at..].find('\n').map_or(src.len(), |p| at + p);
        } else {
            break;
        }
    }
    let words: Vec<&str> = src[at..]
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty() && !matches!(*w, "pub" | "crate" | "super" | "in"))
        .take(2)
        .collect();
    match words.as_slice() {
        ["static", ..] => true,
        ["const", next, ..] => !matches!(*next, "fn" | "unsafe" | "async" | "extern"),
        _ => false,
    }
}

/// Whether an attribute (`#[…]`, whitespace removed) compiles its item only for tests:
/// `#[cfg(test)]`, or `#[cfg(all(…))]` with `test` among its conditions.
fn is_test_cfg(attr: &str) -> bool {
    if attr == "#[cfg(test)]" {
        return true;
    }
    let Some(list) = attr.strip_prefix("#[cfg(all(").and_then(|r| r.strip_suffix("))]")) else { return false };
    let (mut depth, mut from) = (0i32, 0);
    let mut parts = Vec::new();
    for (i, c) in list.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(&list[from..i]);
                from = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&list[from..]);
    parts.contains(&"test")
}

/// One `#[cfg(test)]` item of a file, with the doc comments and attributes right above it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TestItem {
    start: usize,
    end: usize,
    /// The inline modules it sits in, outermost first (`mod a { mod b { … } }` → `a`, `b`).
    module: Vec<String>,
    /// Which module of that path it sits in, when a file has several (`#[cfg(unix)] mod imp`,
    /// `#[cfg(windows)] mod imp`): 0 for the first.
    nth: usize,
}

/// The `#[cfg(test)]` items of `src` that are items of a module, at any indentation: of the file
/// itself or of an inline `mod` in it. One inside a function, an `impl`, a struct or a macro (a
/// test-only field, method or hook call) belongs to that code and stays with it.
fn test_items(src: &str) -> Vec<TestItem> {
    let mask = code_mask(src);
    let b = src.as_bytes();
    let mods = inline_mods(src, &mask);
    let paths: Vec<String> = mods.iter().map(|(open, _, name)| module_key(&mods, *open, name)).collect();
    let mut items = Vec::new();
    let (mut line_at, mut skip_to) = (0, 0);
    // The bracket depth at `scanned`, which only moves forward.
    let (mut depth, mut scanned) = (0usize, 0);
    for line in src.split_inclusive('\n') {
        let at = line_at;
        line_at += line.len();
        let hash = at + (line.len() - line.trim_start().len());
        if at < skip_to || hash >= b.len() || !mask[hash] || !src[hash..].starts_with("#[cfg") {
            continue;
        }
        let attr_end = close_of(b, &mask, hash + 1);
        let squeezed: String = src[hash..attr_end].chars().filter(|c| !c.is_whitespace()).collect();
        if !is_test_cfg(&squeezed) {
            continue;
        }
        for j in scanned..hash {
            if mask[j] {
                match b[j] {
                    b'(' | b'[' | b'{' => depth += 1,
                    b')' | b']' | b'}' => depth = depth.saturating_sub(1),
                    _ => {}
                }
            }
        }
        scanned = hash;
        let around: Vec<usize> = (0..mods.len()).filter(|k| mods[*k].0 < hash && hash < mods[*k].1).collect();
        if around.len() != depth {
            continue;
        }
        // Walk to the item's end: a `;` at depth 0, or the `}` closing its body (and a `;` after it).
        let semicolon_only = ends_at_semicolon(src, &mask, attr_end);
        let mut d = 0i32;
        let mut i = attr_end;
        let mut end = src.len();
        while i < b.len() {
            if mask[i] {
                match b[i] {
                    b'(' | b'[' | b'{' => d += 1,
                    b')' | b']' => d -= 1,
                    b'}' => {
                        d -= 1;
                        if d == 0 && !semicolon_only {
                            let j = i + 1 + b[i + 1..].iter().take_while(|c| c.is_ascii_whitespace() && **c != b'\n').count();
                            end = if b.get(j) == Some(&b';') { j + 1 } else { i + 1 };
                            break;
                        }
                        // The `}` of the module the item sits in: it had no body of its own.
                        if d < 0 {
                            end = i;
                            break;
                        }
                    }
                    b';' if d == 0 => {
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
        let (module, nth) = match around.last() {
            Some(&inner) => (around.iter().map(|k| mods[*k].2.clone()).collect(), (0..inner).filter(|k| paths[*k] == paths[inner]).count()),
            None => (Vec::new(), 0),
        };
        items.push(TestItem { start: attrs_above(src, &mask, at).max(skip_to), end, module, nth });
        skip_to = end;
    }
    items
}

/// `src` split into its non-test code and its `#[cfg(test)]` items. An item inside an inline
/// module comes wrapped in that module (`mod a {` … `}`), so its tests keep their module path.
pub fn split(src: &str) -> (String, String) {
    let (mut code, mut tests, mut at) = (String::new(), String::new(), 0);
    for it in test_items(src) {
        code.push_str(&src[at..it.start]);
        for m in &it.module {
            tests.push_str(&format!("mod {m} {{\n"));
        }
        tests.push_str(&src[it.start..it.end]);
        if !it.module.is_empty() {
            if !tests.ends_with('\n') {
                tests.push('\n');
            }
            tests.push_str(&"}\n".repeat(it.module.len()));
        }
        at = it.end;
    }
    code.push_str(&src[at..]);
    (code, tests)
}

/// The top-level `#[cfg(test)]` items of `src` (those of the file itself, not of an inline module).
fn top_level_tests(src: &str) -> String {
    test_items(src).iter().filter(|it| it.module.is_empty()).map(|it| &src[it.start..it.end]).collect()
}

/// `base_code` (a file's non-test code on the base) with the `#[cfg(test)]` items of `head` put
/// back: a top-level item at the end, one of an inline module at the end of the same module of the
/// base code. Also returns the modules (`a::b`) the base code does not have; their items are left out.
fn splice(base_code: &str, head: &str) -> (String, Vec<String>) {
    let mask = code_mask(base_code);
    let mods = inline_mods(base_code, &mask);
    let paths: Vec<String> = mods.iter().map(|(open, _, name)| module_key(&mods, *open, name)).collect();
    let mut inserts: BTreeMap<usize, String> = BTreeMap::new();
    let mut tail = String::new();
    let mut missing = Vec::new();
    for it in test_items(head) {
        let text = &head[it.start..it.end];
        if it.module.is_empty() {
            tail.push_str(text);
            continue;
        }
        let path = it.module.join("::");
        let Some(k) = (0..mods.len()).filter(|k| paths[*k] == path).nth(it.nth) else {
            if !missing.contains(&path) {
                missing.push(path);
            }
            continue;
        };
        // Before the line of the module's closing `}`, or right before the `}` when code shares it.
        let close = mods[k].1 - 1;
        let ls = line_start(base_code, close);
        let (pos, lead) = if base_code[ls..close].trim().is_empty() { (ls, "") } else { (close, "\n") };
        let slot = inserts.entry(pos).or_insert_with(|| lead.to_string());
        slot.push_str(text);
        if !slot.ends_with('\n') {
            slot.push('\n');
        }
    }
    let mut out = base_code.to_string();
    for (pos, text) in inserts.iter().rev() {
        out.insert_str(*pos, text);
    }
    if !tail.is_empty() {
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&tail);
    }
    (out, missing)
}

/// `src` without the whitespace outside literals and comments: a reformat is not a code change.
fn normalized(src: &str) -> Vec<u8> {
    let mask = code_mask(src);
    src.bytes().zip(mask).filter(|(c, code)| !(*code && c.is_ascii_whitespace())).map(|(c, _)| c).collect()
}

/// The inline `mod name { … }` blocks of `src`: (body start, body end, name).
fn inline_mods(src: &str, mask: &[bool]) -> Vec<(usize, usize, String)> {
    let mut v = Vec::new();
    let mut i = 0;
    while let Some(at) = find_word(src, mask, i, "mod") {
        i = at + 3;
        let n = skip_ws(src, i);
        let name = ident_at(src, n);
        let open = skip_ws(src, n + name.len());
        if !name.is_empty() && src.as_bytes().get(open) == Some(&b'{') {
            v.push((open, close_of(src.as_bytes(), mask, open), name.to_string()));
        }
    }
    v
}

/// `name` with the inline modules around `at`: `a::b::name`.
fn module_key(mods: &[(usize, usize, String)], at: usize, name: &str) -> String {
    mods.iter().filter(|(s, e, _)| *s < at && at < *e).map(|(_, _, n)| n.as_str()).chain([name]).collect::<Vec<_>>().join("::")
}

/// The name of the `macro_rules!` last defined before `at`.
fn enclosing_macro(src: &str, mask: &[bool], at: usize) -> Option<String> {
    let mut found = None;
    let mut i = 0;
    while let Some(m) = find_word(src, mask, i, "macro_rules").filter(|m| *m < at) {
        i = m + 1;
        let bang = skip_ws(src, m + "macro_rules".len());
        if src.as_bytes().get(bang) == Some(&b'!') {
            found = Some(ident_at(src, skip_ws(src, bang + 1)).to_string());
        }
    }
    found.filter(|n| !n.is_empty())
}

/// The `#[test]` functions of `src` (also `#[tokio::test]` and the like, and those inside
/// `proptest!`): `mod::path::name` within the file → text, attributes included, with whitespace
/// removed. A `#[test] fn $name` inside a `macro_rules!` gives one test per call of that macro,
/// named by the call's first identifier; its text includes the macro's.
pub fn test_fns(src: &str) -> BTreeMap<String, String> {
    let mask = code_mask(src);
    let b = src.as_bytes();
    let mods = inline_mods(src, &mask);
    let squeeze = |s: &str| -> String { s.chars().filter(|c| !c.is_whitespace()).collect() };
    let mut fns = BTreeMap::new();
    let mut templates: BTreeMap<String, String> = BTreeMap::new();
    let mut i = 0;
    while let Some(p) = src[i..].find("#[") {
        let at = i + p;
        i = at + 2;
        if !mask[at] {
            continue;
        }
        let attr_end = close_of(b, &mask, at + 1);
        let attr = &src[at + 2..attr_end.saturating_sub(1).max(at + 2)];
        let attr_name = attr.split(['(', ' ']).next().unwrap_or_default();
        if attr_name != "test" && !attr_name.ends_with("::test") {
            continue;
        }
        let Some(f) = find_word(src, &mask, attr_end, "fn") else { break };
        let n = skip_ws(src, f + 2);
        let name = if b.get(n) == Some(&b'$') { format!("${}", ident_at(src, n + 1)) } else { ident_at(src, n).to_string() };
        let Some(open) = (f..b.len()).find(|j| mask[*j] && b[*j] == b'{') else { break };
        let close = close_of(b, &mask, open);
        let ls = line_start(src, at);
        let start = if src[ls..at].trim().is_empty() { attrs_above(src, &mask, ls) } else { at };
        let text = squeeze(&src[start..close]);
        if name.starts_with('$') {
            if let Some(m) = enclosing_macro(src, &mask, at) {
                templates.entry(m).or_default().push_str(&text);
            }
        } else if !name.is_empty() {
            fns.insert(module_key(&mods, at, &name), text);
        }
        i = close;
    }
    for (m, template) in &templates {
        let mut j = 0;
        while let Some(at) = find_word(src, &mask, j, m) {
            j = at + m.len();
            if b.get(j) != Some(&b'!') || src[..at].trim_end().ends_with("macro_rules!") {
                continue;
            }
            let open = skip_ws(src, j + 1);
            if !matches!(b.get(open), Some(b'(' | b'[' | b'{')) {
                continue;
            }
            let close = close_of(b, &mask, open);
            let first = ident_at(src, skip_ws(src, open + 1));
            if !first.is_empty() {
                fns.insert(module_key(&mods, at, first), format!("{}{template}", squeeze(&src[at..close])));
            }
            j = close;
        }
    }
    fns
}

/// The tests in `head` that are new or changed against `base`, by `mod::path::name` in the file.
pub fn changed_tests(base: &str, head: &str) -> Vec<String> {
    let old = test_fns(base);
    test_fns(head).into_iter().filter(|(n, body)| old.get(n) != Some(body)).map(|(n, _)| n).collect()
}

/// A test's outcome from the output lines of one test binary: `test <path> ... ok|FAILED|ignored`.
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

/// A file's bytes at `rev`, unchanged (a test fixture may be binary), or `None` when it has no such
/// file. Any other git failure is an error.
fn show_bytes(root: &Path, rev: &str, path: &str) -> Result<Option<Vec<u8>>, String> {
    let spec = format!("{rev}:{path}");
    let exists = Command::new("git").current_dir(root).args(["cat-file", "-e", &spec]).output().map_err(|e| format!("git: {e}"))?;
    if !exists.status.success() {
        return Ok(None);
    }
    git_bytes(root, &["cat-file", "blob", &spec]).map(Some)
}

fn text(path: &str, bytes: Vec<u8>) -> Result<String, String> {
    String::from_utf8(bytes).map_err(|_| format!("{path} is not UTF-8"))
}

/// Files that are neither code nor tests: a change to them alone is not a fix to prove.
fn is_doc(path: &str) -> bool {
    path.ends_with(".md") || path.starts_with("docs/") || path.ends_with(".txt") || path.starts_with("fragments/")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Base,
    Head,
}

/// Reads a file of the base or the head commit: `None` when that commit has no such file.
type Reader<'a> = &'a dyn Fn(Side, &str) -> Result<Option<Vec<u8>>, String>;

/// Whether `src` declares `mod name;` in its code.
fn declares_mod(src: &str, name: &str) -> bool {
    let mask = code_mask(src);
    let mut i = 0;
    while let Some(at) = find_word(src, &mask, i, "mod") {
        i = at + 3;
        let n = skip_ws(src, i);
        if ident_at(src, n) == name && src.as_bytes().get(skip_ws(src, n + name.len())) == Some(&b';') {
            return true;
        }
    }
    false
}

/// Whether `path` is test code as a whole on `side`: a test path, or a module file its parent
/// declares only for tests (`#[cfg(test)] mod x;`), or a module below such a file.
fn is_test_file(read: Reader, side: Side, path: &str, depth: usize) -> Result<bool, String> {
    if is_test_path(path) {
        return Ok(true);
    }
    if !path.ends_with(".rs") || depth > 8 {
        return Ok(false);
    }
    let (dir, file) = path.rsplit_once('/').unwrap_or(("", path));
    if matches!(file, "lib.rs" | "main.rs" | "build.rs") {
        return Ok(false);
    }
    let (name, parent_dir) = if file == "mod.rs" {
        let (pd, n) = dir.rsplit_once('/').unwrap_or(("", dir));
        (n, pd)
    } else {
        (file.trim_end_matches(".rs"), dir)
    };
    if name.is_empty() {
        return Ok(false);
    }
    let join = |f: &str| if parent_dir.is_empty() { f.to_string() } else { format!("{parent_dir}/{f}") };
    let mut parents = vec![join("mod.rs"), join("lib.rs"), join("main.rs")];
    if !parent_dir.is_empty() {
        parents.push(format!("{parent_dir}.rs"));
    }
    for parent in parents.iter().filter(|p| *p != path) {
        let Some(Ok(src)) = read(side, parent)?.map(String::from_utf8) else { continue };
        if declares_mod(&top_level_tests(&src), name) {
            return Ok(true);
        }
        if declares_mod(&split(&src).0, name) {
            return is_test_file(read, side, parent, depth + 1);
        }
    }
    Ok(false)
}

/// One changed path from `git diff --name-status`. A copy counts as an added file.
#[derive(Debug, Clone)]
struct Change {
    status: char,
    old: Option<String>,
    new: String,
}

fn parse_diff(raw: &[u8]) -> Result<Vec<Change>, String> {
    let s = std::str::from_utf8(raw).map_err(|_| "a changed path is not UTF-8".to_string())?;
    let mut fields = s.split('\0').filter(|f| !f.is_empty());
    let mut v = Vec::new();
    while let Some(st) = fields.next() {
        let status = st.chars().next().unwrap_or('M');
        let a = fields.next().ok_or_else(|| format!("git diff: no path after {st}"))?.to_string();
        v.push(match status {
            'R' => Change { status, old: Some(a), new: fields.next().ok_or_else(|| format!("git diff: no new path after {st}"))?.to_string() },
            'C' => Change { status: 'A', old: None, new: fields.next().ok_or_else(|| format!("git diff: no new path after {st}"))?.to_string() },
            'A' => Change { status, old: None, new: a },
            _ => Change { status, old: Some(a.clone()), new: a },
        });
    }
    Ok(v)
}

/// What the pull request changes, and what the base tree gets.
#[derive(Default, Debug)]
struct Plan {
    code_changed: bool,
    /// Files written into (`Some`) or removed from (`None`) the base tree.
    writes: Vec<(String, Option<Vec<u8>>)>,
    /// (file, test) of every new or changed test that can run on the base tree.
    tests: Vec<(String, String)>,
    /// (file, test) of new or changed tests that cannot: their code is not on the base.
    unrunnable: Vec<(String, String)>,
    notes: Vec<String>,
}

fn plan(changes: &[Change], read: Reader) -> Result<Plan, String> {
    let need = |side: Side, path: &str| -> Result<Vec<u8>, String> {
        read(side, path)?.ok_or_else(|| format!("{path} is missing from the {} commit", if side == Side::Base { "base" } else { "head" }))
    };
    let mut p = Plan::default();
    for c in changes {
        let deleted = c.status == 'D';
        let moved_from = c.old.as_deref().filter(|o| c.status == 'R' && *o != c.new);
        let old_test = match &c.old {
            Some(o) => is_test_file(read, Side::Base, o, 0)?,
            None => false,
        };
        let new_test = if deleted { old_test } else { is_test_file(read, Side::Head, &c.new, 0)? };
        let base = c.old.as_deref().map(|o| need(Side::Base, o)).transpose()?;
        let head = if deleted { None } else { Some(need(Side::Head, &c.new)?) };
        // A test file that moved leaves the base tree; product code that moved is a code change.
        if let Some(o) = moved_from {
            if old_test {
                p.writes.push((o.to_string(), None));
            } else {
                p.code_changed |= !is_doc(o);
            }
        }
        if new_test {
            if c.new.ends_with(".rs") {
                let base_text = match (&c.old, base) {
                    (Some(o), Some(b)) => {
                        let t = text(o, b)?;
                        if old_test { t } else { split(&t).1 }
                    }
                    _ => String::new(),
                };
                let head_text = head.clone().map(|h| text(&c.new, h)).transpose()?.unwrap_or_default();
                p.tests.extend(changed_tests(&base_text, &head_text).into_iter().map(|t| (c.new.clone(), t)));
            }
            p.writes.push((c.new.clone(), head));
            continue;
        }
        if !c.new.ends_with(".rs") {
            p.code_changed |= !is_doc(&c.new);
            continue;
        }
        let head_src = head.map(|h| text(&c.new, h)).transpose()?.unwrap_or_default();
        let base_src = match (&c.old, base) {
            (Some(o), Some(b)) => Some(text(o, b)?),
            _ => None,
        };
        // Base code for these tests exists only when the file was there and was not a test file.
        let has_base_code = base_src.is_some() && !old_test;
        let (base_code, base_tests) = match base_src {
            Some(s) if !old_test => split(&s),
            Some(s) => (String::new(), s),
            None => Default::default(),
        };
        let (head_code, head_tests) = split(&head_src);
        p.code_changed |= normalized(&base_code) != normalized(&head_code);
        let mut changed = changed_tests(&base_tests, &head_tests);
        if has_base_code && base_tests != head_tests && !deleted {
            let (spliced, missing) = splice(&base_code, &head_src);
            for m in &missing {
                let (lost, kept) = changed.into_iter().partition::<Vec<_>, _>(|t| t.starts_with(&format!("{m}::")));
                changed = kept;
                if !lost.is_empty() {
                    p.notes.push(format!("{}: the base has no module {m}; its tests ({}) are not run on the base", c.new, lost.join(", ")));
                    p.unrunnable.extend(lost.into_iter().map(|t| (c.new.clone(), t)));
                }
            }
            p.writes.push((c.old.clone().unwrap_or_else(|| c.new.clone()), Some(spliced.into_bytes())));
        }
        if has_base_code && moved_from.is_none() {
            p.tests.extend(changed.into_iter().map(|t| (c.new.clone(), t)));
        } else if !changed.is_empty() {
            let why = match moved_from {
                Some(o) if has_base_code => format!("moved from {o}"),
                _ => "new code the base does not have".to_string(),
            };
            p.notes.push(format!("{}: {why}; its tests ({}) are not run on the base", c.new, changed.join(", ")));
            p.unrunnable.extend(changed.into_iter().map(|t| (c.new.clone(), t)));
        }
    }
    Ok(p)
}

/// A workspace package: its name, its directory relative to the workspace, whether it has a
/// library target of any kind, and its binaries as (name, source path in the package). `bins_known`
/// is false when some binary's source lies outside the package directory and so is not listed.
struct Package {
    name: String,
    dir: String,
    has_lib: bool,
    bins: Vec<(String, String)>,
    bins_known: bool,
}

fn lib_kind(k: &Value) -> bool {
    matches!(k.as_str(), Some("lib" | "rlib" | "dylib" | "cdylib" | "staticlib" | "proc-macro"))
}

/// The workspace packages, deepest directory first.
fn packages(md: &Value, root: &Path) -> Vec<Package> {
    let mut v: Vec<Package> = md["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let dir = Path::new(p["manifest_path"].as_str()?).parent()?;
            let dir = dir.strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/");
            let has_lib = p["targets"].as_array().into_iter().flatten().any(|t| t["kind"].as_array().into_iter().flatten().any(lib_kind));
            let targets = p["targets"].as_array()?;
            let bin_count = targets.iter().filter(|t| t["kind"][0] == "bin").count();
            let bins: Vec<(String, String)> = targets
                .iter()
                .filter(|t| t["kind"][0] == "bin")
                .filter_map(|t| {
                    let src = Path::new(t["src_path"].as_str()?).strip_prefix(root.join(&dir)).ok()?;
                    Some((t["name"].as_str()?.to_string(), src.to_string_lossy().replace('\\', "/")))
                })
                .collect();
            let bins_known = bins.len() == bin_count;
            Some(Package { name: p["name"].as_str()?.to_string(), dir, has_lib, bins, bins_known })
        })
        .collect();
    v.sort_by_key(|p| std::cmp::Reverse(p.dir.len()));
    v
}

fn package_of<'a>(pkgs: &'a [Package], file: &str) -> Option<&'a Package> {
    pkgs.iter().find(|p| p.dir.is_empty() || file.starts_with(&format!("{}/", p.dir)))
}

/// The module path of a file below a crate root directory (`a/b.rs`, `a/b/mod.rs` → `a::b`).
fn module_path(rest: &[&str]) -> String {
    let mut parts = rest.to_vec();
    if let Some(last) = parts.pop() {
        let stem = last.trim_end_matches(".rs");
        if stem != "mod" && !(parts.is_empty() && matches!(stem, "lib" | "main")) {
            parts.push(stem);
        }
    }
    parts.join("::")
}

/// The test binary a file of a package belongs to, as `cargo test` target flags, and the file's
/// module path in it. Each binary runs on its own, so the same test path in two binaries stays two
/// results.
pub fn target_of(rel: &str, has_lib: bool) -> Option<(String, String)> {
    let parts: Vec<&str> = rel.split('/').collect();
    let stem = |f: &str| f.trim_end_matches(".rs").to_string();
    Some(match parts.as_slice() {
        ["tests", file] => (format!("--test {}", stem(file)), String::new()),
        ["tests", dir, rest @ ..] => (format!("--test {dir}"), module_path(rest)),
        ["src", "main.rs"] => ("--bins".to_string(), String::new()),
        ["src", "bin", file] => (format!("--bin {}", stem(file)), String::new()),
        ["src", "bin", dir, rest @ ..] => (format!("--bin {dir}"), module_path(rest)),
        ["src", rest @ ..] => ((if has_lib { "--lib" } else { "--bins" }).to_string(), module_path(rest)),
        _ => return None,
    })
}

/// One run of one test binary: a `cargo test` run, or a test executable launched directly from a
/// shared build (its outcomes, and the build's own result when it has one).
#[derive(Default)]
struct Run {
    outcomes: BTreeMap<String, Outcome>,
    built: bool,
    success: bool,
    errors: Vec<String>,
    /// The build's error lines by package name (`""` when no package is named).
    error_packages: BTreeMap<String, Vec<String>>,
    /// Tests that took the test process down (counted as failed).
    crashed: Vec<String>,
}

/// The package a Cargo package ID names: `path+file:///…/name#1.0.0`, or `…/dir#name@1.0.0`.
fn package_name_of(id: &str) -> &str {
    let Some((dir, frag)) = id.rsplit_once('#') else { return id };
    match frag.split_once('@') {
        Some((name, _)) => name,
        None => dir.rsplit('/').next().unwrap_or(dir),
    }
}

fn cargo_output(c: &mut Command, mut artifact: impl FnMut(Value)) -> Result<Run, String> {
    let out = c.output().map_err(|e| format!("{}: {e}", crate::shown(c)))?;
    let mut run = Run { success: out.status.success(), ..Run::default() };
    let mut test_output = String::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let msg = if line.starts_with("{\"reason\":") { serde_json::from_str::<Value>(line).ok() } else { None };
        let Some(v) = msg else {
            test_output.push_str(line);
            test_output.push('\n');
            continue;
        };
        match v["reason"].as_str() {
            Some("compiler-artifact") if v["executable"].is_string() => artifact(v),
            Some("build-finished") => run.built = v["success"].as_bool() == Some(true),
            Some("compiler-message") if v["message"]["level"] == "error" => {
                let name = package_name_of(v["package_id"].as_str().unwrap_or_default()).to_string();
                let lines = v["message"]["rendered"].as_str().unwrap_or_default().lines().map(str::to_string);
                run.error_packages.entry(name).or_default().extend(lines);
            }
            _ => {}
        }
    }
    if !run.built && run.error_packages.is_empty() {
        let lines = String::from_utf8_lossy(&out.stderr).lines().filter(|l| l.starts_with("error")).map(str::to_string).collect();
        run.error_packages.insert(String::new(), lines);
    }
    // Each package keeps its own first 40 lines, so one package's errors cannot push out another's.
    for lines in run.error_packages.values_mut() {
        lines.truncate(40);
    }
    run.errors = run.error_packages.values().flatten().cloned().collect();
    run.outcomes = outcomes(&test_output);
    Ok(run)
}

struct TestBinary {
    exe: PathBuf,
    cwd: PathBuf,
}

struct WorkspaceBuild {
    binaries: BTreeMap<(String, String), TestBinary>,
    /// The build's error lines by package name, as printed once after the build.
    error_packages: BTreeMap<String, Vec<String>>,
}

impl WorkspaceBuild {
    fn command() -> Command {
        let mut cmd = Command::new(env!("CARGO"));
        cmd.args(["build", "--workspace", "--profile", "test", "--tests", "--keep-going", "--message-format=json"]);
        cmd
    }

    /// The errors that concern one package, plus the build's unattributed ones (such as a failure
    /// that reported no diagnostics), so a target's report names its own package's errors.
    fn errors_of(&self, pkg: &str) -> Vec<String> {
        self.error_packages.get(pkg).into_iter().chain(self.error_packages.get("")).flatten().cloned().collect()
    }

    fn build(dir: &Path, target: &Path, which: &str) -> Result<Self, String> {
        let mut cmd = Self::command();
        cmd.current_dir(dir).env("CARGO_TARGET_DIR", target);
        println!("$ ({which}) {}", crate::shown(&cmd));
        let mut artifacts = Vec::new();
        let mut run = cargo_output(&mut cmd, |m| artifacts.push(m))?;
        if !run.success && run.errors.is_empty() {
            run.error_packages.insert(String::new(), vec![format!("workspace test build on {which} failed without diagnostics")]);
        }
        if !run.success {
            println!("  {which} build errors, by package:");
            for (name, lines) in &run.error_packages {
                println!("    {}:", if name.is_empty() { "(no package)" } else { name.as_str() });
                for l in lines {
                    println!("      {l}");
                }
            }
        }
        let mut binaries = BTreeMap::new();
        if !artifacts.is_empty() {
            let md = crate::metadata_at(dir)?;
            let apps: BTreeSet<_> = artifacts
                .iter()
                .filter(|m| m["profile"]["test"] == false && m["target"]["kind"][0] == "bin")
                .filter_map(|m| Some((m["package_id"].as_str()?, m["target"]["name"].as_str()?)))
                .collect();
            for m in artifacts.iter().filter(|m| m["profile"]["test"] == true) {
                let Some(pkg) = md["packages"].as_array().into_iter().flatten().find(|p| p["id"] == m["package_id"]) else { continue };
                let Some(name) = pkg["name"].as_str() else { continue };
                let Some(target) = m["target"]["name"].as_str() else { continue };
                if m["target"]["kind"][0] == "test" && !run.success {
                    let id = pkg["id"].as_str().ok_or("no package ID")?;
                    let mut bins = pkg["targets"].as_array().into_iter().flatten().filter(|t| t["kind"][0] == "bin");
                    if !bins.all(|bin| bin["name"].as_str().is_some_and(|bin| apps.contains(&(id, bin)))) {
                        continue;
                    }
                }
                let sel = match m["target"]["kind"][0].as_str() {
                    Some("bin") => format!("--bin {target}"),
                    Some("test") => format!("--test {target}"),
                    _ if lib_kind(&m["target"]["kind"][0]) => "--lib".into(),
                    _ => continue,
                };
                let Some(exe) = m["executable"].as_str() else { continue };
                let Some(cwd) = m["manifest_path"].as_str().and_then(|p| Path::new(p).parent()) else { continue };
                let binary = TestBinary { exe: exe.into(), cwd: cwd.into() };
                if binaries.insert((name.to_string(), sel.clone()), binary).is_some() {
                    return Err(format!("multiple test executables for {name} {sel}"));
                }
            }
        }
        Ok(Self { binaries, error_packages: run.error_packages })
    }
}

struct TestBuild<'a> {
    dir: &'a Path,
    target: &'a Path,
    which: &'a str,
    workspace: Option<WorkspaceBuild>,
}

impl<'a> TestBuild<'a> {
    fn new(dir: &'a Path, target: &'a Path, which: &'a str, workspace: bool) -> Result<Self, String> {
        let workspace = workspace.then(|| WorkspaceBuild::build(dir, target, which)).transpose()?;
        Ok(Self { dir, target, which, workspace })
    }

    fn run(&self, key: &(String, String), tests: &BTreeSet<String>) -> Result<Run, String> {
        let (pkg, sel) = key;
        let which = self.which;
        println!("$ ({which}) {pkg} {sel} --exact {}", tests.iter().cloned().collect::<Vec<_>>().join(" "));
        let test_once = |names: &[&String]| {
            if let Some(build) = &self.workspace {
                let Some(TestBinary { exe, cwd }) = build.binaries.get(key) else {
                    let mut errors = build.errors_of(pkg);
                    errors.push(format!("no test executable for {pkg} {sel}"));
                    return Ok(Run { errors, ..Run::default() });
                };
                // Cargo gives a test its package's variables, and reads `[env]`; a directly launched
                // executable gets neither, so xtask's own `CARGO_PKG_*` (it runs under `cargo run`)
                // must not reach it. A test that reads one then fails, and the check does not pass.
                let mut cmd = Command::new(exe);
                for (var, _) in std::env::vars_os().filter(|(var, _)| var.to_string_lossy().starts_with("CARGO_PKG_")) {
                    cmd.env_remove(var);
                }
                let out = cmd
                    .current_dir(cwd)
                    .env("CARGO_TARGET_DIR", self.target)
                    .env("CARGO_MANIFEST_DIR", cwd)
                    .env("CARGO_MANIFEST_PATH", cwd.join("Cargo.toml"))
                    .env("CARGO_PKG_NAME", pkg)
                    .arg("--exact")
                    .args(names)
                    .output()
                    .map_err(|e| format!("{}: {e}", exe.display()))?;
                Ok(Run { built: true, success: out.status.success(), outcomes: outcomes(&String::from_utf8_lossy(&out.stdout)), ..Run::default() })
            } else {
                let mut cmd = Command::new(env!("CARGO"));
                cmd.current_dir(self.dir).env("CARGO_TARGET_DIR", self.target).args(["test", "--message-format=json", "-p", pkg]).args(sel.split(' '));
                cmd.args(["--", "--exact"]).args(names);
                cargo_output(&mut cmd, |_| {})
            }
        };
        run_exact(tests, test_once)
    }
}

fn run_exact(tests: &BTreeSet<String>, test_once: impl Fn(&[&String]) -> Result<Run, String>) -> Result<Run, String> {
    let all: Vec<&String> = tests.iter().collect();
    let mut run = test_once(&all)?;
    if run.built && !run.success {
        for t in all.into_iter().filter(|t| !run.outcomes.contains_key(*t)).collect::<Vec<_>>() {
            let alone = test_once(&[t])?;
            match alone.outcomes.get(t) {
                Some(o) => {
                    run.outcomes.insert(t.clone(), *o);
                }
                None if alone.built && !alone.success => {
                    run.outcomes.insert(t.clone(), Outcome::Failed);
                    run.crashed.push(t.clone());
                }
                None => {}
            }
        }
    }
    Ok(run)
}

/// The temporary worktree of the base tree, removed when this is dropped (also on an early
/// return). An interrupted run leaves it behind; the next run prunes and replaces it.
struct Worktree<'a> {
    root: &'a Path,
    path: PathBuf,
}

impl Drop for Worktree<'_> {
    fn drop(&mut self) {
        if let Err(e) = git(self.root, &["worktree", "remove", "--force", &self.path.to_string_lossy()]) {
            eprintln!("red-check: {e}; deleting {} instead", self.path.display());
            if let Err(e) = std::fs::remove_dir_all(&self.path).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) }) {
                eprintln!("red-check: deleting {} failed: {e}", self.path.display());
            }
            if let Err(e) = git(self.root, &["worktree", "prune"]) {
                eprintln!("red-check: {e}");
            }
        }
    }
}

/// The parsed command line.
#[derive(Debug, PartialEq, Eq)]
struct Args {
    base: String,
    dry: bool,
    share_target: bool,
}

const USAGE: &str = "usage: cargo xtask red-check [--base REV] [--dry-run] [--share-target]";

fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut a = Args { base: "origin/main".to_string(), dry: false, share_target: false };
    let mut it = args.iter();
    while let Some(x) = it.next() {
        match x.as_str() {
            "--dry-run" => a.dry = true,
            "--share-target" => a.share_target = true,
            "--base" => a.base = it.next().filter(|r| !r.starts_with('-')).ok_or(format!("--base needs a revision; {USAGE}"))?.clone(),
            s => match s.strip_prefix("--base=") {
                Some(r) if !r.is_empty() => a.base = r.to_string(),
                _ => return Err(format!("unknown argument `{s}`; {USAGE}")),
            },
        }
    }
    Ok(a)
}

/// The target directory: `CARGO_TARGET_DIR` (relative to `cwd`, as Cargo reads it, since the
/// base tree builds from another directory), else the checkout's `target/`.
fn target_dir(env: Option<PathBuf>, cwd: &Path, root: &Path) -> PathBuf {
    match env {
        Some(p) if p.as_os_str().is_empty() => root.join("target"),
        Some(p) => cwd.join(p),
        None => root.join("target"),
    }
}

/// Fails when the checkout differs from `HEAD`: the head run tests the checkout, the plan `HEAD`.
fn ensure_clean(root: &Path) -> Result<(), String> {
    let status = git(root, &["status", "--porcelain", "--untracked-files=all"])?;
    let dirty: Vec<&str> = status.lines().filter(|l| !l.starts_with("??") || l.ends_with(".rs")).collect();
    if dirty.is_empty() {
        return Ok(());
    }
    Err(format!(
        "the checkout differs from HEAD ({}{}); the head run would test those changes, so commit or stash them first",
        dirty.iter().take(3).map(|l| l.trim()).collect::<Vec<_>>().join(", "),
        if dirty.len() > 3 { ", …" } else { "" }
    ))
}

/// `cargo xtask red-check`: the exit status is the verdict's, or 3 when the check itself fails.
pub fn main(args: &[String]) -> ExitCode {
    match run(args) {
        Ok(None) => ExitCode::SUCCESS,
        Ok(Some((v, why))) => {
            let line = format!("red-check: {}: {why}", v.word());
            if v.exit_code() == 0 {
                println!("{line}");
            } else {
                eprintln!("{line}");
            }
            ExitCode::from(v.exit_code())
        }
        Err(e) => {
            eprintln!("red-check: error: {e}");
            ExitCode::from(TOOL_ERROR)
        }
    }
}

fn cargo_may_use_runner(dir: &Path, home: Option<PathBuf>, mut keys: impl Iterator<Item = std::ffi::OsString>) -> bool {
    if keys.any(|key| {
        let key = key.to_string_lossy().to_ascii_uppercase();
        key.starts_with("CARGO_TARGET_") && key.ends_with("_RUNNER")
    }) {
        return true;
    }
    if home.as_ref().is_some_and(|p| p.is_relative()) {
        return true;
    }
    dir.ancestors().map(|d| d.join(".cargo")).chain(home).any(|dir| {
        ["config", "config.toml"].iter().any(|file| match std::fs::read_to_string(dir.join(file)) {
            // `[env]` applies only when Cargo launches a test, and `runner` or `include` can change how
            // it is launched; a directly launched test would miss either, so such a config keeps Cargo's run.
            Ok(config) => ["runner", "include", "\\", "[env]"].iter().any(|key| config.contains(key)),
            Err(e) => e.kind() != std::io::ErrorKind::NotFound,
        })
    })
}

fn cargo_targets_and_config_stable(changes: &[Change]) -> bool {
    for change in changes {
        for path in change.old.iter().chain([&change.new]) {
            let path = Path::new(path);
            if path.ends_with("Cargo.toml") || path.ends_with(".cargo/config") || path.ends_with(".cargo/config.toml") {
                return false;
            }
            if change.status != 'M' && (path.ends_with("src/main.rs") || path.ancestors().any(|p| p.ends_with("src/bin"))) {
                return false;
            }
        }
    }
    true
}

/// Whether every library and binary of the workspace is a test target. `cargo build --tests` builds
/// only the targets whose `test` flag is on, so a target with it off has no executable to run in
/// the shared build, though `cargo test -p P --lib` (or `--bin N`) would still test it.
fn every_target_is_tested(md: &Value) -> bool {
    md["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["source"].is_null())
        .flat_map(|p| p["targets"].as_array().into_iter().flatten())
        .filter(|t| t["kind"].as_array().into_iter().flatten().any(|k| k.as_str() == Some("bin") || lib_kind(k)))
        .all(|t| t["test"] == true)
}

fn independent_binaries(md: &Value) -> bool {
    let mut names = BTreeSet::new();
    md["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|p| p["targets"].as_array().into_iter().flatten())
        .filter(|t| t["kind"][0] == "bin")
        .all(|bin| bin["required-features"].as_array().is_none_or(Vec::is_empty) && bin["name"].as_str().is_some_and(|name| names.insert(name.to_lowercase())))
}

#[derive(Default)]
struct TestRuns {
    workspace: bool,
    runs: BTreeMap<(String, String), BTreeSet<String>>,
    not_run: Vec<String>,
}

fn test_runs(workspace_allowed: bool, pkgs: &[Package], tests: &[(String, String)]) -> TestRuns {
    let mut plan = TestRuns::default();
    let mut targets = Vec::new();
    for (file, test) in tests {
        let found = package_of(pkgs, file).and_then(|pkg| {
            let rel = if pkg.dir.is_empty() { file.as_str() } else { &file[pkg.dir.len() + 1..] };
            let (sel, module) = target_of(rel, pkg.has_lib)?;
            let path = if module.is_empty() { test.clone() } else { format!("{module}::{test}") };
            Some((pkg, rel, sel, path))
        });
        if let Some(target) = found {
            targets.push(target);
        } else {
            plan.not_run.push(format!("{file}: {test}"));
        }
    }
    // A `--bins` test is split into one run per binary, which is right only when the module is in
    // the binary that runs it: a module file of a package with several binaries, or a package whose
    // binaries are not all listed, cannot be split, so such a run stays per package.
    let unsplittable = |rel: &str, pkg: &Package, sel: &str| sel == "--bins" && (!pkg.bins_known || (pkg.bins.len() > 1 && rel != "src/main.rs"));
    if workspace_allowed && let Some((first, ..)) = targets.first() {
        plan.workspace = targets.iter().any(|(pkg, ..)| pkg.name != first.name)
            && targets.iter().any(|(_, _, sel, _)| sel.starts_with("--test "))
            && !targets.iter().any(|(pkg, rel, sel, _)| unsplittable(*rel, *pkg, sel.as_str()));
    }
    for (pkg, rel, sel, path) in targets {
        if plan.workspace && sel == "--bins" {
            let mut bins = pkg.bins.iter().filter(|(_, src)| rel != "src/main.rs" || src == rel).peekable();
            if bins.peek().is_none() {
                plan.not_run.push(format!("{}: {path}", pkg.name));
            }
            for (name, _) in bins {
                plan.runs.entry((pkg.name.clone(), format!("--bin {name}"))).or_default().insert(path.clone());
            }
        } else {
            plan.runs.entry((pkg.name.clone(), sel)).or_default().insert(path);
        }
    }
    plan
}

/// Runs in the checkout the command is started from (its `HEAD` is the change to check): the
/// verdict and its reason. `None` for a dry run.
fn run(args: &[String]) -> Result<Option<(Verdict, String)>, String> {
    let a = parse_args(args)?;
    let top = PathBuf::from(git(Path::new("."), &["rev-parse", "--show-toplevel"])?.trim());
    let root = top.as_path();
    let rev = a.base.as_str();
    let head = git(root, &["rev-parse", "HEAD"])?.trim().to_string();
    let base = git(root, &["merge-base", rev, &head])?.trim().to_string();
    println!("red-check: base {} (merge-base of {rev} and HEAD), head {}", &base[..9.min(base.len())], &head[..9.min(head.len())]);
    let changes = parse_diff(&git_bytes(root, &["diff", "-M", "--name-status", "-z", &base, &head])?)?;
    let read = |side: Side, path: &str| show_bytes(root, if side == Side::Base { &base } else { &head }, path);
    let p = plan(&changes, &read)?;
    for n in &p.notes {
        println!("  note: {n}");
    }
    if !p.code_changed {
        return Ok(Some((Verdict::Skipped, "the change touches only tests and docs, so there is no fix to prove".into())));
    }
    if p.tests.is_empty() {
        return Ok(Some(if p.unrunnable.is_empty() {
            (Verdict::NotProven, "the change adds or changes no test; a bug fix should come with one that fails without it".into())
        } else {
            (Verdict::Inconclusive, "the new or changed tests need code the base does not have, so none of them can run there; a reviewer should judge".into())
        }));
    }
    println!("  new or changed tests:");
    for (f, t) in &p.tests {
        println!("    {f}: {t}");
    }
    let md = crate::metadata()?;
    let pkgs = packages(&md, root);
    let tree_parent = root.join("target").join("red-check");
    let cargo_home = std::env::var_os("CARGO_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).or_else(|| std::env::home_dir().map(|p| p.join(".cargo")));
    let workspace_allowed = a.share_target
        && cargo_targets_and_config_stable(&changes)
        && independent_binaries(&md)
        && every_target_is_tested(&md)
        && !cargo_may_use_runner(&tree_parent, cargo_home, std::env::vars_os().map(|(key, _)| key));
    let TestRuns { workspace, runs, mut not_run } = test_runs(workspace_allowed, &pkgs, &p.tests);
    for test in &not_run {
        println!("  note: {test} is in no test binary this check runs");
    }
    not_run.extend(p.unrunnable.iter().map(|(f, t)| format!("{f}: {t}")));
    if a.dry {
        if workspace {
            println!("  would build each tree with: {}", crate::shown(&WorkspaceBuild::command()));
        }
        for ((pkg, sel), tests) in &runs {
            let names = tests.iter().cloned().collect::<Vec<_>>().join(" ");
            if workspace {
                println!("  would run: {pkg} {sel} --exact {names}");
            } else {
                println!("  would run: cargo test -p {pkg} {sel} -- --exact {names}");
            }
        }
        return Ok(None);
    }
    if runs.is_empty() {
        return Ok(Some((Verdict::Inconclusive, "none of the new or changed tests is in a test binary this check runs; a reviewer should judge".into())));
    }
    ensure_clean(root)?;

    // The head first, in the checkout's own target directory: a failure on the base counts only
    // for a test that passes here.
    let target =
        target_dir(std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from), &std::env::current_dir().map_err(|e| format!("current directory: {e}"))?, root);
    let head_build = TestBuild::new(root, &target, "head", workspace)?;
    let mut on_head: BTreeMap<&(String, String), Run> = BTreeMap::new();
    for (key, tests) in &runs {
        let r = head_build.run(key, tests)?;
        if !r.built {
            println!("  {} {}: the tests do not build on HEAD; errors:", key.0, key.1);
            for l in &r.errors {
                println!("    {l}");
            }
            return Err(format!("the tests of {} {} do not build on HEAD, so nothing can be compared", key.0, key.1));
        }
        on_head.insert(key, r);
    }

    // Inside the checkout's own (ignored) `target/`, so the checkout's Cargo configuration applies.
    let path = tree_parent.join(&base[..12.min(base.len())]);
    git(root, &["worktree", "prune"])?;
    if path.exists() {
        if let Err(e) = git(root, &["worktree", "remove", "--force", &path.to_string_lossy()]) {
            eprintln!("red-check: {e}");
        }
        if path.exists() {
            std::fs::remove_dir_all(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        git(root, &["worktree", "prune"])?;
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
            None => match std::fs::remove_file(&dest) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("{}: {e}", dest.display())),
                _ => {}
            },
        }
    }

    // Cargo names a workspace crate's artifacts by its path relative to the workspace root, which
    // the worktree shares with the checkout, so in one target directory the base tree's build
    // replaces the head's, and a later build in the checkout takes it as up to date (its sources
    // are older) and tests the code without the fix. So the base tree builds in a directory of its
    // own unless `--share-target` says nothing builds in this one afterwards (a CI job): then it
    // reuses the head's dependency artifacts instead of building every dependency again.
    let base_target = if a.share_target { target.clone() } else { target.join("red-check-base") };
    let base_build = TestBuild::new(&tree.path, &base_target, "base tree", workspace)?;
    let mut results: Vec<(String, Outcome)> = Vec::new();
    let mut built = true;
    for (key, tests) in &runs {
        let (pkg, sel) = key;
        let r = base_build.run(key, tests)?;
        if !r.built {
            built = false;
            println!("  {pkg} {sel}: the tests do not build on the base tree; errors:");
            for l in &r.errors {
                println!("    {l}");
            }
        }
        for t in &r.crashed {
            println!("  note: {pkg} {sel}: {t} took its test process down on the base tree, which counts as a failure");
        }
        let head = on_head.get(key);
        for t in tests {
            let o = r.outcomes.get(t).copied().unwrap_or(Outcome::NotRun);
            let judged = judge(o, head.and_then(|h| h.outcomes.get(t)).copied());
            if judged != o {
                println!("  note: {pkg} {sel}: {t} fails on the base but did not pass on the head, so it proves nothing");
            }
            results.push((format!("{pkg} {sel}: {t}"), judged));
        }
    }
    drop(tree);
    results.extend(not_run.into_iter().map(|t| (t, Outcome::NotRun)));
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
    let outcomes: Vec<Outcome> = results.iter().map(|(_, o)| *o).collect();
    let count = |o: Outcome| outcomes.iter().filter(|x| **x == o).count();
    let v = verdict(true, &outcomes, built);
    let why = match v {
        Verdict::Proven => "at least one new or changed test passes on HEAD and fails without the fix".to_string(),
        Verdict::Inconclusive if !built => {
            "the new tests do not build without the fix; a reviewer should judge whether they would catch the bug (a build error is not the asserted behaviour)"
                .to_string()
        }
        Verdict::Inconclusive => format!(
            "of {} new or changed tests, {} passed without the fix, {} did not run (or failed on HEAD too) and {} are ignored; a reviewer should judge",
            outcomes.len(),
            count(Outcome::Passed),
            count(Outcome::NotRun),
            count(Outcome::Ignored)
        ),
        _ => format!(
            "every new or changed test that ran passes without the fix ({} passed, {} ignored), so none of them shows the bug",
            count(Outcome::Passed),
            count(Outcome::Ignored)
        ),
    };
    Ok(Some((v, why)))
}

/// The base `RED_CHECK=true cargo xtask ci --affected` checks the change against, set on the one test
/// leg that runs red-check; unset, the gate runs none.
static GATE_BASE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Run red-check after this process's tests, against `sha`.
pub fn set_gate_base(sha: &str) {
    let _ = GATE_BASE.set(sha.to_string());
}

/// How red-check's result counts in the CI gate.
#[derive(Debug, PartialEq)]
pub enum Gate {
    /// Proven or skipped: passes.
    Pass,
    /// Not proven: fails the gate.
    Fail(String),
    /// Inconclusive, or the check itself failed: passes with a warning for a reviewer.
    Warn { title: &'static str, why: String },
}

/// Only "not proven" fails the gate. "Inconclusive" (a test that needs the fix to compile, a test
/// that did not run) and a check that could not run are for a reviewer to judge, so they warn.
pub fn gate_result(r: Result<Option<(Verdict, String)>, String>) -> Gate {
    match r {
        Ok(None) | Ok(Some((Verdict::Proven | Verdict::Skipped, _))) => Gate::Pass,
        Ok(Some((Verdict::NotProven, why))) => Gate::Fail(format!("red-check: not proven: {why}")),
        Ok(Some((Verdict::Inconclusive, why))) => {
            Gate::Warn { title: "Red check inconclusive", why: format!("{why}. A reviewer judges whether the new tests catch the bug") }
        }
        Err(e) => Gate::Warn { title: "Red check could not run", why: format!("{e}. See the gate log") },
    }
}

/// The gate's red-check, after the tests, when `set_gate_base` named a base: Ok when it passes or
/// only warns, Err when it proved none. The base tree builds in the tests' target directory
/// (`--share-target`), so nothing may build there afterwards.
pub fn gate() -> Option<Result<(), String>> {
    let base = GATE_BASE.get()?;
    println!("\nred-check: the new or changed tests must fail without the fix (docs/testing.md)");
    let r = run(&["--base".into(), base.clone(), "--share-target".into()]);
    if let Ok(Some((v, why))) = &r {
        println!("red-check: {}: {why}", v.word());
    }
    Some(match gate_result(r) {
        Gate::Pass => Ok(()),
        Gate::Fail(e) => Err(e),
        Gate::Warn { title, why } => {
            if std::env::var_os("GITHUB_ACTIONS").is_some() {
                println!("::warning title={title}::{}", why.replace('%', "%25").replace('\r', "%0D").replace('\n', "%0A"));
            } else {
                eprintln!("warning: {title}: {why}");
            }
            Ok(())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_not_proven_fails_the_gate() {
        let v = |v: Verdict| gate_result(Ok(Some((v, "why".into()))));
        assert_eq!(v(Verdict::Proven), Gate::Pass);
        assert_eq!(v(Verdict::Skipped), Gate::Pass);
        assert!(matches!(v(Verdict::NotProven), Gate::Fail(_)));
        // a test that needs the fix to compile, and a check that could not run, are for a reviewer
        assert!(matches!(v(Verdict::Inconclusive), Gate::Warn { .. }));
        assert!(matches!(gate_result(Err("git: bad revision".into())), Gate::Warn { .. }));
    }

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
    fn a_test_module_nested_in_an_inline_module_is_test_code_and_keeps_its_path() {
        let src = "pub mod sha {\n    pub fn hex() -> u8 {\n        1\n    }\n\n    #[cfg(test)]\n    mod tests {\n        #[test]\n        fn known() {\n            assert_eq!(super::hex(), 1);\n        }\n    }\n}\n";
        let (code, tests) = split(src);
        assert!(code.contains("pub fn hex") && !code.contains("mod tests") && code.trim_end().ends_with('}'), "{code}");
        assert_eq!(test_fns(&tests).keys().collect::<Vec<_>>(), ["sha::tests::known"]);

        // A fix to the module's code plus a changed test: the test changes, and on the base it goes
        // back into the same module, after the base's code.
        let head = src.replace("        1\n", "        2\n").replace("hex(), 1", "hex(), 2");
        assert_eq!(changed_tests(&tests, &split(&head).1), ["sha::tests::known"]);
        let (spliced, missing) = splice(&code, &head);
        assert!(missing.is_empty());
        assert_eq!(spliced, src.replace("hex(), 1", "hex(), 2"), "the base code with the head's test module in place");
    }

    #[test]
    fn indented_cfg_test_items_count_at_any_depth_of_modules_and_only_there() {
        let src = "mod a {\n  mod b {\n\t\t#[cfg(all(windows, test))]\n\t\tfn hook() {}\n\n\t\t#[cfg(test)]\n\t\tmod tests {\n\t\t\t#[test]\n\t\t\tfn deep() {}\n\t\t}\n  }\n}\n\npub struct S {\n    #[cfg(test)]\n    pub hits: u32,\n}\n\nimpl S {\n    #[cfg(test)]\n    pub(crate) fn probe(&self) {}\n\n    pub fn go(&self) {\n        #[cfg(test)]\n        self.probe();\n    }\n}\n";
        let items = test_items(src);
        assert_eq!(items.len(), 2, "{items:?}");
        assert!(items.iter().all(|it| it.module == ["a", "b"]));
        let (code, tests) = split(src);
        assert!(!code.contains("hook") && !code.contains("deep"), "{code}");
        assert!(code.contains("pub hits") && code.contains("fn probe") && code.contains("self.probe()"), "a field, a method and a statement stay: {code}");
        assert_eq!(test_fns(&tests).keys().collect::<Vec<_>>(), ["a::b::tests::deep"]);
        assert_eq!(format!("{code}{}", items.iter().map(|it| &src[it.start..it.end]).collect::<String>()).len(), src.len(), "nothing lost or doubled");
        let (spliced, missing) = splice(&code, src);
        assert!(missing.is_empty());
        assert_eq!(normalized(&spliced), normalized(src), "each item back in module a::b: {spliced}");
    }

    #[test]
    fn a_nested_test_module_goes_to_the_same_one_of_same_named_modules() {
        let src = "#[cfg(unix)]\nmod imp {\n    pub fn f() {}\n    #[cfg(test)]\n    mod tests {\n        #[test]\n        fn u() {}\n    }\n}\n#[cfg(windows)]\nmod imp {\n    pub fn f() {}\n    #[cfg(test)]\n    mod tests {\n        #[test]\n        fn w() {}\n    }\n}\n";
        let (code, _) = split(src);
        assert_eq!(splice(&code, src), (src.to_string(), vec![]));
    }

    #[test]
    fn tests_in_a_module_the_base_does_not_have_cannot_run_there() {
        let base = "pub fn a() {}\n";
        let head = "pub fn a() {}\n\nmod fresh {\n    #[cfg(test)]\n    mod tests {\n        #[test]\n        fn f() {}\n    }\n}\n";
        let read = commits(vec![("c/src/lib.rs", base)], vec![("c/src/lib.rs", head)]);
        let p = plan(&[change('M', Some("c/src/lib.rs"), "c/src/lib.rs")], &read).unwrap();
        assert!(p.code_changed && p.tests.is_empty(), "{p:?}");
        assert_eq!(p.unrunnable, [("c/src/lib.rs".to_string(), "fresh::tests::f".to_string())]);
        assert_eq!(written(&p, "c/src/lib.rs"), Some(Some(base.as_bytes())), "the base keeps its code and gets no orphaned module");
    }

    #[test]
    fn a_relative_target_dir_is_taken_from_the_current_directory() {
        let (cwd, root) = (Path::new("/w/sub"), Path::new("/w"));
        assert_eq!(target_dir(Some("t/custom".into()), cwd, root), Path::new("/w/sub/t/custom"));
        assert_eq!(target_dir(Some("/abs".into()), cwd, root), Path::new("/abs"));
        assert_eq!(target_dir(None, cwd, root), Path::new("/w/target"));
    }

    #[test]
    fn a_static_test_item_ends_at_its_semicolon_and_takes_multi_line_attributes_but_not_inner_ones() {
        let src = "pub fn a() {}\n#![allow(dead_code)]\n#[allow(\n    unused,\n)]\n#[cfg(test)]\nstatic X: S = S { a: 1 }.build();\npub fn b() {}\n";
        let (code, tests) = split(src);
        assert!(code.contains("#![allow(dead_code)]") && code.contains("pub fn b") && !code.contains("build"), "{code}");
        assert!(tests.starts_with("#[allow(") && tests.contains(".build();"), "{tests}");
    }

    #[test]
    fn a_test_is_changed_when_new_or_its_text_differs_not_when_reformatted() {
        let (_, base) = split(FILE);
        assert_eq!(test_fns(&base).keys().collect::<Vec<_>>(), ["tests::takes_everything", "tests::waits"]);
        let reformatted = base.replace("assert_eq!(take(&m), [1]);", "assert_eq!(\n            take(&m),\n            [1]\n        );");
        assert!(changed_tests(&base, &reformatted).is_empty());
        let head = base.replace("[1]);", "[1, 2]);").replace("mod tests {", "mod tests {\n    #[test]\n    fn added() {}\n");
        assert_eq!(changed_tests(&base, &head), ["tests::added", "tests::takes_everything"]);
    }

    #[test]
    fn same_named_tests_in_one_file_are_told_apart_by_their_module() {
        let base = "mod a {\n    #[test]\n    fn empty() { assert!(true); }\n}\nmod b {\n    #[test]\n    fn empty() { assert!(true); }\n}\n";
        assert_eq!(test_fns(base).len(), 2);
        let head = base.replacen("assert!(true)", "assert!(false)", 1);
        assert_eq!(changed_tests(base, &head), ["a::empty"]);
    }

    #[test]
    fn a_change_to_a_tests_attributes_alone_changes_it() {
        let base = "#[test]\n#[ignore = \"flaky\"]\nfn a() {}\n\n#[test]\n#[should_panic(expected = \"x\")]\nfn b() {}\n";
        let head = base.replace("#[ignore = \"flaky\"]\n", "").replace("expected = \"x\"", "expected = \"y\"");
        assert_eq!(changed_tests(base, &head), ["a", "b"]);
        let above = base.replace("#[test]\n#[ignore", "#[ignore = \"slow\"]\n#[test]\n#[ignore");
        assert_eq!(changed_tests(base, &above), ["a"]);
    }

    #[test]
    fn a_comment_or_literal_cannot_name_a_test() {
        let src = "#[test]\n// the fn under test\nfn real() { let _ = ('\\'', '\"'); }\n\n#[test]\nfn next() {}\n";
        assert_eq!(test_fns(src).keys().collect::<Vec<_>>(), ["next", "real"]);
        let mask = code_mask("'\\'' x");
        assert_eq!(mask, [false, false, false, false, true, true], "the escaped quote does not end the literal");
    }

    #[test]
    fn tests_a_macro_generates_are_named_by_each_call() {
        let base = "macro_rules! check {\n    ($name:ident, $v:literal) => {\n        #[test]\n        fn $name() { assert!($v > 0); }\n    };\n}\n\ncheck!(one, 1);\ncheck!(two, 2);\n";
        assert_eq!(test_fns(base).keys().collect::<Vec<_>>(), ["one", "two"]);
        assert_eq!(changed_tests(base, &format!("{base}check!(three, 3);\n")), ["three"]);
        assert_eq!(changed_tests(base, &base.replace("2);", "20);")), ["two"]);
        assert_eq!(changed_tests(base, &base.replace("> 0", ">= 1")), ["one", "two"], "a change to the macro changes every test it makes");
    }

    /// A reader over two in-memory commits.
    type Files = Vec<(&'static str, &'static str)>;

    fn commits(base: Files, head: Files) -> impl Fn(Side, &str) -> Result<Option<Vec<u8>>, String> {
        move |side, path| {
            let files = if side == Side::Base { &base } else { &head };
            Ok(files.iter().find(|(p, _)| *p == path).map(|(_, t)| t.as_bytes().to_vec()))
        }
    }

    fn change(status: char, old: Option<&str>, new: &str) -> Change {
        Change { status, old: old.map(str::to_string), new: new.to_string() }
    }

    fn written<'a>(p: &'a Plan, path: &str) -> Option<Option<&'a [u8]>> {
        p.writes.iter().find(|(f, _)| f == path).map(|(_, c)| c.as_deref())
    }

    #[test]
    fn a_new_test_module_file_goes_to_the_base_tree_and_is_not_a_code_change() {
        let lib = "pub fn a() {}\n";
        let lib_head = "pub fn a() {}\n\n#[cfg(test)]\nmod a_tests;\n";
        let tests = "#[test]\nfn a_works() { super::a(); }\n";
        let read = commits(vec![("c/src/lib.rs", lib)], vec![("c/src/lib.rs", lib_head), ("c/src/a_tests.rs", tests)]);
        let p = plan(&[change('M', Some("c/src/lib.rs"), "c/src/lib.rs"), change('A', None, "c/src/a_tests.rs")], &read).unwrap();
        assert!(!p.code_changed, "adding the first test module is not a code change");
        assert_eq!(written(&p, "c/src/a_tests.rs"), Some(Some(tests.as_bytes())));
        assert!(written(&p, "c/src/lib.rs").is_some_and(|c| c.is_some_and(|c| c.ends_with(b"mod a_tests;\n"))));
        assert_eq!(p.tests, [("c/src/a_tests.rs".to_string(), "a_works".to_string())]);

        // An edit to an existing test module file, and to a module below it, is a test edit.
        let sub_parent = "#[test]\nfn a_works() {}\nmod sub;\n";
        let read = commits(
            vec![("c/src/lib.rs", lib_head), ("c/src/a_tests.rs", sub_parent), ("c/src/a_tests/sub.rs", "")],
            vec![("c/src/lib.rs", lib_head), ("c/src/a_tests.rs", sub_parent), ("c/src/a_tests/sub.rs", "#[test]\nfn deep() {}\n")],
        );
        let p = plan(&[change('M', Some("c/src/a_tests/sub.rs"), "c/src/a_tests/sub.rs")], &read).unwrap();
        assert!(!p.code_changed);
        assert_eq!(p.tests, [("c/src/a_tests/sub.rs".to_string(), "deep".to_string())]);
    }

    #[test]
    fn renames_to_and_from_test_paths() {
        // Product code moved to a test path: the base keeps its file, and the move is a code change.
        let read = commits(vec![("c/src/old.rs", "pub fn f() {}\n")], vec![("c/tests/it/f.rs", "#[test]\nfn t() {}\n")]);
        let p = plan(&[change('R', Some("c/src/old.rs"), "c/tests/it/f.rs")], &read).unwrap();
        assert!(p.code_changed);
        assert_eq!(written(&p, "c/src/old.rs"), None, "the base's source file stays");
        assert!(written(&p, "c/tests/it/f.rs").is_some_and(|c| c.is_some()));

        // A test file moved to a product path: it leaves the base tree, and its tests need code
        // the base does not have.
        let read =
            commits(vec![("c/src/tests.rs", "#[test]\nfn t() {}\n")], vec![("c/src/f.rs", "pub fn f() {}\n#[cfg(test)]\nmod t {\n#[test]\nfn t2() {}\n}\n")]);
        let p = plan(&[change('R', Some("c/src/tests.rs"), "c/src/f.rs")], &read).unwrap();
        assert!(p.code_changed);
        assert_eq!(written(&p, "c/src/tests.rs"), Some(None));
        assert!(p.tests.is_empty() && p.unrunnable == [("c/src/f.rs".to_string(), "t::t2".to_string())], "{p:?}");

        // A .rs file renamed to a doc is a code change.
        let read = commits(vec![("c/src/a.rs", "pub fn a() {}\n")], vec![("docs/a.md", "a\n")]);
        assert!(plan(&[change('R', Some("c/src/a.rs"), "docs/a.md")], &read).unwrap().code_changed);
    }

    #[test]
    fn tests_in_a_new_source_file_cannot_run_on_the_base() {
        let read = commits(vec![], vec![("c/src/new.rs", "pub fn n() {}\n#[cfg(test)]\nmod tests {\n#[test]\nfn n_works() {}\n}\n")]);
        let p = plan(&[change('A', None, "c/src/new.rs")], &read).unwrap();
        assert!(p.code_changed && p.tests.is_empty());
        assert_eq!(p.unrunnable, [("c/src/new.rs".to_string(), "tests::n_works".to_string())]);
    }

    #[test]
    fn test_paths_are_files_under_a_tests_directory_or_named_tests() {
        assert!(is_test_path("crates/time/tests/it/main.rs") && is_test_path("crates/engine/src/tests/track.rs") && is_test_path("crates/a/src/tests.rs"));
        assert!(!is_test_path("crates/engine/src/tests_util.rs") && !is_test_path("crates/time/src/lib.rs") && !is_test_path("tests"));
    }

    #[test]
    fn runner_settings_cover_both_tree_ancestors_and_cargo_home() {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().join("checkout/target/red-check");
        let home = temp.path().join("home");
        let configured = |keys: &[&str]| cargo_may_use_runner(&parent, Some(home.clone()), keys.iter().map(Into::into));
        assert!(configured(&["CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER"]));
        for (file, config) in [
            (home.join("config"), "[target.'cfg(unix)']\nrunner=['env','READY=1']"),
            (temp.path().join(".cargo/config.toml"), r#"include = ["tools.toml"]"#),
            (parent.join(".cargo/config"), r#"target.host."\x72unner" = "wrapper""#),
            (temp.path().join(".cargo/config"), "[env]\nREADY = '1'"),
        ] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, config).unwrap();
            assert!(configured(&[]));
            std::fs::remove_file(file).unwrap();
        }
    }

    #[test]
    fn the_checkouts_own_cargo_config_keeps_the_shared_build_on() {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().join("checkout/target/red-check");
        let cargo_dir = temp.path().join("checkout/.cargo");
        std::fs::create_dir_all(&cargo_dir).unwrap();
        std::fs::write(cargo_dir.join("config.toml"), include_str!("../../.cargo/config.toml")).unwrap();
        assert!(!cargo_may_use_runner(&parent, None, std::iter::empty()));
        assert!(cargo_may_use_runner(&parent, None, std::iter::once("CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER".into())));
    }

    #[test]
    fn a_target_cargo_skips_in_the_shared_build_leaves_it_off() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        std::fs::write(dir.join("lib.rs"), "").unwrap();
        let manifest = |extra: &str| format!("[package]\nname='one'\nversion='0.1.0'\n[lib]\npath='lib.rs'\n{extra}");
        std::fs::write(dir.join("Cargo.toml"), manifest("")).unwrap();
        assert!(every_target_is_tested(&crate::metadata_at(dir).unwrap()));
        std::fs::write(dir.join("Cargo.toml"), manifest("test=false")).unwrap();
        assert!(!every_target_is_tested(&crate::metadata_at(dir).unwrap()));
    }

    #[test]
    fn a_module_test_of_several_binaries_or_unlisted_binaries_runs_per_package() {
        let package = |name: &str, bins: &[&str], bins_known: bool| Package {
            name: name.into(),
            dir: name.into(),
            has_lib: false,
            bins: bins.iter().map(|b| (b.to_string(), format!("src/bin/{b}.rs"))).collect(),
            bins_known,
        };
        let pkgs = [package("two", &["a", "b"], true), package("lib", &[], true)];
        let tests = [("lib/tests/it.rs", "t"), ("two/src/helpers.rs", "t")].map(|(f, t)| (f.to_string(), t.to_string()));
        let shared = test_runs(true, &pkgs, &tests);
        assert!(!shared.workspace && shared.runs.contains_key(&("two".into(), "--bins".into())));
        let one_bin = [package("two", &["a"], true), package("lib", &[], true)];
        assert!(test_runs(true, &one_bin, &tests).workspace);
        let unlisted = [package("two", &["a"], false), package("lib", &[], true)];
        assert!(!test_runs(true, &unlisted, &tests).workspace);
    }

    #[test]
    fn a_binary_outside_its_package_directory_is_not_listed_as_known() {
        let md = serde_json::json!({ "packages": [{
            "name": "one",
            "manifest_path": "/ws/one/Cargo.toml",
            "targets": [
                { "kind": ["bin"], "name": "a", "src_path": "/ws/one/src/main.rs" },
                { "kind": ["bin"], "name": "b", "src_path": "/ws/elsewhere/b.rs" }
            ]
        }] });
        let pkgs = packages(&md, Path::new("/ws"));
        assert_eq!(pkgs.len(), 1);
        assert!(!pkgs[0].bins_known);
        assert_eq!(pkgs[0].bins, vec![("a".to_string(), "src/main.rs".to_string())]);
    }

    #[cfg(unix)]
    #[test]
    fn cargo_runner_wraps_the_initial_run_and_crash_retries() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        std::fs::create_dir(dir.join(".cargo")).unwrap();
        std::fs::write(dir.join(".cargo/config.toml"), "[target.'cfg(unix)']\nrunner=['env','RED_CHECK_WRAPPED=yes']").unwrap();
        std::fs::write(dir.join("Cargo.toml"), "[package]\nname='app'\nversion='0.1.0'\n[lib]\npath='lib.rs'").unwrap();
        std::fs::write(
            dir.join("lib.rs"),
            r#"
            #[test] fn first() { check() }
            #[test] fn second() { check() }
            fn check() {
                assert_eq!(std::env::var("RED_CHECK_WRAPPED").unwrap(), "yes");
                if std::env::args().count() > 3 {
                    std::process::exit(7);
                }
            }
            "#,
        )
        .unwrap();
        let target = dir.join("target");
        let workspace = !cargo_may_use_runner(dir, None, std::iter::empty());
        let build = TestBuild::new(dir, &target, "head", workspace).unwrap();
        let run = build.run(&("app".into(), "--lib".into()), &["first".into(), "second".into()].into()).unwrap();
        assert!(!run.success);
        assert_eq!(run.outcomes, BTreeMap::from([("first".into(), Outcome::Passed), ("second".into(), Outcome::Passed)]));
    }

    #[test]
    fn target_and_config_changes_keep_cargo_selection_on_both_trees() {
        assert!(cargo_targets_and_config_stable(&[change('M', Some("cli/src/main.rs"), "cli/src/main.rs"), change('A', None, "cli/tests/it.rs")]));
        for file in ["cli/Cargo.toml", ".cargo/config.toml", ".cargo/config", "cli/src/main.rs", "cli/src/bin/tool.rs"] {
            assert!(!cargo_targets_and_config_stable(&[change('R', Some(file), "moved")]));
        }
        assert!(!cargo_targets_and_config_stable(&[change('M', Some("cli/Cargo.toml"), "cli/Cargo.toml")]));
    }

    #[test]
    fn workspace_requires_unique_unconditional_apps_even_outside_the_selection() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        std::fs::write(dir.join("Cargo.toml"), "[workspace]\nmembers=['one','two','other']\nresolver='2'").unwrap();
        let app = |pkg: &str, bin: &str, features: &str| {
            let root = dir.join(pkg);
            std::fs::create_dir_all(root.join("src")).unwrap();
            std::fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
            let manifest = format!("[package]\nname='{pkg}'\nversion='0.1.0'\n[features]\nextra=[]\n[[bin]]\nname='{bin}'\npath='src/main.rs'\n{features}");
            std::fs::write(root.join("Cargo.toml"), manifest).unwrap();
        };
        let eligible = || independent_binaries(&crate::metadata_at(dir).unwrap());
        app("one", "tool", "");
        app("two", "second", "");
        app("other", "third", "");
        assert!(eligible());
        app("other", "tool", "");
        assert!(!eligible());
        app("other", "third", "required-features=['extra']");
        assert!(!eligible());
    }

    #[test]
    fn workspace_build_is_for_cross_package_integration_checks_in_ci() {
        let pkgs = ["a", "b"].map(|name| Package {
            name: name.into(),
            dir: name.into(),
            has_lib: true,
            bins: vec![("app".into(), "src/main.rs".into()), ("other".into(), "src/bin/other.rs".into())],
            bins_known: true,
        });
        let tests = ["a/src/lib.rs", "b/src/lib.rs", "b/tests/it.rs", "b/src/main.rs"].map(|file| (file.into(), "same".into()));
        let plan = |shared, files: &[_]| test_runs(shared, &pkgs, files);
        assert!(!plan(true, &tests[..1]).workspace);
        assert!(!plan(true, &tests[..2]).workspace);
        assert!(plan(true, &tests[..3]).workspace);
        let single = plan(true, &tests[1..]);
        let isolated = plan(false, &tests);
        let cross = plan(true, &tests);
        let has = |plan: &TestRuns, sel: &str| plan.runs.contains_key(&("b".into(), sel.into()));
        for package in [single, isolated] {
            assert!(!package.workspace && has(&package, "--bins"));
        }
        assert!(cross.workspace && has(&cross, "--bin app"));
        assert!(!has(&cross, "--bin other"));
    }

    #[test]
    fn shared_build_reuses_gate_binaries_and_keeps_partial_results() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("head");
        let base_dir = temp.path().join("base");
        let target = temp.path().join("target");
        let setup = |dir: &Path, app: &str, integration: &str| {
            let write = |path: &str, src: &str| {
                let path = dir.join(path);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, src).unwrap();
            };
            write(".cargo/config.toml", "[build]\nbuild-dir='../artifacts'");
            write("Cargo.toml", "[workspace]\nmembers=['one','two']\nresolver='2'");
            write("one/Cargo.toml", "[package]\nname='one'\nversion='0.1.0'\nedition='2021'\n[features]\nready=[]");
            write("two/Cargo.toml", "[package]\nname='two'\nversion='0.1.0'\nedition='2021'\n[dependencies]\none={path='../one',features=['ready']}");
            write("one/src/lib.rs", "#[test] fn same() { assert!(cfg!(feature=\"ready\")); }");
            write("one/src/main.rs", app);
            write(
                "one/tests/it.rs",
                r#"
            #[test] fn same() {
                assert_eq!(std::env::current_dir().unwrap(), std::path::Path::new(env!("CARGO_MANIFEST_DIR")));
                assert_eq!(std::env::var("CARGO_PKG_NAME").unwrap(), "one");
            }
            #[test] fn app_succeeds() {
                assert!(std::process::Command::new(env!("CARGO_BIN_EXE_one")).status().unwrap().success());
            }
            #[test] fn same_suffix() { panic!() }
            #[test] fn crash() { std::process::exit(7) }
            #[test] #[ignore] fn slow() {}
        "#,
            );
            write("two/tests/it.rs", integration);
        };
        setup(&dir, "fn main() {} #[test] fn same() { panic!() }", "#[test] fn same() { panic!() }");
        let mut gate = Command::new(env!("CARGO"));
        gate.current_dir(&dir).env("CARGO_TARGET_DIR", &target).args([
            "test",
            "--workspace",
            "--lib",
            "--bins",
            "--tests",
            "--no-run",
            "--message-format=json",
        ]);
        let mut executables = BTreeSet::new();
        let built = cargo_output(&mut gate, |m| {
            if m["profile"]["test"] == true {
                executables.insert(PathBuf::from(m["executable"].as_str().unwrap()));
            }
        })
        .unwrap();
        assert!(built.built, "{:?}", built.errors);
        let head = TestBuild::new(&dir, &target, "head", true).unwrap();
        let actual = head.workspace.as_ref().unwrap().binaries.values().map(|b| b.exe.clone()).collect::<BTreeSet<_>>();
        assert_eq!(actual, executables);
        let same = |build: &TestBuild, pkg: &str, sel: &str| build.run(&(pkg.into(), sel.into()), &BTreeSet::from(["same".into()])).unwrap();
        assert_eq!(same(&head, "one", "--lib").outcomes["same"], Outcome::Passed);
        assert_eq!(same(&head, "one", "--bin one").outcomes["same"], Outcome::Failed);
        assert_eq!(same(&head, "two", "--test it").outcomes["same"], Outcome::Failed);
        let names = ["same", "slow", "missing", "crash"].map(String::from).into();
        let run = head.run(&("one".into(), "--test it".into()), &names).unwrap();
        assert_eq!(run.crashed, ["crash"]);
        assert_eq!(run.outcomes, BTreeMap::from([("same".into(), Outcome::Passed), ("slow".into(), Outcome::Ignored), ("crash".into(), Outcome::Failed)]));
        let app_succeeds =
            |build: &TestBuild| build.run(&("one".into(), "--test it".into()), &BTreeSet::from(["app_succeeds".into()])).unwrap().outcomes["app_succeeds"];
        assert_eq!(app_succeeds(&head), Outcome::Passed);
        setup(&base_dir, "fn main() { std::process::exit(1) }", "compile_error!(\"needs the fix\");");
        let base = TestBuild::new(&base_dir, &target, "base tree", true).unwrap();
        let broken = same(&base, "two", "--test it");
        assert!(!broken.built && broken.errors.iter().any(|e| e.contains("needs the fix")));
        assert_eq!(same(&base, "one", "--test it").outcomes["same"], Outcome::Passed);
        assert_eq!(app_succeeds(&base), Outcome::Failed);
        setup(&base_dir, "#[cfg(not(test))] compile_error!(\"app did not build\"); fn main() {}", "#[test] fn same() {}");
        let missing_app = TestBuild::new(&base_dir, &target, "base tree", true).unwrap();
        let blocked = same(&missing_app, "one", "--test it");
        assert!(!blocked.built && blocked.outcomes.is_empty());
        assert!(blocked.errors.iter().any(|e| e.contains("app did not build")));
        assert_eq!(same(&missing_app, "two", "--test it").outcomes["same"], Outcome::Passed);
    }

    #[test]
    fn each_test_binary_runs_and_is_read_on_its_own() {
        // Two integration test files: the same test path in each is two binaries, two results.
        let (a, b) = (target_of("tests/a.rs", true).unwrap(), target_of("tests/b.rs", true).unwrap());
        assert_ne!(a.0, b.0);
        assert_eq!(a.1, b.1);
        assert_eq!(target_of("tests/it/x/y.rs", true).unwrap(), ("--test it".to_string(), "x::y".to_string()));
        assert_eq!(target_of("src/engine/mod.rs", true).unwrap(), ("--lib".to_string(), "engine".to_string()));
        assert_eq!(target_of("src/x.rs", false).unwrap().0, "--bins");
        let (ok, failed) = (outcomes("test same ... ok\n"), outcomes("test same ... FAILED\n"));
        assert_ne!(ok.get("same"), failed.get("same"));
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
    fn only_a_failure_on_the_base_proves_the_fix_and_a_test_that_did_not_run_leaves_it_open() {
        use Outcome::*;
        assert_eq!(verdict(false, &[Passed], true), Verdict::Skipped);
        assert_eq!(verdict(true, &[], true), Verdict::Inconclusive);
        assert_eq!(verdict(true, &[Passed, Failed], true), Verdict::Proven);
        assert_eq!(verdict(true, &[Passed, Passed, Ignored], true), Verdict::NotProven);
        assert_eq!(verdict(true, &[Passed, NotRun], true), Verdict::Inconclusive);
        assert_eq!(verdict(true, &[NotRun], false), Verdict::Inconclusive);
        assert_eq!(verdict(true, &[NotRun, Ignored], true), Verdict::Inconclusive);
        assert!([Verdict::Proven, Verdict::NotProven, Verdict::Inconclusive].iter().all(|v| v.exit_code() != TOOL_ERROR));
    }

    #[test]
    fn arguments_take_both_base_forms_and_refuse_unknown_flags() {
        let args = |a: &[&str]| parse_args(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(args(&["--base=HEAD~3"]).unwrap(), Args { base: "HEAD~3".into(), dry: false, share_target: false });
        assert_eq!(args(&["--base", "v1", "--dry-run", "--share-target"]).unwrap(), Args { base: "v1".into(), dry: true, share_target: true });
        assert!(args(&["--dryrun"]).is_err() && args(&["--base"]).is_err() && args(&["--base="]).is_err() && args(&["--base", "--dry-run"]).is_err());
    }
}
