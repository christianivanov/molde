//! `molde classify` end to end, with the mock agent: overfit detection (SPEC.md §5.5). The gaps
//! are tested with `molde diff`, in `rebuild.rs`.

#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use molde_core::run::RUNS_DIR;
use serde_json::Value;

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

fn run_dir(dir: &Path) -> PathBuf {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir.join(RUNS_DIR))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    entries.pop().unwrap()
}

fn write(dir: &Path, rel: &str, text: &str) {
    let path = dir.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn config(hidden_ratio: f64, backend: &str) -> String {
    format!(
        "[rebuild]\nagents = [\"mock\"]\nhidden_ratio = {hidden_ratio}\nobfuscate = \"off\"\n\n\
         [sandbox]\nbackend = \"{backend}\"\n"
    )
}

fn overfit_json(dir: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(run_dir(dir).join("overfit.json")).unwrap()).unwrap()
}

/// The overfit fixture: the rebuild that hardcodes the test inputs (the fifth, r04) is caught by
/// the literal heuristic, and only it. Its hidden test (20% of five) passes everywhere: the
/// pre-written rebuilds pass the whole suite.
#[test]
fn the_hardcoded_fizzbuzz_overfits() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/overfit");
    for rel in ["Cargo.toml", "Cargo.lock", "src/lib.rs"] {
        write(
            dir.path(),
            rel,
            &fs::read_to_string(fixture.join(rel)).unwrap(),
        );
    }
    for entry in fs::read_dir(fixture.join("rebuilds")).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().to_string_lossy().into_owned();
        let lib = fs::read_to_string(entry.path().join("src/lib.rs")).unwrap();
        write(dir.path(), &format!("rebuilds/{name}/src/lib.rs"), &lib);
    }
    write(dir.path(), "molde.toml", &config(0.2, "none"));
    ok(dir.path(), &["extract"]);
    ok(dir.path(), &["rebuild"]);
    let out = ok(dir.path(), &["classify"]);
    assert!(
        out.contains(
            "r04: overfits crate::fizz: crate::fizz compares its input with 6 literals of the \
             visible tests (3, 5, 9, 10, 15, 30) (1 of 1 hidden tests pass)"
        ),
        "{out}"
    );
    assert!(
        out.contains("r00: no sign of overfit (1 of 1 hidden tests pass)"),
        "{out}"
    );
    assert!(out.contains("1 of 5 rebuilds overfit"), "{out}");
    // Without a diff there is nothing to classify yet.
    assert!(out.contains("no gaps yet: run `molde diff`"), "{out}");
    assert!(!run_dir(dir.path()).join("gaps.json").exists());

    let report = overfit_json(dir.path());
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["hidden_tests"], 1);
    let overfit: Vec<(&str, usize)> = report["rebuilds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["rebuild"].as_str().unwrap(),
                r["overfit"].as_array().unwrap().len(),
            )
        })
        .collect();
    assert_eq!(
        overfit,
        [("r00", 0), ("r01", 0), ("r02", 0), ("r03", 0), ("r04", 1)]
    );
    assert_eq!(
        report["rebuilds"][4]["hardcoded"][0]["function"],
        "crate::fizz"
    );
    assert_eq!(report["rebuilds"][0]["hidden"]["status"], "ran");
    assert_eq!(
        report["rebuilds"][0]["hidden"]["results"][0]["outcome"],
        "passed"
    );
    // The check's copies, with the hidden test back in place; the rebuilds are left alone.
    let run = run_dir(dir.path());
    let hidden_fn = "fn plain_numbers()";
    let check = fs::read_to_string(run.join("overfit/r00/src/lib.rs")).unwrap();
    let rebuild = fs::read_to_string(run.join("rebuilds/r00/src/lib.rs")).unwrap();
    let blank = fs::read_to_string(run.join("blank/src/lib.rs")).unwrap();
    if !blank.contains(hidden_fn) {
        assert!(check.contains(hidden_fn), "{check}");
        assert!(!rebuild.contains(hidden_fn));
    }
}

