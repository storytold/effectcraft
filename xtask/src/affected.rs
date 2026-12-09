//! `cargo xtask ci --affected [--lint|--tests] [--base REV] [--dry-run]`: the CI gates, run only for the crates a
//! change can affect (docs/testing.md).
//!
//! 1. Changed files: everything that differs from the base (default: the merge-base with `main`),
//!    committed, staged, unstaged or untracked.
//! 2. Files map to the workspace package whose directory holds them, and to every package whose
//!    sources point at them with a `../` path (`include_bytes!("../../../assets/fonts/…")`,
//!    `env!("CARGO_MANIFEST_DIR")` + `"/../../docs/effects.md"`, …).
//! 3. Affected = those packages, every package that depends on them (transitively, through
//!    normal and build dependencies) and every package that has one of them as a dev-dependency.
//! 4. Workspace-wide inputs (root `Cargo.toml`, `Cargo.lock`, `.cargo/`, `xtask/`, the toolchain
//!    file, `clippy.toml`, `.config/nextest.toml`, the CI workflow) fall back to the full `cargo xtask ci`.
//!    So does a member's `Cargo.toml`: a feature or dependency edit there can change what Cargo's
//!    feature unification builds for crates that do not depend on the member, with no `Cargo.lock` change.
//! 5. Whether CI builds the tests once for every test leg (`deep_build`): a change that rebuilds a
//!    crate most of the workspace depends on, or the whole workspace, makes every leg recompile for
//!    minutes, so ci.yml's `build (<os>)` job builds a nextest archive once and the legs run from it.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::Leg;

/// A workspace package, as far as change mapping cares.
#[derive(Debug, Clone, Default)]
pub struct Pkg {
    pub name: String,
    /// Package directory relative to the workspace root, `/`-separated, no trailing slash.
    pub dir: String,
    /// Workspace (path) dependencies: (package name, is a dev-dependency).
    pub deps: Vec<(String, bool)>,
    /// Has a library target (`--lib` is valid even when doctests are disabled).
    pub has_lib: bool,
    /// Has a library target with doctests (`cargo test --doc` runs for it).
    pub has_doctests: bool,
    /// Repo paths outside `dir` that the sources read (files or directories).
    pub inputs: Vec<String>,
}

/// Changes to these force the full CI: they can change every crate's build or test policy. A
/// pattern ending in `/*` covers everything under that directory. ci.yml's `full-gate` job lists the
/// same patterns and the workspace members' manifests, so such a pull request runs the sharded full
/// gate (a test keeps the lists equal).
pub const FULL_CI_PATHS: &[(&str, &str)] = &[
    ("Cargo.toml", "workspace Cargo.toml changed"),
    ("Cargo.lock", "Cargo.lock changed"),
    ("rust-toolchain", "toolchain changed"),
    ("rust-toolchain.toml", "toolchain changed"),
    ("clippy.toml", "clippy.toml changed"),
    // Test selection and required runner versions apply to the whole workspace.
    (".config/nextest.toml", "nextest configuration changed"),
    // The gate's runner packages, environment and build settings live here.
    (".github/workflows/ci.yml", "CI workflow changed"),
    (".cargo/*", ".cargo/ changed"),
    ("xtask/*", "xtask changed"),
];

pub fn full_ci_reason(path: &str) -> Option<&'static str> {
    FULL_CI_PATHS
        .iter()
        .find(|(pattern, _)| match pattern.strip_suffix('*') {
            Some(dir) => path.starts_with(dir),
            None => path == *pattern,
        })
        .map(|(_, why)| *why)
}

/// A crate at least this many workspace crates depend on (transitively, through normal and build
/// dependencies) is deep: a change to its library rebuilds most of the workspace on every test leg.
/// Measured on pull-request test legs (December 2026): a change to render (12 dependents) or any crate
/// below it rebuilt for 5.5-8 minutes a leg; one to engine (7), aep or sam2 (8), gpu (4) or ui-egui
/// (3) for 1-2 minutes, which an archive's extra job would not win back.
pub const DEEP_DEPENDENTS: usize = 12;

/// Workspace-wide build inputs: a change rebuilds every crate (a new lockfile also restores an older
/// cache entry), so it builds the tests once too.
pub const DEEP_BUILD_PATHS: &[&str] = &["Cargo.toml", "Cargo.lock", "rust-toolchain", "rust-toolchain.toml", ".cargo/*"];

/// The files of a crate its library build reads, as a bash glob below the crate's directory (`*` also
/// matches `/`): sources, build script and manifest. A change to its tests, benches, examples or docs
/// rebuilds only its own test targets. `deep_build` matches the same files.
#[cfg(test)]
const LIBRARY_FILES: &str = "@(src/*|build.rs|Cargo.toml)";

/// The workspace packages that depend on `name`, transitively through normal and build dependencies.
pub fn dependents(name: &str, pkgs: &[Pkg]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut stack = vec![name.to_string()];
    while let Some(n) = stack.pop() {
        for p in pkgs {
            if !out.contains(&p.name) && p.deps.iter().any(|(d, dev)| !dev && *d == n) {
                out.insert(p.name.clone());
                stack.push(p.name.clone());
            }
        }
    }
    out
}

/// The deep crates (`DEEP_DEPENDENTS`), in directory order.
pub fn deep_crates(pkgs: &[Pkg]) -> Vec<&Pkg> {
    let mut deep: Vec<&Pkg> = pkgs.iter().filter(|p| !p.dir.is_empty() && dependents(&p.name, pkgs).len() >= DEEP_DEPENDENTS).collect();
    deep.sort_by(|a, b| a.dir.cmp(&b.dir));
    deep
}

/// The globs of ci.yml's `deep-build` job (craft-common-actions' changed-paths), which picks the
/// archive build: `DEEP_BUILD_PATHS`, then each deep crate's `LIBRARY_FILES`. A test keeps them equal
/// and prints this list when they differ.
#[cfg(test)]
fn deep_build_paths(pkgs: &[Pkg]) -> Vec<String> {
    DEEP_BUILD_PATHS.iter().map(|p| p.to_string()).chain(deep_crates(pkgs).iter().map(|p| format!("{}/{LIBRARY_FILES}", p.dir))).collect()
}

/// Why CI builds the tests once for this change, or None when each test leg builds its own: the first
/// file that rebuilds the whole workspace or a deep crate's library. The same rule as ci.yml's
/// `deep-build` globs, which also pick the archive for runs no diff describes (the nightly cold build,
/// manual runs).
pub fn deep_build(files: &[String], pkgs: &[Pkg]) -> Option<String> {
    let deep = deep_crates(pkgs);
    files.iter().find_map(|f| {
        if DEEP_BUILD_PATHS.iter().any(|p| p.strip_suffix('*').map_or(f == p, |dir| f.starts_with(dir))) {
            return Some(format!("{f} changed: it rebuilds the workspace"));
        }
        deep.iter().find_map(|p| {
            let rel = f.strip_prefix(p.dir.as_str())?.strip_prefix('/')?;
            (rel.starts_with("src/") || rel == "build.rs" || rel == "Cargo.toml")
                .then(|| format!("{f} changed: {} workspace crates depend on {}", dependents(&p.name, pkgs).len(), crate::short(&p.name)))
        })
    })
}

/// A workspace member's manifest: its features and dependencies are unified across the workspace,
/// so an edit can change how unrelated crates build and behave.
fn member_manifest(path: &str, pkgs: &[Pkg]) -> bool {
    pkgs.iter().any(|p| !p.dir.is_empty() && path.strip_prefix(p.dir.as_str()) == Some("/Cargo.toml"))
}

/// Files the `assets` check looks at (see `assets()` in main.rs).
pub fn is_asset_related(path: &str) -> bool {
    path == "ATTRIBUTION.md" || path.ends_with(".attribution") || crate::is_asset(path)
}

fn under(path: &str, dir: &str) -> bool {
    dir.is_empty() || path == dir || path.strip_prefix(dir).is_some_and(|r| r.starts_with('/'))
}

/// The package whose directory holds `path` (the innermost one).
pub fn owner<'a>(path: &str, pkgs: &'a [Pkg]) -> Option<&'a Pkg> {
    pkgs.iter().filter(|p| !p.dir.is_empty() && under(path, &p.dir)).max_by_key(|p| p.dir.len())
}

/// Packages whose sources read `path` from outside their own directory.
pub fn readers<'a>(path: &'a str, pkgs: &'a [Pkg]) -> impl Iterator<Item = &'a Pkg> + 'a {
    pkgs.iter().filter(move |p| p.inputs.iter().any(|i| under(path, i)))
}

