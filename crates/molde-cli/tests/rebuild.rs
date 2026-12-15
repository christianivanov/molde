//! `molde extract` and `molde rebuild` end to end on the fixtures, with the mock agent
//! (SPEC.md §12, T2.2). No LLM, no network.

#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use molde_core::run::{REBUILD_RECORD, RUNS_DIR, RebuildStatus, RunManifest};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures")
        .join(name)
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == "target" || name == ".molde" {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            copy_dir(&path, &to.join(&name));
        } else {
            fs::copy(&path, to.join(&name)).unwrap();
        }
    }
}

/// A copy of a fixture with a `molde.toml`: the mock agent, no sandbox, no obfuscation, and
/// every test visible, so the visible tests are the original's whole suite.
fn target(name: &str, extra: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    copy_dir(&fixture(name), dir.path());
    fs::write(
        dir.path().join("molde.toml"),
        format!(
            "[rebuild]\nagents = [\"mock\"]\nhidden_ratio = 0.0\nobfuscate = \"off\"\n{extra}\n\
             [sandbox]\nbackend = \"none\"\n"
        ),
    )
    .unwrap();
    dir
}

fn molde(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_molde"))
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = molde(dir, args);
    assert!(
        out.status.success(),
        "molde {args:?}:\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn fails(dir: &Path, args: &[&str]) -> String {
    let out = molde(dir, args);
    assert!(!out.status.success(), "molde {args:?} succeeded");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn run_dir(dir: &Path) -> PathBuf {
    let runs = dir.join(RUNS_DIR);
    let mut entries: Vec<_> = fs::read_dir(&runs)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    entries.pop().unwrap()
}

/// Every pre-written rebuild of a fixture compiles and passes the fixture's whole test suite.
fn all_rebuilds_pass(name: &str) {
    let dir = target(name, "");
    let extracted = ok(dir.path(), &["extract"]);
    assert!(extracted.contains("(0 hidden)"), "{extracted}");
    let output = ok(dir.path(), &["rebuild"]);
    assert!(
        output.contains("5 of 5 rebuilds pass the visible tests"),
        "{output}"
    );

    let run = run_dir(dir.path());
    assert!(run.join("extract.json").is_file());
    assert!(
        !run.join("blank/rebuilds").exists(),
        "the answers reached the blank crate"
    );
    let manifest = RunManifest::read(&run.join("run.json")).unwrap();
    assert_eq!(manifest.rebuilds.len(), 5);
    assert!(manifest.sandbox.is_some());
    let mut replayed = Vec::new();
    for record in &manifest.rebuilds {
        assert_eq!(
            record.status,
            RebuildStatus::PassedVisible,
            "{name} {}",
            record.id
        );
        let rebuild = run.join("rebuilds").join(record.id.to_string());
        let lib = fs::read_to_string(rebuild.join("src/lib.rs")).unwrap();
        assert!(!lib.contains("todo!()"), "{name} {}", record.id);
        assert!(lib.contains("#[cfg(test)]"), "the visible tests are kept");
        let detail: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(rebuild.join(REBUILD_RECORD)).unwrap())
                .unwrap();
        let summary = detail["summary"].as_str().unwrap();
        replayed.push(summary.lines().next().unwrap().to_owned());
    }
    // Rebuild rNN replays the NN-th pre-written rebuild.
    let mut expected: Vec<_> = fs::read_dir(fixture(name).join("rebuilds"))
        .unwrap()
        .map(|e| format!("replayed {}", e.unwrap().file_name().to_string_lossy()))
        .collect();
    expected.sort();
    assert_eq!(replayed, expected);

    // A run's rebuilds are cached artifacts: rebuilding again needs a new run.
    assert!(fails(dir.path(), &["rebuild"]).contains("already has 5 rebuilds"));
}

#[test]
fn slug_rebuilds() {
    all_rebuilds_pass("slug");
}

#[test]
fn stats_rebuilds() {
    all_rebuilds_pass("stats");
}

#[test]
fn dur_rebuilds() {
    all_rebuilds_pass("dur");
}

#[test]
fn range_rebuilds() {
    all_rebuilds_pass("range");
}

#[test]
fn tight_rebuilds() {
    all_rebuilds_pass("tight");
}

#[test]
fn buggy_rebuilds() {
    all_rebuilds_pass("buggy");
}

#[test]
fn overfit_rebuilds() {
    all_rebuilds_pass("overfit");
}

#[test]
fn failed_rebuilds_are_recorded_as_such() {
    let dir = target("tight", "");
    let rebuilds = dir.path().join("rebuilds");
    fs::remove_dir_all(&rebuilds).unwrap();
    for (name, body) in [
        ("01-correct", "a.checked_add(b)"),
        ("02-does-not-compile", "a.checked_add(b) +"),
        ("03-wraps", "Some(a.wrapping_add(b))"),
    ] {
        fs::create_dir_all(rebuilds.join(name).join("src")).unwrap();
        fs::write(
            rebuilds.join(name).join("src/lib.rs"),
            format!("pub fn add(a: u8, b: u8) -> Option<u8> {{\n    {body}\n}}\n"),
        )
        .unwrap();
    }
    ok(dir.path(), &["extract"]);
    let output = ok(dir.path(), &["rebuild", "-n", "3"]);
    assert!(output.contains("1 of 3 rebuilds pass"), "{output}");
    let manifest = RunManifest::read(&run_dir(dir.path()).join("run.json")).unwrap();
    let statuses: Vec<_> = manifest.rebuilds.iter().map(|r| r.status).collect();
    assert_eq!(
        statuses,
        [
            RebuildStatus::PassedVisible,
            RebuildStatus::DidNotCompile,
            RebuildStatus::FailedVisible
        ]
    );

    // Asking for more rebuilds than were written is an error, not a silent repeat.
    ok(dir.path(), &["extract"]);
    let err = fails(dir.path(), &["rebuild", "-n", "4"]);
    assert!(
        err.contains("no pre-written rebuild for rebuild 3"),
        "{err}"
    );
}

#[test]
fn the_unsandboxed_backend_is_for_the_mock_only() {
    let dir = target("range", "");
    let toml = fs::read_to_string(dir.path().join("molde.toml")).unwrap();
    fs::write(
        dir.path().join("molde.toml"),
        toml.replace("[\"mock\"]", "[\"mock\", \"claude-code\"]"),
    )
    .unwrap();
    ok(dir.path(), &["extract"]);
    let err = fails(dir.path(), &["rebuild"]);
    assert!(err.contains("--allow-unsandboxed"), "{err}");
    // Claude Code acts wherever it runs, so not even --allow-unsandboxed puts it on the host.
    let err = fails(dir.path(), &["rebuild", "--allow-unsandboxed"]);
    assert!(err.contains("sandbox.backend = \"docker\""), "{err}");
}

#[test]
fn mock_rebuilds_do_not_fit_an_obfuscated_crate() {
    let dir = target("range", "");
    let toml = fs::read_to_string(dir.path().join("molde.toml")).unwrap();
    fs::write(
        dir.path().join("molde.toml"),
        toml.replace("obfuscate = \"off\"", "obfuscate = \"on\""),
    )
    .unwrap();
    ok(dir.path(), &["extract"]);
    assert!(fails(dir.path(), &["rebuild"]).contains("obfuscate"));
}

#[test]
fn commands_need_a_configuration_and_a_run() {
    let dir = tempfile::tempdir().unwrap();
    assert!(fails(dir.path(), &["extract"]).contains("molde init"));
    let dir = target("range", "");
    assert!(fails(dir.path(), &["rebuild"]).contains("molde extract"));
    assert!(fails(dir.path(), &["rebuild", "--run", "yesterday"]).contains("invalid run id"));
}

/// The same with the Docker sandbox and the default split (20% hidden).
#[test]
#[ignore = "needs a Docker daemon"]
fn rebuilds_in_docker() {
    let dir = target("stats", "");
    let toml = fs::read_to_string(dir.path().join("molde.toml")).unwrap();
    let toml = toml
        .replace("hidden_ratio = 0.0\n", "")
        .replace("backend = \"none\"", "backend = \"docker\"");
    fs::write(dir.path().join("molde.toml"), toml).unwrap();
    let extracted = ok(dir.path(), &["extract"]);
    assert!(!extracted.contains("(0 hidden)"), "{extracted}");
    let output = ok(dir.path(), &["rebuild"]);
    assert!(output.contains("5 of 5 rebuilds pass"), "{output}");
    let run = run_dir(dir.path());
    let manifest = RunManifest::read(&run.join("run.json")).unwrap();
    let sandbox = manifest.sandbox.unwrap();
    assert!(sandbox.image.unwrap().starts_with("molde-sandbox:"));
    assert!(run.join("vendor").is_dir());
    for id in ["r00", "r04"] {
        assert!(run.join("rebuilds").join(id).join("src/lib.rs").is_file());
        assert!(!run.join("rebuilds").join(id).join("target").exists());
    }
}