/// A crate with unit and integration tests: a rebuild that special-cases the hidden tests'
/// inputs passes the visible tests and fails the hidden ones, in both binaries. Its two
/// literals are not the visible tests', so only the hidden tests catch it.
fn hidden_tests_catch(backend: &str) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    write(
        path,
        "Cargo.toml",
        "[package]\nname = \"dbl\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write(
        path,
        "src/lib.rs",
        "pub fn double(x: u32) -> u32 {\n    x * 2\n}\n\n\
         #[cfg(test)]\nmod tests {\n    use super::double;\n\n\
         \x20   #[test]\n    fn three() { assert_eq!(double(3), 6); }\n\
         \x20   #[test]\n    fn five() { assert_eq!(double(5), 10); }\n\
         \x20   #[test]\n    fn seven() { assert_eq!(double(7), 14); }\n\
         \x20   #[test]\n    fn eleven() { assert_eq!(double(11), 22); }\n}\n",
    );
    write(
        path,
        "tests/api.rs",
        "use dbl::double;\n\n\
         #[test]\nfn thirteen() { assert_eq!(double(13), 26); }\n\n\
         #[test]\nfn seventeen() { assert_eq!(double(17), 34); }\n",
    );
    write(path, "molde.toml", &config(0.25, backend));
    let extracted = ok(path, &["extract"]);
    assert!(extracted.contains("6 tests (2 hidden)"), "{extracted}");

    // The inputs of the hidden tests, one unit and one integration test.
    let run = run_dir(path);
    let manifest: Value =
        serde_json::from_str(&fs::read_to_string(run.join("hidden_tests/manifest.json")).unwrap())
            .unwrap();
    let tests = manifest["tests"].as_array().unwrap();
    let groups: Vec<&str> = tests.iter().map(|t| t["group"].as_str().unwrap()).collect();
    assert_eq!(groups, ["unit", "integration"]);
    let inputs: Vec<String> = tests
        .iter()
        .map(|t| {
            let source = t["source"].as_str().unwrap();
            let start = source.find("double(").unwrap() + "double(".len();
            let len = source[start..].find(')').unwrap();
            source[start..start + len].to_owned()
        })
        .collect();
    let ids: Vec<&str> = tests.iter().map(|t| t["id"].as_str().unwrap()).collect();

    write(
        path,
        "rebuilds/01-right/src/lib.rs",
        "pub fn double(x: u32) -> u32 {\n    x + x\n}\n",
    );
    write(
        path,
        "rebuilds/02-visible-only/src/lib.rs",
        &format!(
            "pub fn double(x: u32) -> u32 {{\n    if x == {} || x == {} {{ 0 }} else {{ x * 2 }}\n}}\n",
            inputs[0], inputs[1]
        ),
    );
    let rebuilt = ok(path, &["rebuild", "-n", "2"]);
    assert!(
        rebuilt.contains("2 of 2 rebuilds pass the visible tests"),
        "{rebuilt}"
    );

    let out = ok(path, &["classify"]);
    assert!(
        out.contains("r00: no sign of overfit (2 of 2 hidden tests pass)"),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "r01: overfits crate::double: fails hidden tests {}, {} (0 of 2 hidden tests pass)",
            ids[0], ids[1]
        )),
        "{out}"
    );
    let report = overfit_json(path);
    let results = &report["rebuilds"][1]["hidden"]["results"];
    for i in 0..2 {
        assert_eq!(results[i]["outcome"], "failed", "{report}");
        assert_eq!(results[i]["functions"][0], "crate::double");
    }
    assert!(report["rebuilds"][1].get("hardcoded").is_none(), "{report}");
}

#[test]
fn hidden_tests_catch_a_rebuild_that_fits_only_the_visible_ones() {
    hidden_tests_catch("none");
}

#[test]
#[ignore = "needs a Docker daemon"]
fn hidden_tests_run_in_docker() {
    hidden_tests_catch("docker");
}

#[test]
fn classify_needs_successful_rebuilds() {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "Cargo.toml",
        "[package]\nname = \"one\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write(
        dir.path(),
        "src/lib.rs",
        "pub fn one() -> u8 { 1 }\n#[test]\nfn is_one() { assert_eq!(one(), 1); }\n",
    );
    write(dir.path(), "molde.toml", &config(0.0, "none"));
    ok(dir.path(), &["extract"]);
    let out = molde(dir.path(), &["classify"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("molde rebuild"));
}