/// `direct` plus everything that depends on it: transitively through normal/build edges, then
/// one hop through dev-dependency edges (a dev-dependent's tests rerun, its dependents don't).
pub fn expand(direct: &BTreeSet<String>, pkgs: &[Pkg]) -> BTreeSet<String> {
    let mut out = direct.clone();
    let mut stack: Vec<String> = direct.iter().cloned().collect();
    while let Some(n) = stack.pop() {
        for p in pkgs {
            if !out.contains(&p.name) && p.deps.iter().any(|(d, dev)| !dev && *d == n) {
                out.insert(p.name.clone());
                stack.push(p.name.clone());
            }
        }
    }
    let dev: Vec<String> = pkgs.iter().filter(|p| p.deps.iter().any(|(d, dev)| *dev && out.contains(d))).map(|p| p.name.clone()).collect();
    out.extend(dev);
    out
}

/// What `ci --affected` will do for a set of changed files.
#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    /// Set when the full CI must run instead.
    pub full: Option<String>,
    /// Packages that hold or read a changed file.
    pub direct: BTreeSet<String>,
    /// `direct` and its dependents: clippy and tests run for these.
    pub affected: BTreeSet<String>,
    /// Whether the assets check runs.
    pub assets: bool,
    /// Changed files no package reads (docs, CI configs, packaging…).
    pub unmapped: Vec<String>,
}

pub fn plan(files: &[String], pkgs: &[Pkg]) -> Plan {
    let mut plan = Plan::default();
    for f in files {
        if let Some(why) = full_ci_reason(f) {
            plan.full = Some(format!("{why} ({f})"));
            return plan;
        }
        if member_manifest(f, pkgs) {
            plan.full = Some(format!("member Cargo.toml changed: features and dependencies unify across the workspace ({f})"));
            return plan;
        }
        plan.assets |= is_asset_related(f);
        let mut hit = false;
        for p in owner(f, pkgs).into_iter().chain(readers(f, pkgs)) {
            plan.direct.insert(p.name.clone());
            hit = true;
        }
        if !hit {
            plan.unmapped.push(f.clone());
        }
    }
    plan.affected = expand(&plan.direct, pkgs);
    plan
}

/// Normalise `base/rel` (both `/`-separated, relative to the repo root). None if it leaves the repo.
pub fn join_rel(base: &str, rel: &str) -> Option<String> {
    let mut parts: Vec<&str> = base.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
    for c in rel.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            c => parts.push(c),
        }
    }
    Some(parts.join("/"))
}

/// The `../…` paths in a line of Rust: the part of each string literal from its first `../`,
/// cut back to a directory when a format placeholder follows (`"{}/../model/fixtures/{n}"`).
pub fn rel_paths(line: &str) -> Vec<String> {
    let mut out = vec![];
    for lit in line.split('"').skip(1).step_by(2) {
        let Some(i) = lit.find("../") else { continue };
        let Some(rest) = lit.get(i..) else { continue };
        let p = match rest.find('{') {
            Some(j) => rest.get(..j).and_then(|s| s.rfind('/').and_then(|k| s.get(..k))).unwrap_or(""),
            None => rest,
        };
        let p = p.trim_end_matches('/');
        if !p.is_empty() {
            out.push(p.to_string());
        }
    }
    out
}

/// Repo paths outside `pkg_dir` that a source file at `file` (both repo-relative) points at.
/// A literal may be relative to the file (`include_bytes!`) or to the manifest dir
/// (`CARGO_MANIFEST_DIR`), so both are tried. Keep existing paths and paths containing a change,
/// including deleted files and directories that no longer exist in the working tree.
pub fn inputs_of(file: &str, pkg_dir: &str, text: &str, known_input: &dyn Fn(&str) -> bool) -> BTreeSet<String> {
    let file_dir = file.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    let mut out = BTreeSet::new();
    for line in text.lines().filter(|l| l.contains("../")) {
        let t = line.trim_start();
        if t.starts_with("//") && !t.starts_with("///") && !t.starts_with("//!") {
            continue;
        }
        for rel in rel_paths(line) {
            for base in [file_dir, pkg_dir] {
                let Some(p) = join_rel(base, &rel) else { continue };
                if p.is_empty() || p == "target" || p.starts_with("target/") || under(&p, pkg_dir) || !known_input(&p) {
                    continue;
                }
                out.insert(p);
            }
        }
    }
    out
}

fn rs_files(dir: &Path, out: &mut Vec<std::path::PathBuf>, depth: u32) {
    if depth > 32 {
        return;
    }
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        let name = e.file_name();
        if p.is_dir() {
            if name != "target" && name != ".git" {
                rs_files(&p, out, depth + 1);
            }
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

fn rel_to(root: &Path, p: &Path) -> String {
    p.strip_prefix(root).unwrap_or(p).components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/")
}

/// Workspace packages (xtask excluded) with their path dependencies and outside inputs.
pub fn packages(root: &Path, md: &Value, changed: &[String]) -> Vec<Pkg> {
    let ws = md["workspace_root"].as_str().map(Path::new).unwrap_or(root);
    let names: BTreeSet<&str> = md["packages"].as_array().into_iter().flatten().filter_map(|p| p["name"].as_str()).collect();
    let mut pkgs = vec![];
    for p in md["packages"].as_array().into_iter().flatten() {
        let Some(name) = p["name"].as_str().filter(|n| *n != "xtask") else { continue };
        let Some(dir) = p["manifest_path"].as_str().and_then(|m| Path::new(m).parent()) else { continue };
        let deps = p["dependencies"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|d| !d["path"].is_null())
            .filter_map(|d| d["name"].as_str().filter(|n| names.contains(n)).map(|n| (n.to_string(), d["kind"] == "dev")))
            .collect();
        let lib_kind = |k: &Value| ["lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro"].iter().any(|l| k == *l);
        let libs: Vec<&Value> = p["targets"].as_array().into_iter().flatten().filter(|t| t["kind"].as_array().into_iter().flatten().any(lib_kind)).collect();
        let has_lib = !libs.is_empty();
        let has_doctests = libs.iter().any(|t| t["doctest"] != false);
        let rel = rel_to(ws, dir);
        let mut files = vec![];
        rs_files(dir, &mut files, 0);
        let known_input = |p: &str| ws.join(p).exists() || changed.iter().any(|f| under(f, p));
        let mut inputs = BTreeSet::new();
        for f in files {
            if let Ok(text) = std::fs::read_to_string(&f) {
                inputs.extend(inputs_of(&rel_to(ws, &f), &rel, &text, &known_input));
            }
        }
        pkgs.push(Pkg { name: name.to_string(), dir: rel, deps, has_lib, has_doctests, inputs: inputs.into_iter().collect() });
    }
    pkgs
}

fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git").arg("-C").arg(root).args(args).output().map_err(|e| format!("git: {e}"))?;
    if !out.status.success() {
        return Err(format!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()));
    }
    String::from_utf8(out.stdout).map_err(|e| format!("git {}: output is not UTF-8; cannot safely map changed paths: {e}", args.join(" ")))
}

/// The base commit: `--base REV` or the merge-base of HEAD with `main` (or `origin/main`).
fn base(root: &Path, rev: Option<&str>) -> Result<(String, String), String> {
    if let Some(r) = rev {
        let sha = git(root, &["rev-parse", "--verify", &format!("{r}^{{commit}}")])?;
        return Ok((sha.trim().to_string(), r.to_string()));
    }
    for m in ["main", "origin/main"] {
        if let Ok(sha) = git(root, &["merge-base", "HEAD", m]) {
            return Ok((sha.trim().to_string(), format!("merge-base with {m}")));
        }
    }
    Err("no merge-base with main or origin/main; pass --base REV".into())
}

