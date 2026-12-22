//! `molde extract`, `molde rebuild` and `molde diff` end to end on the fixtures, with the mock
//! agent (SPEC.md §12, T2.2, T3.1). No LLM; `molde diff` fetches proptest the first time.

#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use molde_core::run::{REBUILD_RECORD, RUNS_DIR, RebuildStatus, RunManifest};
use serde_json::Value;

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

    // The harness runs in the offline execution sandbox, with its dependencies vendored.
    ok(dir.path(), &["diff"]);
    assert!(run.join("harness-vendor/proptest").is_dir());
    assert_eq!(diverging_in(&run, "crate::median"), ["r01", "r03", "r04"]);
}

/// The rebuilds that diverge from the original on `function`, from the run's `diff.json`,
/// checked against its `divergences.jsonl`.
fn diverging_in(run: &Path, function: &str) -> Vec<String> {
    let report: Value =
        serde_json::from_str(&fs::read_to_string(run.join("diff.json")).unwrap()).unwrap();
    let target = report["targets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["path"] == function)
        .unwrap();
    assert!(target.get("skipped").is_none(), "{target}");
    let pairs = target["pairs"].as_array().unwrap();
    assert_eq!(pairs.len(), 5, "{target}");
    let diverging: Vec<String> = pairs
        .iter()
        .filter(|p| p["divergences"].as_u64().unwrap() > 0)
        .map(|p| p["rebuild"].as_str().unwrap().to_owned())
        .collect();

    let mut listed: Vec<String> = Vec::new();
    for line in fs::read_to_string(run.join("divergences.jsonl"))
        .unwrap()
        .lines()
    {
        let record: Value = serde_json::from_str(line).unwrap();
        if record["function"] != function {
            continue;
        }
        assert!(
            record["input"].is_string() && record.get("input_json").is_some(),
            "{record}"
        );
        assert!(record["seed"].is_u64(), "{record}");
        let rebuild = record["rebuild"].as_str().unwrap().to_owned();
        if !listed.contains(&rebuild) {
            listed.push(rebuild);
        }
    }
    assert_eq!(
        listed, diverging,
        "divergences.jsonl and diff.json disagree"
    );
    diverging
}

/// `molde diff` and `molde classify` after the mock rebuilds.
struct Compared {
    fixture: String,
    dir: tempfile::TempDir,
    /// The rebuilds that diverge on the function.
    diverging: Vec<String>,
}

impl Compared {
    /// The function's entry in `gaps.json`, after `molde classify`.
    fn classify(&self) -> Value {
        let out = ok(self.dir.path(), &["classify"]);
        assert!(out.contains("gaps in "), "{out}");
        let text = fs::read_to_string(run_dir(self.dir.path()).join("gaps.json")).unwrap();
        serde_json::from_str::<Value>(&text).unwrap()["functions"][0].clone()
    }

    /// The proposals, after `molde classify`.
    fn propose(&self) -> Vec<Value> {
        ok(self.dir.path(), &["propose"]);
        proposals(self.dir.path())
    }

    /// The report's JSON and Markdown, after `molde classify`.
    fn report(&self) -> (Value, String) {
        let out = ok(self.dir.path(), &["report"]);
        assert!(out.contains("report: "), "{out}");
        let run = run_dir(self.dir.path());
        let json = fs::read_to_string(run.join("report.json")).unwrap();
        // `--format` prints the same documents.
        assert_eq!(ok(self.dir.path(), &["report", "--format", "json"]), json);
        let text = fs::read_to_string(run.join("report.md")).unwrap();
        assert_eq!(ok(self.dir.path(), &["report", "--format", "md"]), text);
        (serde_json::from_str(&json).unwrap(), text)
    }

    /// Checks the report against the fixture's `expected.json` (SPEC §11): the numbers, and the
    /// gaps with their classes. Every gap must be expected, unless the file says `more_gaps`.
    fn as_expected(&self) {
        self.classify();
        let proposals = self.propose();
        let (report, _) = self.report();
        assert_eq!(report["proposals"], serde_json::json!(proposals));
        let path = fixture(&self.fixture).join("expected.json");
        let expected: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
        let expected = expected["functions"].as_array().unwrap();
        let functions = report["functions"].as_array().unwrap();
        assert_eq!(functions.len(), expected.len());
        for (function, expected) in functions.iter().zip(expected) {
            let metrics = &function["metrics"];
            assert_eq!(function["path"], expected["function"]);
            assert_eq!(function["status"], "counted");
            assert_eq!(metrics["agreeing"], expected["agreeing"], "{metrics}");
            let rebuilds = metrics["rebuilds"].as_array().unwrap().len();
            assert_eq!(rebuilds as u64, expected["rebuilds"].as_u64().unwrap());
            let overfit: Vec<&Value> = metrics["overfit"]
                .as_array()
                .unwrap()
                .iter()
                .map(|o| &o["rebuild"])
                .collect();
            assert_eq!(serde_json::json!(overfit), expected["overfit"]);

            let mut found: Vec<Value> = function["gaps"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|gap| {
                    serde_json::json!({
                        "kind": gap["kind"],
                        "shape": gap["shape"],
                        "divergent": divergent(gap),
                        // What its test fails on.
                        "kills": proposals.iter().find(|p| p["gap"] == gap["id"]).unwrap()["kills"],
                    })
                })
                .collect();
            for gap in expected["gaps"].as_array().unwrap() {
                let at = found.iter().position(|f| {
                    ["kind", "shape", "divergent"]
                        .iter()
                        .all(|key| f[key] == gap[key])
                        // Every planted gap gets a test, which kills all its rebuilds.
                        && f["kills"] == gap["divergent"]
                });
                let at = at.unwrap_or_else(|| panic!("no {gap} in {found:#?}"));
                found.remove(at);
            }
            assert!(
                found.is_empty() || expected["more_gaps"] == true,
                "not expected: {found:#?}"
            );
        }
    }

    /// Every gap as `kind: divergent rebuilds`, sorted.
    fn gaps(&self) -> Vec<String> {
        let mut gaps: Vec<String> = self.classify()["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| {
                format!(
                    "{}: {}",
                    g["kind"].as_str().unwrap(),
                    divergent(g).join(" ")
                )
            })
            .collect();
        gaps.sort();
        gaps
    }
}

