//! `cargo xtask test-binaries`: every crate's integration tests are one binary, `tests/it/main.rs`
//! with the test files as its modules (AGENTS.md, docs/testing.md). Each other test target, a
//! `tests/<name>.rs` file, a `tests/<dir>/main.rs` or a `[[test]]` entry, compiles and links the
//! crate and its whole dependency tree again on every CI runner.

use serde_json::Value;

/// Test targets allowed besides `tests/it/main.rs`: (package, target name, why it cannot be a
/// module of `it`). Keep this the only place exceptions are listed, each with its reason.
const EXCEPTIONS: &[(&str, &str, &str)] = &[(
    "effectcraft-ui-egui",
    "viewer_helper",
    "The viewer test executable also serves the helper protocol on stdin/stdout. Libtest rejects --effectcraft-helper and writes its own output.",
)];

/// A test target of a workspace package: its package, its name and its source path relative to
/// the package directory, with `/` separators.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub package: String,
    pub name: String,
    pub path: String,
}

/// The error lines for targets that are neither the `it` binary nor a listed exception.
pub fn violations(targets: &[Target], exceptions: &[(&str, &str, &str)]) -> Vec<String> {
    targets
        .iter()
        .filter(|t| !(t.name == "it" && t.path == "tests/it/main.rs"))
        .filter(|t| !exceptions.iter().any(|(p, n, _)| *p == t.package && *n == t.name))
        .map(|t| {
            format!(
                "{}: test target `{}` ({}) is a separate test binary; move it to `tests/it/{}.rs` and add `mod {};` to `tests/it/main.rs`",
                t.package, t.name, t.path, t.name, t.name
            )
        })
        .collect()
}

/// The test targets of every workspace package, from `cargo metadata --no-deps`.
fn targets(md: &Value) -> Vec<Target> {
    let mut v = Vec::new();
    for p in md["packages"].as_array().into_iter().flatten() {
        let package = p["name"].as_str().unwrap_or_default();
        let dir = std::path::Path::new(p["manifest_path"].as_str().unwrap_or_default()).parent().map(std::path::Path::to_path_buf).unwrap_or_default();
        for t in p["targets"].as_array().into_iter().flatten() {
            if !t["kind"].as_array().is_some_and(|k| k.iter().any(|k| k == "test")) {
                continue;
            }
            let src = std::path::Path::new(t["src_path"].as_str().unwrap_or_default());
            let rel = src.strip_prefix(&dir).unwrap_or(src);
            let path = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
            v.push(Target { package: package.into(), name: t["name"].as_str().unwrap_or_default().into(), path });
        }
    }
    v
}

pub fn run() -> Result<(), String> {
    let md = crate::metadata()?;
    let all = targets(&md);
    let errors = violations(&all, EXCEPTIONS);
    if errors.is_empty() {
        println!("test-binaries: ok ({} integration-test binaries, one per crate)", all.len());
        Ok(())
    } else {
        Err(format!(
            "test-binaries: integration tests must be one binary per crate, `tests/it/main.rs` (AGENTS.md, docs/testing.md \"Where new tests go\"):\n{}",
            errors.join("\n")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(package: &str, name: &str, path: &str) -> Target {
        Target { package: package.into(), name: name.into(), path: path.into() }
    }

    #[test]
    fn only_the_it_binary_or_a_listed_exception_passes() {
        let targets = [
            t("a", "it", "tests/it/main.rs"),
            t("a", "args", "tests/args.rs"),
            t("b", "qa", "tests/qa/main.rs"),
            t("c", "it", "tests/other.rs"),
            t("d", "probe", "tests/probe.rs"),
        ];
        let errors = violations(&targets, &[("d", "probe", "needs its own process")]);
        assert_eq!(errors.len(), 3, "{errors:#?}");
        for (e, path) in errors.iter().zip(["tests/args.rs", "tests/qa/main.rs", "tests/other.rs"]) {
            assert!(e.contains(path), "{e}");
        }
    }

    #[test]
    fn targets_are_read_relative_to_their_package() {
        let md = serde_json::json!({"packages": [{
            "name": "effectcraft-time",
            "manifest_path": "/w/crates/time/Cargo.toml",
            "targets": [
                {"name": "effectcraft_time", "kind": ["lib"], "src_path": "/w/crates/time/src/lib.rs"},
                {"name": "it", "kind": ["test"], "src_path": "/w/crates/time/tests/it/main.rs"},
                {"name": "probe", "kind": ["test"], "src_path": "/w/crates/time/tests/probe.rs"}
            ]
        }]});
        assert_eq!(targets(&md), [t("effectcraft-time", "it", "tests/it/main.rs"), t("effectcraft-time", "probe", "tests/probe.rs")]);
    }
}