/// Committed since `base`, staged, unstaged and untracked files (repo-relative, sorted).
fn changed_files(root: &Path, base: &str) -> Result<Vec<String>, String> {
    let diff = git(root, &["diff", "--name-only", "--no-renames", "-z", base, "--"])?;
    let untracked = git(root, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    // Git otherwise C-quotes Unicode, tabs and newlines. Whitespace is part of the filename.
    let set: BTreeSet<String> = diff.split('\0').chain(untracked.split('\0')).filter(|p| !p.is_empty()).map(str::to_string).collect();
    Ok(set.into_iter().collect())
}

fn short_list(names: &BTreeSet<String>) -> String {
    if names.is_empty() { "none".into() } else { names.iter().map(|n| crate::short(n)).collect::<Vec<_>>().join(", ") }
}

fn first_few(files: &[String]) -> String {
    let mut s = files.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
    if files.len() > 3 {
        s.push_str(&format!(", … (+{})", files.len() - 3));
    }
    s
}

/// One CI step: label, the CI leg that runs it, and the cargo invocation (None = an in-process check).
struct Step {
    label: String,
    leg: Leg,
    cmd: Option<Command>,
    check: Option<Box<dyn Fn() -> Result<(), String>>>,
    /// What an in-process check runs, for `--dry-run`; or the error that stops it from running.
    shows: Result<Vec<String>, String>,
}

fn cargo(args: &[&str], pkgs: &[&String], tail: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO"));
    c.args(args);
    for p in pkgs {
        c.args(["-p", p.as_str()]);
    }
    c.args(tail);
    c
}

/// Library tests and doctests are independent: a library can opt out of doctests.
fn test_targets(plan: &Plan, pkgs: &[Pkg]) -> (bool, bool) {
    pkgs.iter().filter(|p| plan.affected.contains(&p.name)).fold((false, false), |(lib, docs), p| (lib || p.has_lib, docs || p.has_doctests))
}

fn steps(plan: &Plan, pkgs: &[Pkg], nextest: bool, shard: Option<crate::Shard>, part: crate::Part) -> Vec<Step> {
    let mut v = vec![Step { label: "fmt".into(), leg: Leg::Lint, cmd: Some(cargo(&["fmt", "--check"], &[], &[])), check: None, shows: Ok(vec![]) }];
    let aff: Vec<&String> = plan.affected.iter().collect();
    if !aff.is_empty() {
        v.push(Step { label: "audio backend".into(), leg: Leg::Both, cmd: None, check: Some(Box::new(crate::audio_backend)), shows: Ok(vec![]) });
        let n = aff.len();
        // Clippy keeps the package selection: the lint leg's cache holds no workspace crates, so
        // a workspace check would check every crate's test targets too, not fewer crates.
        v.push(Step {
            label: format!("clippy ({n})"),
            leg: Leg::Lint,
            cmd: Some(cargo(&["clippy", "--all-targets"], &aff, &["--", "-D", "warnings"])),
            check: None,
            shows: Ok(vec![]),
        });
        let (has_lib, doctests) = test_targets(plan, pkgs);
        let tests = crate::TestPlan {
            packages: aff.iter().map(|p| p.to_string()).collect(),
            dirs: aff.iter().filter_map(|a| pkgs.iter().find(|p| p.name == **a)).map(|p| p.dir.clone()).collect(),
            nextest,
            has_lib,
            doctests,
            shard,
        };
        let shows = tests.describe(part);
        let check: Box<dyn Fn() -> Result<(), String>> = match part {
            crate::Part::Archive => Box::new(move || tests.archive()),
            crate::Part::AfterArchive => Box::new(move || tests.after_archive()),
            crate::Part::All | crate::Part::Lint | crate::Part::Tests => Box::new(move || tests.run()),
        };
        v.push(Step { label: format!("tests ({n})"), leg: Leg::Tests, cmd: None, shows, check: Some(check) });
    }
    v.push(Step { label: "pdf-deps".into(), leg: Leg::Lint, cmd: None, check: Some(Box::new(|| crate::pdf_deps::run(&crate::root()))), shows: Ok(vec![]) });
    v.push(Step {
        label: "lock-patches".into(),
        leg: Leg::Lint,
        cmd: None,
        check: Some(Box::new(|| crate::lock_patches::run(&crate::root()))),
        shows: Ok(vec![]),
    });
    v.push(Step { label: "layers".into(), leg: Leg::Lint, cmd: None, check: Some(Box::new(crate::layers)), shows: Ok(vec![]) });
    v.push(Step { label: "test-binaries".into(), leg: Leg::Lint, cmd: None, check: Some(Box::new(crate::test_binaries::run)), shows: Ok(vec![]) });
    if plan.assets {
        v.push(Step { label: "assets".into(), leg: Leg::Lint, cmd: None, check: Some(Box::new(crate::assets)), shows: Ok(vec![]) });
    }
    let wasm: Vec<&String> = aff.iter().copied().filter(|a| crate::layer_of(a).is_some_and(|l| l <= 4) || crate::WEB_CRATES.contains(&a.as_str())).collect();
    if !wasm.is_empty() {
        v.push(Step {
            label: format!("wasm ({})", wasm.len()),
            leg: Leg::Lint,
            cmd: Some(cargo(&["check", "--target", "wasm32-unknown-unknown"], &wasm, &[])),
            check: None,
            shows: Ok(vec![]),
        });
    }
    v
}

fn fmt_dur(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 60 { format!("{}m{:02}s", s / 60, s % 60) } else { format!("{:.1}s", d.as_secs_f64()) }
}

fn summary(times: &[(String, Duration, bool)]) {
    let total: Duration = times.iter().map(|t| t.1).sum();
    eprintln!("\nci --affected timing:");
    for (label, d, ok) in times {
        eprintln!("  {:<16} {:>8}  {}", label, fmt_dur(*d), if *ok { "ok" } else { "FAILED" });
    }
    eprintln!("  {:<16} {:>8}", "total", fmt_dur(total));
}

/// Whether this leg runs red-check (`RED_CHECK=true`): an unsharded leg does, and of a sharded gate's
/// legs (`--shard K/N`) only the first, so only one of them builds the base tree. When the legs run
/// from an archive, the build job runs it after the archive (`--after-archive`), where the build is.
fn red_check_leg(part: crate::Part, shard: Option<crate::Shard>) -> bool {
    part != crate::Part::Archive && shard.is_none_or(|s| s.k == 1)
}

pub fn run(root: &Path, args: &[String], part: crate::Part, shard: Option<crate::Shard>) -> Result<(), String> {
    let dry = args.iter().any(|a| a == "--dry-run");
    let rev = match args.iter().position(|a| a == "--base") {
        Some(i) => Some(args.get(i + 1).map(String::as_str).ok_or("--base needs a revision")?),
        None => None,
    };
    // A shard fails without nextest even when the change selects no tests, as in the full CI.
    if shard.is_some() {
        crate::tests_plan(shard).check_shard()?;
    }
    let (sha, why) = base(root, rev)?;
    // A bug fix's pull request (ci.yml): its new tests must fail without the fix.
    let red_check = std::env::var("RED_CHECK").is_ok_and(|v| matches!(v.trim(), "true" | "1")) && part.runs(Leg::Tests);
    let red_leg = red_check_leg(part, shard);
    if red_check && red_leg {
        crate::red_check::set_gate_base(&sha);
    }
    let files = changed_files(root, &sha)?;
    let md = crate::metadata()?;
    let pkgs = packages(root, &md, &files);
    let plan = plan(&files, &pkgs);
    let short_sha = sha.get(..9).unwrap_or(&sha);
    println!("ci --affected: base {short_sha} ({why}), {} changed file(s)", files.len());
    if red_check {
        println!(
            "  red-check: {}",
            match (red_leg, part) {
                (true, _) => "after the tests",
                (false, crate::Part::Archive) => "after the archive (--after-archive), not here",
                (false, _) => "on the first test leg, not this one",
            }
        );
    }
    // ci.yml's `deep-build` job makes the same choice from the same rule.
    match deep_build(&files, &pkgs) {
        Some(why) => println!("  test build: once, into a nextest archive the test legs run (CI; {why})"),
        None => println!("  test build: on each test leg (CI)"),
    }
    if let Some(reason) = &plan.full {
        println!("  full CI: {reason}");
        if dry {
            // The full run's test commands, for this leg when sharded.
            if part.runs(Leg::Tests) {
                for line in crate::tests_plan(shard).describe(part)? {
                    println!("    tests: {line}");
                }
            }
            return Ok(());
        }
        let t = Instant::now();
        let r = crate::ci(part, shard);
        summary(&[("full ci".into(), t.elapsed(), r.is_ok())]);
        return r;
    }
    println!("  changed: {}", short_list(&plan.direct));
    println!("  affected: {} ({} of {} crates)", short_list(&plan.affected), plan.affected.len(), pkgs.len());
    if !plan.unmapped.is_empty() {
        println!("  read by no crate: {}", first_few(&plan.unmapped));
    }
    if part == crate::Part::Archive && plan.affected.is_empty() {
        // ci.yml picks the archive only for a change to a deep crate, which affects that crate at least.
        return Err("ci --affected --archive: the change affects no crate, so there is no test to archive".into());
    }
    let steps: Vec<Step> = steps(&plan, &pkgs, crate::has_nextest(), shard, part).into_iter().filter(|s| part.runs(s.leg)).collect();
    let labels: Vec<&str> = steps.iter().map(|s| s.label.as_str()).collect();
    // Only a part that runs lint steps would have run the assets check.
    let assets_note = if !plan.assets && part.runs(Leg::Lint) { " (assets skipped: no asset changes)" } else { "" };
    println!("  steps: {}{assets_note}", labels.join(", "));
    if dry {
        let mut failed = vec![];
        for s in &steps {
            match &s.shows {
                Ok(lines) => {
                    for line in s.cmd.iter().map(crate::shown).chain(lines.iter().cloned()) {
                        println!("    {}: {line}", s.label);
                    }
                }
                // The real run fails this step with the same message.
                Err(e) => {
                    eprintln!("ci --affected: {} failed: {e}", s.label);
                    failed.push(s.label.clone());
                }
            }
        }
        return if failed.is_empty() { Ok(()) } else { Err(format!("ci --affected failed: {}", failed.join(", "))) };
    }
    let mut times = vec![];
    let mut failed = vec![];
    for mut s in steps {
        let t = Instant::now();
        let r = match (s.cmd.as_mut(), s.check) {
            (Some(c), _) => crate::run(c),
            (None, Some(f)) => f(),
            (None, None) => Ok(()),
        };
        if let Err(e) = &r {
            eprintln!("ci --affected: {} failed: {e}", s.label);
            failed.push(s.label.clone());
        }
        times.push((s.label, t.elapsed(), r.is_ok()));
    }
    summary(&times);
    if failed.is_empty() { Ok(()) } else { Err(format!("ci --affected failed: {}", failed.join(", "))) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkg(name: &str, dir: &str, deps: &[(&str, bool)], inputs: &[&str]) -> Pkg {
        Pkg {
            name: name.into(),
            dir: dir.into(),
            deps: deps.iter().map(|(d, dev)| (d.to_string(), *dev)).collect(),
            has_lib: true,
            has_doctests: true,
            inputs: inputs.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// time ← render ← engine ← ui ← app; host has engine as a dev-dependency; text reads fonts.
    fn ws() -> Vec<Pkg> {
        vec![
            pkg("effectcraft-time", "crates/time", &[], &[]),
            pkg("effectcraft-text", "crates/text", &[], &["assets/fonts"]),
            pkg("effectcraft-render", "crates/render", &[("effectcraft-time", false), ("effectcraft-text", false)], &[]),
            pkg("effectcraft-engine", "crates/engine", &[("effectcraft-render", false)], &["docs/preferences.md"]),
            pkg("effectcraft-host", "crates/host", &[("effectcraft-time", false), ("effectcraft-engine", true)], &["crates/svg/tests/fixtures"]),
            pkg("effectcraft-ui-egui", "crates/ui-egui", &[("effectcraft-engine", false)], &[]),
            pkg("effectcraft", "apps/effectcraft", &[("effectcraft-ui-egui", false)], &[]),
            pkg("effectcraft-cli", "apps/effectcraft-cli", &[("effectcraft", false)], &[]),
            pkg("effectcraft-svg", "crates/svg", &[], &[]),
        ]
    }

    fn set(v: &[&str]) -> BTreeSet<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn files(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn red_check_runs_on_an_unsharded_leg_or_the_first_shard_only() {
        let leg = |k, n| red_check_leg(crate::Part::Tests, Some(crate::Shard { k, n }));
        assert!(red_check_leg(crate::Part::Tests, None));
        assert!(leg(1, 1) && leg(1, 4));
        assert!(!leg(2, 4) && !leg(4, 4));
        // An archive's build job runs it after the archive, where the build is, never in the archive part.
        assert!(red_check_leg(crate::Part::AfterArchive, None));
        assert!(!red_check_leg(crate::Part::Archive, None));
    }

    #[test]
    fn file_maps_to_innermost_package() {
        let mut p = ws();
        p.push(pkg("nested", "crates/time/nested", &[], &[]));
        assert_eq!(owner("crates/time/src/lib.rs", &p).map(|p| p.name.as_str()), Some("effectcraft-time"));
        assert_eq!(owner("crates/time/nested/src/lib.rs", &p).map(|p| p.name.as_str()), Some("nested"));
        // a prefix of the dir name is not a match
        assert_eq!(owner("crates/timeline/src/lib.rs", &p).map(|p| p.name.as_str()), None);
        assert_eq!(owner("apps/effectcraft-cli/src/main.rs", &p).map(|p| p.name.as_str()), Some("effectcraft-cli"));
        assert_eq!(owner("apps/effectcraft/src/main.rs", &p).map(|p| p.name.as_str()), Some("effectcraft"));
        assert!(owner("docs/testing.md", &p).is_none());
    }

    #[test]
    fn reverse_deps_follow_normal_edges_and_one_dev_hop() {
        let p = ws();
        // time: render, engine, ui, app, cli via normal edges; host directly; host is not
        // a dependency of anything.
        let a = expand(&set(&["effectcraft-time"]), &p);
        assert_eq!(
            a,
            set(&["effectcraft-time", "effectcraft-render", "effectcraft-engine", "effectcraft-host", "effectcraft-ui-egui", "effectcraft", "effectcraft-cli"])
        );
        // ui-egui: only its dependents
        assert_eq!(expand(&set(&["effectcraft-ui-egui"]), &p), set(&["effectcraft-ui-egui", "effectcraft", "effectcraft-cli"]));
        // engine: host only through its dev-dependency, and nothing beyond host
        let e = expand(&set(&["effectcraft-engine"]), &p);
        assert!(e.contains("effectcraft-host"));
        assert!(!e.contains("effectcraft-time") && !e.contains("effectcraft-render"));
        assert_eq!(expand(&set(&["effectcraft-cli"]), &p), set(&["effectcraft-cli"]));
        assert!(expand(&BTreeSet::new(), &p).is_empty());
    }

    #[test]
    fn workspace_inputs_fall_back_to_full_ci() {
        let p = ws();
        for f in ["Cargo.toml", "Cargo.lock", ".cargo/config.toml", "xtask/src/main.rs", "rust-toolchain.toml", "clippy.toml", ".github/workflows/ci.yml"] {
            let pl = plan(&files(&["crates/time/src/lib.rs", f]), &p);
            assert!(pl.full.is_some(), "{f}");
        }
        assert_eq!(full_ci_reason("docs/xtask.md"), None);
        assert_eq!(full_ci_reason(".github/workflows/release.yml"), None);
    }

    /// ci.yml's `full-gate` paths decide which pull requests run the sharded full gate: the paths
    /// for which `--affected` falls back to the full CI, and each workspace member's manifest (the
    /// root Cargo.toml's `members` globs), whose edits unify features across the workspace.
    #[test]
    fn ci_full_gate_paths_match_full_ci_paths() {
        let ci = include_str!("../../.github/workflows/ci.yml");
        let job = ci.split_once("\n  full-gate:\n").expect("ci.yml has a full-gate job").1;
        let block = job.split_once("      paths: |\n").expect("full-gate has a paths block").1;
        let listed: BTreeSet<String> =
            block.lines().take_while(|l| l.starts_with("        ")).map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();

        let root = include_str!("../../Cargo.toml");
        let members = root.lines().find_map(|l| l.strip_prefix("members = [")).expect("the root Cargo.toml lists its members on one line");
        let manifests = members
            .trim_end_matches(']')
            .split(',')
            .map(|m| format!("{}/Cargo.toml", m.trim().trim_matches('"')))
            // a member under a FULL_CI_PATHS directory (xtask) is covered already
            .filter(|m| full_ci_reason(m).is_none());
        let expected: BTreeSet<String> = FULL_CI_PATHS.iter().map(|(p, _)| p.to_string()).chain(manifests).collect();
        assert_eq!(listed, expected);
    }

    #[test]
    fn member_manifests_fall_back_to_full_ci() {
        let p = ws();
        // (changed files, full gate?)
        let cases: &[(&[&str], bool)] = &[
            (&["crates/time/Cargo.toml"], true),
            (&["apps/effectcraft/Cargo.toml"], true),
            (&["docs/gaps.md", "crates/svg/Cargo.toml"], true),
            // a manifest that is no member's (a fixture, an example outside the workspace) is just a file
            (&["crates/svg/tests/fixtures/Cargo.toml"], false),
            (&["examples/plugins/posterize-bands/Cargo.toml"], false),
            (&["crates/time/Cargo.toml.orig"], false),
            (&["crates/time/src/lib.rs"], false),
        ];
        for (changed, full) in cases {
            let pl = plan(&files(changed), &p);
            assert_eq!(pl.full.is_some(), *full, "{changed:?}: {:?}", pl.full);
            if *full {
                let reason = pl.full.unwrap_or_default();
                assert!(reason.starts_with("member Cargo.toml changed") && reason.contains("/Cargo.toml)"), "{reason}");
            }
        }
    }

    #[test]
    fn nextest_policy_alone_requires_full_ci() {
        let pl = plan(&files(&[".config/nextest.toml"]), &ws());
        assert_eq!(pl.full.as_deref(), Some("nextest configuration changed (.config/nextest.toml)"));
        // Only the actual shared test input triggers this fallback, not every config file.
        assert_eq!(full_ci_reason(".config/editor.toml"), None);
        assert_eq!(full_ci_reason("docs/nextest.toml"), None);
    }

    #[test]
    fn docs_only_changes_affect_nothing() {
        let pl = plan(&files(&["docs/gaps.md", "README.md", ".github/workflows/release.yml"]), &ws());
        assert_eq!(pl.full, None);
        assert!(pl.affected.is_empty());
        assert!(!pl.assets);
        assert_eq!(pl.unmapped.len(), 3);
    }

    #[test]
    fn files_read_from_outside_map_to_their_readers() {
        let p = ws();
        // docs/preferences.md is read by an engine test
        let pl = plan(&files(&["docs/preferences.md"]), &p);
        assert_eq!(pl.direct, set(&["effectcraft-engine"]));
        assert!(pl.unmapped.is_empty());
        // a font: read by text (directory input), and an asset
        let pl = plan(&files(&["assets/fonts/Inter-Regular.ttf"]), &p);
        assert_eq!(pl.direct, set(&["effectcraft-text"]));
        assert!(pl.assets);
        assert!(pl.affected.contains("effectcraft-cli"));
        // svg fixtures belong to svg and are read by host
        let pl = plan(&files(&["crates/svg/tests/fixtures/basic-shapes.svg"]), &p);
        assert_eq!(pl.direct, set(&["effectcraft-svg", "effectcraft-host"]));
    }

    #[test]
    fn asset_rules() {
        assert!(is_asset_related("ATTRIBUTION.md"));
        assert!(is_asset_related("crates/engine/scripts/Rename Layers.jsx.attribution"));
        assert!(is_asset_related("docs/brand/artcraft-mark.png"));
        assert!(!is_asset_related("docs/testing.md"));
        assert!(!is_asset_related("crates/time/src/lib.rs"));
    }

    #[test]
    fn rel_path_extraction() {
        assert_eq!(rel_paths(r#"static F: &[u8] = include_bytes!("../../../assets/fonts/Inter-Regular.ttf");"#), ["../../../assets/fonts/Inter-Regular.ttf"]);
        assert_eq!(rel_paths(r#"let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/effects.md");"#), ["../../docs/effects.md"]);
        assert_eq!(rel_paths(r#"format!("{}/../model/tests/fixtures/{n}", env!("CARGO_MANIFEST_DIR"))"#), ["../model/tests/fixtures"]);
        assert_eq!(rel_paths(r#"let a = "x"; let b = "../y/z{n}.png";"#), ["../y"]);
        assert!(rel_paths(r#"let s = "no parent here";"#).is_empty());
    }

    #[test]
    fn rel_path_joining() {
        assert_eq!(join_rel("crates/text/src", "../../../assets/fonts/A.ttf").as_deref(), Some("assets/fonts/A.ttf"));
        assert_eq!(join_rel("crates/host", "../model/./tests").as_deref(), Some("crates/model/tests"));
        assert_eq!(join_rel("crates", "../../outside"), None);
    }

    #[test]
    fn inputs_try_file_and_manifest_dirs() {
        let existing = set(&["assets/fonts/Inter-Regular.ttf", "docs/effects.md", "crates/model/tests/fixtures", "crates/svg/tests/fixtures/a.svg"]);
        let exists = |p: &str| existing.contains(p);
        let src = r#"
static F: &[u8] = include_bytes!("../../../assets/fonts/Inter-Regular.ttf");
let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/effects.md");
let fx = format!("{}/../model/tests/fixtures/{n}", env!("CARGO_MANIFEST_DIR"));
let own = include_bytes!("../tests/fixtures/own.svg");
let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-out");
// let commented = include_bytes!("../../svg/tests/fixtures/a.svg");
"#;
        let got = inputs_of("crates/host/src/lib.rs", "crates/host", src, &exists);
        assert_eq!(got, set(&["assets/fonts/Inter-Regular.ttf", "docs/effects.md", "crates/model/tests/fixtures"]));
        // integration tests in tests/ resolve include_bytes! against tests/
        let got = inputs_of("crates/host/tests/v.rs", "crates/host", r#"include_bytes!("../../svg/tests/fixtures/a.svg")"#, &exists);
        assert_eq!(got, set(&["crates/svg/tests/fixtures/a.svg"]));
    }

    fn committed_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q"]).unwrap();
        git(root, &["config", "core.quotepath", "true"]).unwrap();
        std::fs::write(root.join("README.md"), "fixture\n").unwrap();
        commit_fixture(root);
        dir
    }

    fn commit_fixture(root: &Path) {
        git(root, &["add", "--all"]).unwrap();
        git(root, &["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false", "commit", "--no-verify", "-qm", "fixture"])
            .unwrap();
    }

    #[test]
    fn changed_files_preserve_unicode_in_tracked_and_untracked_paths() {
        let dir = committed_repo();
        let root = dir.path();
        let tracked = "crates/time/src/caf\u{e9}.rs";
        let untracked = "crates/time/src/\u{65b0}\u{898f}.rs";
        std::fs::create_dir_all(root.join("crates/time/src")).unwrap();
        std::fs::write(root.join(tracked), "before").unwrap();
        commit_fixture(root);
        std::fs::write(root.join(tracked), "after").unwrap();
        std::fs::write(root.join(untracked), "new").unwrap();
        let changed = changed_files(root, "HEAD").unwrap();
        assert_eq!(changed, files(&[tracked, untracked]));
        assert_eq!(plan(&changed, &ws()).direct, set(&["effectcraft-time"]));
    }

    #[cfg(unix)]
    #[test]
    fn changed_files_preserve_whitespace_quotes_and_backslashes() {
        let dir = committed_repo();
        let root = dir.path();
        let tracked = " tracked\t\"\\name\n ";
        let untracked = " untracked\t\"\\name\n ";
        std::fs::write(root.join(tracked), "before").unwrap();
        commit_fixture(root);
        std::fs::write(root.join(tracked), "after").unwrap();
        std::fs::write(root.join(untracked), "new").unwrap();
        assert_eq!(changed_files(root, "HEAD").unwrap(), files(&[tracked, untracked]));
    }

    // macOS (APFS) refuses file names that aren't UTF-8 ("Illegal byte sequence"), so there the
    // fixture can't be made and such a change can't happen.
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn changed_files_reject_non_utf8_instead_of_silently_omitting_it() {
        use std::os::unix::ffi::OsStringExt;
        let dir = committed_repo();
        std::fs::write(dir.path().join(std::ffi::OsString::from_vec(b"invalid-\xff.rs".to_vec())), "new").unwrap();
        assert!(changed_files(dir.path(), "HEAD").unwrap_err().contains("not UTF-8"));
    }

    #[test]
    fn deleted_and_renamed_shared_inputs_still_select_their_readers() {
        for rename in [false, true] {
            let dir = committed_repo();
            let root = dir.path();
            std::fs::create_dir_all(root.join("crates/engine/src")).unwrap();
            std::fs::create_dir_all(root.join("docs/fixtures")).unwrap();
            std::fs::write(root.join("docs/preferences.md"), "preferences").unwrap();
            std::fs::write(root.join("docs/fixtures/example.json"), "{}").unwrap();
            std::fs::write(
                root.join("crates/engine/src/lib.rs"),
                r#"
const PREFS: &str = include_str!("../../../docs/preferences.md");
fn fixture(n: &str) -> String { format!("{}/../../docs/fixtures/{n}", env!("CARGO_MANIFEST_DIR")) }
"#,
            )
            .unwrap();
            commit_fixture(root);
            if rename {
                std::fs::rename(root.join("docs/preferences.md"), root.join("docs/renamed.md")).unwrap();
                std::fs::rename(root.join("docs/fixtures"), root.join("docs/moved")).unwrap();
            } else {
                std::fs::remove_file(root.join("docs/preferences.md")).unwrap();
                std::fs::remove_dir_all(root.join("docs/fixtures")).unwrap();
            }
            let changed = changed_files(root, "HEAD").unwrap();
            let md = serde_json::json!({
                "workspace_root": root,
                "packages": [{
                    "name": "effectcraft-engine",
                    "manifest_path": root.join("crates/engine/Cargo.toml"),
                    "targets": [{"kind": ["lib"], "doctest": true}],
                    "dependencies": []
                }]
            });
            let pkgs = packages(root, &md, &changed);
            let engine = pkgs.first().unwrap();
            assert!(engine.inputs.contains(&"docs/preferences.md".into()));
            assert!(engine.inputs.contains(&"docs/fixtures".into()));
            for deleted in ["docs/preferences.md", "docs/fixtures/example.json"] {
                assert!(changed.contains(&deleted.to_string()));
                assert_eq!(plan(&files(&[deleted]), &pkgs).direct, set(&["effectcraft-engine"]));
            }
        }
    }

    fn test_plan(packages: &[&str], dirs: &[&str], nextest: bool, has_lib: bool) -> crate::TestPlan {
        crate::TestPlan { packages: files(packages), dirs: files(dirs), nextest, has_lib, doctests: true, shard: None }
    }

    fn args_of(c: &Command) -> Vec<String> {
        c.get_args().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn test_runner_keeps_dev_profile_target_selection_and_gpu_isolation() {
        for packages in [vec![], vec!["effectcraft-gpu", "effectcraft-ui-egui"]] {
            for nextest in [false, true] {
                let args = args_of(&test_plan(&packages, &[], nextest, true).test_command(false));
                assert!(!args.iter().any(|a| a == "--release" || a == "--profile"));
                for target in ["--lib", "--bins", "--tests", "--no-fail-fast"] {
                    assert!(args.iter().any(|a| a == target));
                }
                // nextest builds the whole workspace, as main does, and filters what runs.
                assert_eq!(args.iter().any(|a| a == "--workspace"), nextest || packages.is_empty());
                for package in &packages {
                    assert_eq!(args.windows(2).any(|w| w[0] == "-p" && w[1] == *package), !nextest);
                }
                let filter = args.windows(2).find(|w| w[0] == "-E").map(|w| w[1].clone());
                assert_eq!(filter.is_some(), nextest);
                if let Some(f) = filter {
                    assert!(f.ends_with("not package(effectcraft-gpu)"), "{f}");
                    for package in &packages {
                        assert!(f.contains(&format!("package(={package})")), "{f}");
                    }
                    assert_eq!(f.contains('|'), packages.len() > 1, "{f}");
                }
                assert_eq!(args.iter().any(|a| a == "--no-tests=pass"), nextest && !packages.is_empty());
            }
        }
    }

    #[test]
    fn shards_split_the_nextest_tests_by_hash_and_give_the_gpu_suite_the_last_leg() {
        assert_eq!(crate::Shard::parse("2/4"), Ok(crate::Shard { k: 2, n: 4 }));
        for bad in ["0/4", "5/4", "4", "a/4", "1/0", ""] {
            assert!(crate::Shard::parse(bad).is_err(), "{bad}");
        }
        let leg = |packages: &[&str], k, n| {
            let mut plan = test_plan(packages, &[], true, true);
            plan.shard = Some(crate::Shard { k, n });
            plan.describe(crate::Part::Tests).unwrap().join("\n")
        };
        // The whole workspace includes the GPU suite: nextest over legs 1-5, the rest on leg 6.
        for k in 1..=5 {
            let shows = leg(&[], k, 6);
            assert!(shows.contains(&format!("--partition hash:{k}/5")), "{shows}");
            // a share of the whole workspace's tests is never empty, so an empty one fails
            assert!(!shows.contains("--no-tests=pass"), "{shows}");
            assert!(!shows.contains("effectcraft-gpu lib") && !shows.contains("--doc"), "{shows}");
        }
        let shows = leg(&[], 6, 6);
        assert!(!shows.contains("nextest"), "{shows}");
        for rest in ["effectcraft-gpu lib", "missing_translations_report", "--doc"] {
            assert!(shows.contains(rest), "{shows}");
        }
        // Without the GPU suite every leg runs a nextest share, and the last one the rest too.
        let packages = ["effectcraft-engine", "effectcraft-ui-egui"];
        for k in 1..=3 {
            let shows = leg(&packages, k, 3);
            assert!(shows.contains(&format!("--partition hash:{k}/3")) && shows.contains("package(=effectcraft-engine)"), "{shows}");
            assert_eq!(shows.contains("missing_translations_report") && shows.contains("--doc"), k == 3, "{shows}");
            assert!(!shows.contains("effectcraft-gpu lib"), "{shows}");
        }
        // One leg runs everything, as an unsharded gate does.
        let shows = leg(&[], 1, 1);
        assert!(shows.contains("--partition hash:1/1") && shows.contains("effectcraft-gpu lib") && shows.contains("--doc"), "{shows}");
        // cargo test cannot split the tests
        let mut plan = test_plan(&packages, &[], false, true);
        plan.shard = Some(crate::Shard { k: 1, n: 2 });
        assert!(plan.run().is_err_and(|e| e.contains("nextest")));
    }

    #[test]
    fn a_shard_without_nextest_fails_the_dry_run_with_the_run_error() {
        let mut shard_plan = test_plan(&["effectcraft-engine", "effectcraft-ui-egui"], &[], false, true);
        shard_plan.shard = Some(crate::Shard { k: 1, n: 2 });
        let run_error = shard_plan.run().unwrap_err();
        assert!(run_error.contains("cargo-nextest"), "{run_error}");
        assert_eq!(shard_plan.describe(crate::Part::Tests), Err(run_error.clone()));
        // The --affected dry run shows the tests step's error, not an unsplit cargo test command.
        let p = ws();
        let s = steps(&plan(&files(&["assets/fonts/A.ttf"]), &p), &p, false, Some(crate::Shard { k: 1, n: 2 }), crate::Part::Tests);
        let tests = s.iter().find(|s| s.label.starts_with("tests")).unwrap();
        assert_eq!(tests.shows, Err(run_error));
    }

    #[test]
    fn shard_takes_the_space_and_equals_forms_and_refuses_the_rest() {
        let args = |words: &[&str]| words.iter().map(|w| w.to_string()).collect::<Vec<String>>();
        let two_of_four = Ok(Some(crate::Shard { k: 2, n: 4 }));
        assert_eq!(crate::Shard::from_args(&args(&["--tests", "--shard", "2/4"])), two_of_four);
        assert_eq!(crate::Shard::from_args(&args(&["--tests", "--shard=2/4"])), two_of_four);
        assert_eq!(crate::Shard::from_args(&args(&["--tests"])), Ok(None));
        let bad: [&[&str]; 8] = [
            &["--shard=2/x"],
            &["--shard=5/4"],
            &["--shard="],
            &["--shard"],
            &["--shard", "--tests"],
            &["--shard=+2/4"],
            &["--shard", "-1/4"],
            &["--shard=1/2", "--shard=2/2"],
        ];
        for words in bad {
            let err = crate::Shard::from_args(&args(words)).unwrap_err();
            assert!(err.contains("--shard"), "{words:?}: {err}");
        }
    }

    #[test]
    fn a_unit_record_asks_cargo_for_json_messages() {
        for nextest in [false, true] {
            let plan = test_plan(&["effectcraft-time"], &["crates/time"], nextest, true);
            for (command, flag) in [
                (plan.test_command(true), if nextest { "--cargo-message-format" } else { "--message-format" }),
                (plan.doctest_command(true), "--message-format"),
            ] {
                let args = args_of(&command);
                let at = args.windows(2).position(|w| w == [flag, "json-render-diagnostics"]);
                // before any `--`, which would hand it to the test harness
                assert!(at.is_some_and(|i| args.iter().position(|a| a == "--").is_none_or(|d| i < d)), "{args:?}");
            }
            assert!(!args_of(&plan.test_command(false)).iter().any(|a| a.contains("message-format")));
        }
    }

    #[test]
    fn doctests_build_like_the_tests_and_run_only_the_selection() {
        // nextest: the workspace build, filtered by the doctest names' path prefix
        let args = args_of(&test_plan(&["effectcraft", "effectcraft-time"], &["apps/effectcraft", "crates/time"], true, true).doctest_command(false));
        let (apps, time) = (format!("apps{s}effectcraft{s}", s = std::path::MAIN_SEPARATOR), format!("crates{s}time{s}", s = std::path::MAIN_SEPARATOR));
        assert_eq!(args, ["test", "--workspace", "--doc", "--no-fail-fast", "--", apps.as_str(), time.as_str()]);
        // cargo test builds and runs the selection itself
        let args = args_of(&test_plan(&["effectcraft-time"], &["crates/time"], false, true).doctest_command(false));
        assert_eq!(args, ["test", "-p", "effectcraft-time", "--doc", "--no-fail-fast"]);
        // the full gate runs every doctest
        assert_eq!(args_of(&test_plan(&[], &[], true, true).doctest_command(false)), ["test", "--workspace", "--doc", "--no-fail-fast"]);
    }

    #[test]
    fn full_workspace_test_commands_keep_library_tests() {
        for nextest in [false, true] {
            let command = test_plan(&[], &[], nextest, false).test_command(false);
            assert!(command.get_args().any(|a| a == "--workspace"));
            assert!(command.get_args().any(|a| a == "--lib"));
        }
    }

    #[test]
    fn bin_only_and_doctest_disabled_packages_select_the_right_test_targets() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let md = serde_json::json!({
            "workspace_root": root,
            "packages": [
                {
                    "name": "effectcraft-cli",
                    "manifest_path": root.join("apps/effectcraft-cli/Cargo.toml"),
                    "targets": [{"kind": ["bin"], "doctest": false}],
                    "dependencies": []
                },
                {
                    "name": "effectcraft-time",
                    "manifest_path": root.join("crates/time/Cargo.toml"),
                    "targets": [{"kind": ["lib"], "doctest": false}],
                    "dependencies": []
                },
                {
                    "name": "effectcraft-color",
                    "manifest_path": root.join("crates/color/Cargo.toml"),
                    "targets": [{"kind": ["lib"], "doctest": true}],
                    "dependencies": []
                }
            ]
        });
        let pkgs = packages(root, &md, &[]);
        for (name, changed, want_lib, want_doctests) in [
            ("effectcraft-cli", "apps/effectcraft-cli/src/main.rs", false, false),
            ("effectcraft-time", "crates/time/src/lib.rs", true, false),
            ("effectcraft-color", "crates/color/src/lib.rs", true, true),
        ] {
            let plan = plan(&files(&[changed]), &pkgs);
            assert_eq!(plan.affected, set(&[name]));
            let (has_lib, doctests) = test_targets(&plan, &pkgs);
            assert_eq!((has_lib, doctests), (want_lib, want_doctests));
            let selected = plan.affected.iter().map(String::as_str).collect::<Vec<_>>();
            for nextest in [false, true] {
                let args = args_of(&test_plan(&selected, &[], nextest, has_lib).test_command(false));
                // A workspace build always has a library; the filter picks the package's tests.
                assert_eq!(args.iter().any(|a| a == "--lib"), want_lib || nextest);
                if nextest {
                    assert!(args.windows(2).any(|w| w[0] == "-E" && w[1].contains(&format!("package(={name})"))));
                } else {
                    assert!(args.windows(2).any(|w| w == ["-p", name]));
                }
                for target in ["--bins", "--tests", "--no-fail-fast"] {
                    assert!(args.iter().any(|a| a == target));
                }
            }
        }
    }

    fn labels(s: &[Step]) -> Vec<String> {
        s.iter().map(|s| s.label.clone()).collect()
    }

    #[test]
    fn steps_follow_the_plan() {
        let mut p = ws();
        if let Some(cli) = p.iter_mut().find(|p| p.name == "effectcraft-cli") {
            cli.has_lib = false;
            cli.has_doctests = false;
        }
        // docs only: cheap checks
        assert_eq!(
            labels(&steps(&plan(&files(&["docs/gaps.md"]), &p), &p, true, None, crate::Part::All)),
            ["fmt", "pdf-deps", "lock-patches", "layers", "test-binaries"]
        );
        // ui-egui (L5, a web crate) and its two app dependents; cli has no doctests
        let s = steps(&plan(&files(&["crates/ui-egui/src/dock.rs"]), &p), &p, true, None, crate::Part::All);
        assert_eq!(labels(&s), ["fmt", "audio backend", "clippy (3)", "tests (3)", "pdf-deps", "lock-patches", "layers", "test-binaries", "wasm (1)"]);
        let args = |i: usize| s.get(i).and_then(|s| s.cmd.as_ref()).map(args_of);
        let clippy = args(2).unwrap_or_default();
        assert!(!clippy.iter().any(|a| a == "--release" || a == "--profile"));
        assert!(clippy.windows(2).any(|w| w == ["-p", "effectcraft-ui-egui"]));
        assert!(clippy.ends_with(&["--".into(), "-D".into(), "warnings".into()]));
        assert!(args(8).unwrap_or_default().windows(2).any(|w| w == ["-p", "effectcraft-ui-egui"]));
        // --dry-run shows the test commands: the workspace build, the three packages' tests, the
        // translation report and the doctests of the two with doctests
        let shows = s.get(3).and_then(|s| s.shows.as_ref().ok()).map(|v| v.join("\n")).unwrap_or_default();
        assert!(shows.contains("nextest run --no-tests=pass --workspace"), "{shows}");
        assert!(
            shows.contains("'(package(=effectcraft) | package(=effectcraft-cli) | package(=effectcraft-ui-egui)) & not package(effectcraft-gpu)'"),
            "{shows}"
        );
        assert!(shows.contains("missing_translations_report"), "{shows}");
        assert!(shows.contains("test --workspace --doc --no-fail-fast -- apps/effectcraft/ apps/effectcraft-cli/ crates/ui-egui/"), "{shows}");
        // without nextest: one cargo test step; an asset change adds the assets check
        let s = steps(&plan(&files(&["assets/fonts/A.ttf"]), &p), &p, false, None, crate::Part::All);
        assert!(labels(&s).contains(&"tests (7)".to_string()) && labels(&s).contains(&"assets".to_string()));
        // --tests runs the audio backend check and the tests; --lint the audio backend check and the rest
        let part = |part: crate::Part| s.iter().filter(|s| part.runs(s.leg)).map(|s| s.label.clone()).collect::<Vec<_>>();
        assert_eq!(part(crate::Part::Tests), ["audio backend", "tests (7)"]);
        assert_eq!(
            part(crate::Part::Lint),
            ["fmt", "audio backend", "clippy (7)", "pdf-deps", "lock-patches", "layers", "test-binaries", "assets", "wasm (5)"]
        );
        assert_eq!(part(crate::Part::All), labels(&s));
    }

    /// A chain c0 <- c1 <- ... <- c13: c0 has 13 dependents, c1 12, c2 11. `dev` has c0 as a
    /// dev-dependency only, which rebuilds none of c0's dependents.
    fn chain() -> Vec<Pkg> {
        let mut v: Vec<Pkg> = (0..14)
            .map(|i| Pkg {
                name: format!("c{i}"),
                dir: format!("crates/c{i}"),
                deps: if i == 0 { vec![] } else { vec![(format!("c{}", i - 1), false)] },
                has_lib: true,
                has_doctests: true,
                inputs: vec![],
            })
            .collect();
        v.push(pkg("dev", "crates/dev", &[("c0", true)], &[]));
        v
    }

    #[test]
    fn deep_build_picks_the_archive_for_a_change_most_of_the_workspace_rebuilds() {
        let p = chain();
        assert_eq!(DEEP_DEPENDENTS, 12);
        assert_eq!(dependents("c0", &p).len(), 13);
        assert!(!dependents("c0", &p).contains("dev"));
        assert_eq!(deep_crates(&p).iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["c0", "c1"]);
        let deep = |changed: &[&str]| deep_build(&files(changed), &p);
        // a deep crate's library, or a workspace-wide build input: build once
        for f in [
            "crates/c0/src/lib.rs",
            "crates/c1/src/a/b.rs",
            "crates/c1/build.rs",
            "crates/c0/Cargo.toml",
            "Cargo.lock",
            "Cargo.toml",
            "rust-toolchain",
            "rust-toolchain.toml",
            ".cargo/config.toml",
        ] {
            assert!(deep(&[f]).is_some(), "{f}");
        }
        // anything else: each leg builds what it reaches
        for f in [
            "crates/c2/src/lib.rs",
            "crates/c0/tests/it/main.rs",
            "crates/c0/benches/b.rs",
            "crates/c0/examples/e.rs",
            "crates/c0/README.md",
            "crates/c10/src/lib.rs",
            "crates/c1x/src/lib.rs",
            "crates/dev/src/lib.rs",
            "xtask/src/main.rs",
            "clippy.toml",
            ".config/nextest.toml",
            ".github/workflows/ci.yml",
            "docs/testing.md",
            "apps/effectcraft/src/main.rs",
        ] {
            assert_eq!(deep(&[f]), None, "{f}");
        }
        assert_eq!(deep(&[]), None);
        assert_eq!(deep(&["docs/a.md", "crates/c0/src/lib.rs"]).as_deref(), Some("crates/c0/src/lib.rs changed: 13 workspace crates depend on c0"));
        assert_eq!(deep(&["Cargo.lock"]).as_deref(), Some("Cargo.lock changed: it rebuilds the workspace"));
        // ci.yml's globs for the same rule
        let globs = deep_build_paths(&p);
        assert_eq!(globs[..DEEP_BUILD_PATHS.len()], *DEEP_BUILD_PATHS);
        assert_eq!(globs[DEEP_BUILD_PATHS.len()..], ["crates/c0/@(src/*|build.rs|Cargo.toml)", "crates/c1/@(src/*|build.rs|Cargo.toml)"]);
    }

    /// The globs match in bash (craft-common-actions' changed-paths: `[[ $file == $pattern ]]`) as
    /// `deep_build` decides.
    #[cfg(unix)]
    #[test]
    fn deep_build_globs_match_in_bash_as_the_rule_decides() {
        let p = chain();
        let globs = deep_build_paths(&p).join("\n");
        let paths = [
            "crates/c0/src/lib.rs",
            "crates/c1/src/a/b.rs",
            "crates/c1/build.rs",
            "crates/c0/Cargo.toml",
            "Cargo.lock",
            ".cargo/config.toml",
            "crates/c2/src/lib.rs",
            "crates/c0/tests/it/main.rs",
            "crates/c0/README.md",
            "crates/c10/src/lib.rs",
            "crates/c1x/src/lib.rs",
            "xtask/Cargo.toml",
            "apps/effectcraft/Cargo.toml",
        ];
        let script = r#"while IFS= read -r file; do m=false; while IFS= read -r pattern; do if [[ $file == $pattern ]]; then m=true; fi; done <<< "$GLOBS"; echo "$m"; done"#;
        let mut child = Command::new("bash")
            .args(["-c", script])
            .env("GLOBS", &globs)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("bash");
        {
            use std::io::Write;
            let mut stdin = child.stdin.take().expect("stdin");
            stdin.write_all(paths.join("\n").as_bytes()).and_then(|()| stdin.write_all(b"\n")).expect("write");
        }
        let out = child.wait_with_output().expect("bash output");
        let matched: Vec<bool> = String::from_utf8_lossy(&out.stdout).lines().map(|l| l == "true").collect();
        let expected: Vec<bool> = paths.iter().map(|f| deep_build(&files(&[f]), &p).is_some()).collect();
        assert_eq!(matched, expected, "{paths:?}");
    }

    /// The workspace's packages, as `ci --affected` reads them.
    fn workspace() -> Vec<Pkg> {
        packages(&crate::root(), &crate::metadata().expect("cargo metadata"), &[])
    }

    #[test]
    fn ci_deep_build_paths_match_the_workspace() {
        let ci = include_str!("../../.github/workflows/ci.yml");
        let job = ci.split_once("\n  deep-build:\n").expect("ci.yml has a deep-build job").1;
        let block = job.split_once("      paths: |\n").expect("deep-build has a paths block").1;
        let listed: Vec<&str> = block.lines().take_while(|l| l.starts_with("        ")).map(str::trim).filter(|l| !l.is_empty()).collect();
        let expected = deep_build_paths(&workspace());
        assert_eq!(listed, expected, "ci.yml's deep-build paths must be, in this order:\n{}", expected.join("\n"));
    }

    /// The last leg of an archive gate runs the GPU suite from the archive (xtask/archive-shard.sh),
    /// so every change that picks the archive must reach effectcraft-gpu.
    #[test]
    fn every_deep_crate_reaches_the_gpu_suite() {
        let p = workspace();
        let deep = deep_crates(&p);
        assert!(deep.len() >= 5, "{:?}", deep.iter().map(|p| &p.name).collect::<Vec<_>>());
        for d in deep {
            assert!(dependents(&d.name, &p).contains(crate::GPU_SUITE), "{} is deep but no dependency of {}", d.name, crate::GPU_SUITE);
        }
    }

    #[test]
    fn the_build_job_archives_the_selection_and_runs_the_rest_after_it() {
        use crate::Part;
        let archive = Path::new("/tmp/gate/nextest-archive.tar.zst");
        // The whole workspace's tests, as a test leg builds them; no filter, so the GPU suite too.
        let args = args_of(&test_plan(&[], &[], true, true).archive_command(archive, true));
        assert_eq!(args[..4], ["nextest", "archive", "--archive-file", "/tmp/gate/nextest-archive.tar.zst"]);
        for build in ["--workspace", "--lib", "--bins", "--tests", "--cargo-message-format"] {
            assert!(args.iter().any(|a| a == build), "{build} not in {args:?}");
        }
        assert!(!args.iter().any(|a| a == "-E" || a == "--partition" || a == "--release" || a == "--profile"), "{args:?}");
        // A pull request's: the same build, and only the affected packages' test binaries, the GPU suite's included.
        let args = args_of(&test_plan(&["effectcraft-gpu", "effectcraft-ui-egui"], &[], true, true).archive_command(archive, false));
        assert!(args.iter().any(|a| a == "--workspace"), "{args:?}");
        assert!(args.windows(2).any(|w| w == ["-E", "package(=effectcraft-gpu) | package(=effectcraft-ui-egui)"]), "{args:?}");
        assert!(!args.iter().any(|a| a == "--cargo-message-format"), "{args:?}");
        // After the archive: the translation report and the doctests, never the GPU suite or nextest.
        let whole = test_plan(&[], &[], true, true);
        let rest = whole.describe(Part::AfterArchive).unwrap().join("\n");
        assert!(rest.contains("missing_translations_report") && rest.contains("--doc"), "{rest}");
        assert!(!rest.contains("effectcraft-gpu lib") && !rest.contains("nextest"), "{rest}");
        let shows = whole.describe(Part::Archive).unwrap();
        assert!(shows.len() == 1 && shows[0].contains("nextest archive --archive-file"), "{shows:?}");
        // nextest writes the archive
        assert!(test_plan(&[], &[], false, true).describe(Part::Archive).is_err_and(|e| e.contains("cargo-nextest")));
        // --affected: the tests step follows the part
        let p = ws();
        let tests_step = |part: Part| {
            let s = steps(&plan(&files(&["crates/time/src/lib.rs"]), &p), &p, true, None, part);
            let labels: Vec<String> = s.iter().filter(|s| part.runs(s.leg)).map(|s| s.label.clone()).collect();
            assert_eq!(labels, ["audio backend", "tests (7)"], "{part:?}");
            s.into_iter().find(|s| s.label.starts_with("tests")).and_then(|s| s.shows.ok()).unwrap_or_default().join("\n")
        };
        let shows = tests_step(Part::Archive);
        assert!(shows.contains("nextest archive") && shows.contains("package(=effectcraft-time)") && !shows.contains("--doc"), "{shows}");
        let shows = tests_step(Part::AfterArchive);
        assert!(!shows.contains("nextest") && shows.contains("--doc") && shows.contains("missing_translations_report"), "{shows}");
    }

    #[test]
    fn archive_parts_are_one_of_the_ci_parts() {
        use crate::Part;
        let args = |words: &[&str]| words.iter().map(|w| w.to_string()).collect::<Vec<String>>();
        assert_eq!(Part::from_args(&args(&["--archive"])), Ok(Part::Archive));
        assert_eq!(Part::from_args(&args(&["--after-archive", "--affected"])), Ok(Part::AfterArchive));
        assert_eq!(Part::from_args(&args(&["--tests", "--shard", "1/4"])), Ok(Part::Tests));
        assert_eq!(Part::from_args(&args(&[])), Ok(Part::All));
        for both in [["--archive", "--tests"], ["--lint", "--after-archive"], ["--archive", "--after-archive"], ["--lint", "--tests"]] {
            assert!(Part::from_args(&args(&both)).is_err(), "{both:?}");
        }
        // the build job runs the audio backend check and the tests, never the lint checks
        for part in [Part::Archive, Part::AfterArchive] {
            assert!(part.runs(Leg::Tests) && part.runs(Leg::Both) && !part.runs(Leg::Lint));
        }
    }

    /// The legs of an archive gate run xtask/archive-shard.sh instead of `ci --tests --shard`: the
    /// same filter and the same split, the GPU suite on the last leg; ci.yml runs it exactly where the
    /// build job archives.
    #[test]
    fn the_archive_shard_script_splits_the_tests_as_xtask_does() {
        let script = include_str!("../archive-shard.sh");
        assert!(script.contains(&format!("\ngpu={}\n", crate::GPU_SUITE)), "the script's GPU suite is GPU_SUITE");
        assert!(script.contains(&format!("\nnot_gpu='{}'\n", crate::NOT_GPU)), "the script's filter is NOT_GPU");
        assert!(script.contains(r#"-E "$not_gpu" --partition "slice:$k/$((n - 1))""#));
        assert!(script.contains(r#"-E "package(=$gpu) & kind(lib)""#));
        // The three gate inputs test the same condition, so a run either archives or builds per leg.
        let ci = include_str!("../../.github/workflows/ci.yml");
        let archived = "\n        && needs.deep-build.outputs.matched == 'true'\n";
        assert_eq!(ci.matches(archived).count(), 3);
        for input in ["archive-command", "after-archive-command", "shard-command"] {
            let body = ci.split_once(&format!("\n      {input}: >-\n")).map(|(_, b)| b).unwrap_or_default();
            let body: String = body.lines().take_while(|l| l.starts_with("        ")).collect::<Vec<_>>().join("\n");
            assert!(body.contains(archived.trim()), "{input}: {body}");
        }
        assert!(ci.contains("&& 'bash xtask/archive-shard.sh'"));
    }
}