/// The entries of `proposals.json`.
fn proposals(dir: &Path) -> Vec<Value> {
    let path = run_dir(dir).join("proposals/proposals.json");
    let report: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    report["proposals"].as_array().unwrap().clone()
}

/// The rebuilds that do not do what the original does on a gap's input, in order.
fn divergent(gap: &Value) -> Vec<&str> {
    let mut divergent: Vec<&str> = gap["behaviors"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|b| b["as_original"] == false)
        .flat_map(|b| b["rebuilds"].as_array().unwrap())
        .map(|r| r.as_str().unwrap())
        .collect();
    divergent.sort_unstable();
    divergent
}

fn diff(name: &str, function: &str) -> Compared {
    let dir = target(name, "");
    ok(dir.path(), &["extract"]);
    ok(dir.path(), &["rebuild"]);
    let output = ok(dir.path(), &["diff"]);
    assert!(output.contains("rebuilds diverge"), "{output}");
    let run = run_dir(dir.path());
    assert!(run.join("original/src/lib.rs").is_file());
    assert!(run.join("harness/src/main.rs").is_file());
    let diverging = diverging_in(&run, function);
    Compared {
        fixture: name.to_owned(),
        dir,
        diverging,
    }
}

// The planted gaps (fixtures/README.md), found by the harness.

#[test]
fn slug_diff() {
    // Non-ASCII dropped, transliterated or kept; two rebuilds treat it as a separator.
    let slug = diff("slug", "crate::slugify");
    assert_eq!(slug.diverging, ["r01", "r02", "r03"]);
    // `é` transliterated or kept; what only one of them drops or keeps.
    assert_eq!(
        slug.gaps(),
        ["ambiguity: r02 r03", "isolated: r01", "isolated: r03"]
    );
    for gap in slug.classify()["gaps"].as_array().unwrap() {
        assert_eq!(gap["shape"], serde_json::json!(["non_ascii"]), "{gap}");
    }
    slug.as_expected();
}

#[test]
fn stats_diff() {
    // The lower and the upper middle, and an average that panics on NaN.
    let stats = diff("stats", "crate::median");
    assert_eq!(stats.diverging, ["r01", "r03", "r04"]);
    // The planted gap comes first: an even length, nothing else special about the input.
    let gap = stats.classify()["gaps"][0].clone();
    assert_eq!(gap["kind"], "ambiguity");
    assert_eq!(gap["shape"], serde_json::json!([]));
    assert_eq!(gap["input_json"][0].as_array().unwrap().len() % 2, 0);
    let behaviors = gap["behaviors"].as_array().unwrap();
    assert_eq!(
        behaviors[0]["rebuilds"],
        serde_json::json!(["r00", "r02", "r04"])
    );
    assert_eq!(behaviors[0]["as_original"], true);
    assert_eq!(behaviors.len(), 3, "{gap}");
    // And the average that panics on NaN.
    assert!(stats.gaps().contains(&"isolated: r04".to_owned()));
    stats.as_expected();
}

#[test]
fn range_diff() {
    // lo > hi: swap, panic, return lo twice; one rebuild does what the original does.
    let range = diff("range", "crate::clamp_range");
    assert_eq!(range.diverging, ["r00", "r01", "r02", "r03"]);
    // Swapping gives the original's answer when the value is at most `hi`.
    assert_eq!(
        range.gaps(),
        ["ambiguity: r00 r01 r02 r03", "ambiguity: r01 r02 r03"]
    );
    for gap in range.classify()["gaps"].as_array().unwrap() {
        let args = &gap["input_json"];
        assert!(args[1].as_i64() > args[2].as_i64(), "{gap}");
    }
    range.as_expected();

    // Two rebuilds return `lo`: with `consensus_k = 2` that is a surprise, without another diff.
    let config = range.dir.path().join("molde.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str("\n[classify]\nconsensus_k = 2\n");
    fs::write(&config, text).unwrap();
    let entry = range.classify();
    assert_eq!(entry["consensus_k"], 2);
    assert_eq!(entry["gaps"][0]["kind"], "surprise");

    // The diff of an older molde has no evaluations.
    let diff_json = run_dir(range.dir.path()).join("diff.json");
    let text = fs::read_to_string(&diff_json).unwrap();
    let old = text.replace("\"schema_version\": 4", "\"schema_version\": 3");
    assert_ne!(old, text);
    fs::write(&diff_json, old).unwrap();
    let err = fails(range.dir.path(), &["classify"]);
    assert!(err.contains("run `molde diff` again"), "{err}");
}

#[test]
fn tight_diff() {
    let tight = diff("tight", "crate::add");
    assert!(tight.diverging.is_empty());
    // A report needs the gaps.
    let err = fails(tight.dir.path(), &["report"]);
    assert!(err.contains("run `molde classify`"), "{err}");
    assert!(tight.gaps().is_empty());

    // The control: fully specified, so its tightness is 1 (SPEC §11).
    let (json, text) = tight.report();
    assert_eq!(json["schema_version"], 1);
    assert_eq!(json["index"]["weighted"], 1.0);
    let metrics = &json["functions"][0]["metrics"];
    assert_eq!(metrics["tightness"], 1.0);
    assert_eq!(metrics["divergence_rate"], 0.0);
    assert!(metrics["interval"]["low"].as_f64().unwrap() < 0.6);
    assert!(
        text.contains("100% of independent implementations"),
        "{text}"
    );
    assert!(text.contains("| Calibration | not run"), "{text}");
    tight.as_expected();
}

#[test]
fn buggy_diff() {
    // Every rebuild applies the 400-year rule the original misses.
    let buggy = diff("buggy", "crate::is_leap");
    assert_eq!(buggy.diverging, ["r00", "r01", "r02", "r03", "r04"]);
    assert_eq!(buggy.gaps(), ["surprise: r00 r01 r02 r03 r04"]);

    let (json, text) = buggy.report();
    let metrics = &json["functions"][0]["metrics"];
    assert_eq!(metrics["tightness"], 0.0);
    assert_eq!(metrics["surprises"], 1);
    // The whole budget is counted, although the search stops at a few divergences. One year in
    // 400 is wrong, more of the inputs since small and literal years come up often.
    for rebuild in metrics["rebuilds"].as_array().unwrap() {
        assert_eq!(rebuild["cases"], 2000, "{rebuild}");
    }
    let rate = metrics["divergence_rate"].as_f64().unwrap();
    assert!(rate > 0.0 && rate < 0.5, "{rate}");
    assert!(
        text.contains("### g00: surprise in `crate::is_leap`"),
        "{text}"
    );

    buggy.as_expected();

    // The proposed file, in a plain copy of the crate and of a rebuild: `cargo test` passes on
    // the original, bug and all, and fails on the rebuild.
    let run = run_dir(buggy.dir.path());
    let file = run.join("proposals/molde_gaps.rs");
    let text = fs::read_to_string(&file).unwrap();
    assert!(text.contains("// molde: surprise — confirm"), "{text}");
    assert!(text.contains("assert!(!buggy::is_leap("), "{text}");
    let passes = |krate: &Path| {
        let copy = tempfile::tempdir().unwrap();
        copy_dir(krate, copy.path());
        fs::create_dir_all(copy.path().join("tests")).unwrap();
        fs::copy(&file, copy.path().join("tests/molde_gaps.rs")).unwrap();
        let out = Command::new("cargo")
            .args(["test", "--test", "molde_gaps"])
            .current_dir(copy.path())
            // In a shared one, cargo takes a copy of the same package for another.
            .env("CARGO_TARGET_DIR", copy.path().join("target"))
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(stdout.contains("running 1 test"), "{stdout}");
        out.status.success()
    };
    assert!(passes(&fixture("buggy")));
    assert!(!passes(&run.join("rebuilds/r00")));
    // Nothing was written in the target crate.
    assert!(!buggy.dir.path().join("tests/molde_gaps.rs").exists());

    // Comparing again discards what was made from the old comparison.
    ok(buggy.dir.path(), &["diff"]);
    assert!(!run.join("report.json").exists());
    assert!(!run.join("proposals").exists());
}

#[test]
fn overfit_diff() {
    // The rebuild that hardcodes the test inputs.
    let overfit = diff("overfit", "crate::fizz");
    assert_eq!(overfit.diverging, ["r04"]);
    // It does not count, so what only it does is no gap.
    let entry = overfit.classify();
    assert_eq!(entry["overfit"], serde_json::json!(["r04"]));
    assert_eq!(entry["gaps"], serde_json::json!([]));
    assert!(entry["set_aside"]["overfit_only"].as_u64().unwrap() > 0);

    let (json, text) = overfit.report();
    let metrics = &json["functions"][0]["metrics"];
    assert_eq!(metrics["tightness"], 1.0);
    assert_eq!(metrics["rebuilds"].as_array().unwrap().len(), 4);
    assert_eq!(metrics["overfit_rate"], 0.2);
    assert_eq!(metrics["overfit"][0]["rebuild"], "r04");
    assert!(text.contains("r04 does not count, it overfits"), "{text}");
    overfit.as_expected();
}

#[test]
fn dur_diff() {
    // Overflow saturates or panics; the other three make it an error, as the original does.
    let dur = diff("dur", "crate::parse_duration");
    assert_eq!(dur.diverging, ["r01", "r02"]);
    assert_eq!(dur.gaps(), ["ambiguity: r01 r02"]);
    dur.as_expected();
}

#[test]
fn proposals_that_do_not_compile_or_kill_the_process() {
    let dir = tempfile::tempdir().unwrap();
    let write = |path: &str, text: &str| {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    // The crate names its integration tests itself, and `Pair` has no `PartialEq`.
    write(
        "Cargo.toml",
        "[package]\nname = \"two-things\"\nversion = \"0.1.0\"\nedition = \"2015\"\n\
         autotests = false\n",
    );
    let code = |pair: &str, twice: &str| {
        format!(
            "#[derive(Debug)]\npub struct Pair {{\n    pub a: u8,\n    pub b: u8,\n}}\n\n\
             pub fn pair(x: u8) -> Pair {{\n    {pair}\n}}\n\n\
             pub fn twice(x: u8) -> u8 {{\n    {twice}\n}}\n"
        )
    };
    let tests = "\n#[test]\nfn works() {\n    assert_eq!(pair(1).b, 1);\n    \
                 assert_eq!(twice(2), 4);\n}\n";
    let (pair, twice) = ("Pair { a: x, b: x }", "x.saturating_mul(2)");
    write("src/lib.rs", &(code(pair, twice) + tests));
    write("rebuilds/01-same/src/lib.rs", &code(pair, twice));
    write(
        "rebuilds/02-differs/src/lib.rs",
        &code(
            "Pair { a: x.min(9), b: x }",
            "if x > 127 { std::process::abort() } x * 2",
        ),
    );
    write(
        "molde.toml",
        "[rebuild]\nagents = [\"mock\"]\nhidden_ratio = 0.0\nobfuscate = \"off\"\n\n\
         [sandbox]\nbackend = \"none\"\n",
    );
    ok(dir.path(), &["extract"]);
    ok(dir.path(), &["rebuild", "-n", "2"]);
    ok(dir.path(), &["diff"]);
    let err = fails(dir.path(), &["propose"]);
    assert!(err.contains("then `molde classify`"), "{err}");
    ok(dir.path(), &["classify"]);
    let out = ok(dir.path(), &["propose"]);
    assert!(out.contains("accepted a test for 1 of 2 gaps"), "{out}");
    let proposals = proposals(dir.path());
    assert_eq!(proposals[0]["function"], "crate::pair");
    assert_eq!(proposals[0]["verdict"], "rejected");
    let reason = proposals[0]["reason"].as_str().unwrap();
    assert!(reason.contains("does not compile"), "{reason}");
    // The rebuild's process dies, so its test has no result: it still fails there.
    assert_eq!(proposals[1]["function"], "crate::twice");
    assert_eq!(proposals[1]["kills"], serde_json::json!(["r01"]));
    // The file is the one that was checked: edition 2015 needs the `extern crate`.
    let file = run_dir(dir.path()).join("proposals/molde_gaps.rs");
    let text = fs::read_to_string(file).unwrap();
    assert!(text.starts_with("extern crate two_things;\n"), "{text}");
}

#[test]
fn normalizers_added_after_the_rebuilds_apply() {
    let dir = target("stats", "");
    ok(dir.path(), &["extract"]);
    ok(dir.path(), &["rebuild"]);
    let divergences = |run: &Path, rebuild: &str| -> Vec<Value> {
        fs::read_to_string(run.join("divergences.jsonl"))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .filter(|d| d["function"] == "crate::median" && d["rebuild"] == rebuild)
            .collect()
    };
    // The rebuild that sorts with `partial_cmp` puts `-0.0` and `0.0` in the order it found
    // them, and panics on NaN.
    ok(dir.path(), &["diff"]);
    let plain = divergences(&run_dir(dir.path()), "r04");
    assert!(
        plain.iter().any(|d| d["rebuilt"].get("value").is_some()),
        "{plain:?}"
    );

    // Zero ULPs: `-0.0` and `0.0` agree, so only the panics are left.
    let mut config = fs::read_to_string(dir.path().join("molde.toml")).unwrap();
    config.push_str(
        "\n[diff.normalize.\"crate::median\"]\nfloat_ulps = 0\n\
         \n[diff.normalize.\"crate::nothing\"]\nunordered = true\n",
    );
    fs::write(dir.path().join("molde.toml"), config).unwrap();
    // A second diff of the same run writes diff.json and divergences.jsonl again.
    let out = molde(dir.path(), &["diff"]);
    assert!(out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("[diff.normalize.\"crate::nothing\"] names no function"),
        "{stderr}"
    );
    let run = run_dir(dir.path());
    let relaxed = divergences(&run, "r04");
    assert!(!relaxed.is_empty());
    for d in &relaxed {
        assert!(d["rebuilt"].get("panic").is_some(), "{d}");
        assert!(d["input"].as_str().unwrap().contains("NaN"), "{d}");
    }
    let report: Value =
        serde_json::from_str(&fs::read_to_string(run.join("diff.json")).unwrap()).unwrap();
    let median = report["targets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["path"] == "crate::median")
        .unwrap();
    assert_eq!(median["normalize"], serde_json::json!({"float_ulps": 0}));
}

#[test]
fn diff_needs_successful_rebuilds() {
    let dir = target("tight", "");
    ok(dir.path(), &["extract"]);
    let err = fails(dir.path(), &["diff"]);
    assert!(err.contains("run `molde rebuild` first"), "{err}");
}

#[test]
fn calibrate_checks_the_harness_against_the_original_and_its_mutants() {
    let dir = target("slug", "");
    ok(dir.path(), &["extract"]);
    // No rebuild needed: the calibration is about the original alone.
    let out = ok(dir.path(), &["calibrate"]);
    assert!(
        out.contains("crate::slugify: calibrated: caught 5 of 6 mutants"),
        "{out}"
    );
    // `pending_hyphen` starting `true` changes nothing: an equivalent mutant.
    assert!(
        out.contains("survived: line 23, `false` to `true`"),
        "{out}"
    );
    let run = run_dir(dir.path());
    let report: Value =
        serde_json::from_str(&fs::read_to_string(run.join("calibration.json")).unwrap()).unwrap();
    let slugify = &report["targets"][0];
    assert_eq!(slugify["verdict"]["verdict"], "calibrated");
    assert_eq!(slugify["identity"]["divergences"], 0);
    assert_eq!(slugify["identity"]["cases"], 2000);
    assert_eq!(slugify["mutants"].as_array().unwrap().len(), 6);

    // Asking for every mutant: the equivalent one fails the calibration, with exit code 3.
    let mut config = fs::read_to_string(dir.path().join("molde.toml")).unwrap();
    config.push_str("\n[calibrate]\nmin_kill_rate = 1.0\n");
    fs::write(dir.path().join("molde.toml"), config).unwrap();
    let out = molde(dir.path(), &["calibrate"]);
    assert_eq!(out.status.code(), Some(3));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("weak generator: caught 5 of 6 mutants (83%, below 100%)"),
        "{stdout}"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("calibration failed"), "{stderr}");
}

#[test]
fn mutants_that_do_not_compile_are_left_out() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"greet\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    // `String - &str` and a `RangeInclusive` where a `Range` is declared do not compile.
    fs::write(
        dir.path().join("src/lib.rs"),
        "//! Greetings.\n\n\
         /// Greets `name`, with a count.\n\
         pub fn greet(name: &str, n: u32) -> String {\n\
         \x20   let s = String::from(\"hi \") + name;\n\
         \x20   let r: std::ops::Range<u32> = 0..n;\n\
         \x20   format!(\"{s} {}\", r.len())\n\
         }\n\n\
         #[test]\n\
         fn greets() {\n\
         \x20   assert_eq!(greet(\"bo\", 2), \"hi bo 2\");\n\
         }\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("molde.toml"),
        "[rebuild]\nagents = [\"mock\"]\nhidden_ratio = 0.0\nobfuscate = \"off\"\n\n\
         [sandbox]\nbackend = \"none\"\n",
    )
    .unwrap();
    ok(dir.path(), &["extract"]);
    let out = ok(dir.path(), &["calibrate"]);
    assert!(
        out.contains("crate::greet: calibrated: caught 1 of 1 mutants (2 more did not compile)"),
        "{out}"
    );
    let report: Value = serde_json::from_str(
        &fs::read_to_string(run_dir(dir.path()).join("calibration.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(report["targets"][0]["dropped"], 2);
    assert_eq!(report["targets"][0]["mutants"][0]["change"], "0 to 1");
}
