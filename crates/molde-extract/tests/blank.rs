//! The blank crates and hidden tests of the fixtures (SPEC §5.1.3–5). Acceptance: `cargo check`
//! passes on each, at every blindness level, tests included.

// Test helpers may panic: SPEC §15 only bans unwrap()/expect() in library code.
#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use molde_core::config::Blindness;
use molde_extract::{
    BlankCrate, BlankOptions, BlankReason, ExtractReport, FnAction, FnFilter, HIDDEN_MANIFEST,
    HiddenManifest, TestGroup, blank_crate, doctests_as_tests,
};

const FIXTURES: &[&str] = &["buggy", "dur", "overfit", "range", "slug", "stats", "tight"];
const LEVELS: [Blindness; 3] = [Blindness::L0, Blindness::L1, Blindness::L2];

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures")
        .join(name)
}

fn options(level: Blindness) -> BlankOptions {
    BlankOptions {
        filter: FnFilter::all(),
        blindness: level,
        hidden_ratio: 0.2,
        seed: 42,
        obfuscate: false,
    }
}

/// Blanks a fixture into `out`, with its hidden tests in `out`'s sibling `<out>.hidden`.
fn blank(name: &str, level: Blindness, out: &Path) -> BlankCrate {
    blank_crate(&fixture(name), out, &hidden_dir(out), &options(level)).unwrap()
}

fn hidden_dir(out: &Path) -> PathBuf {
    out.with_extension("hidden")
}

fn read(dir: &Path, path: &str) -> String {
    fs::read_to_string(dir.join(path)).unwrap()
}

#[test]
fn every_blank_fixture_passes_cargo_check_with_its_tests() {
    let work = tempfile::tempdir().unwrap();
    let target_dir = work.path().join("target");
    let cargo = cargo();
    for name in FIXTURES {
        for level in LEVELS {
            let out = work.path().join(format!("{name}-{level:?}"));
            blank(name, level, &out);
            let output = Command::new(&cargo)
                .args(["check", "--all-targets", "--offline", "--quiet"])
                .current_dir(&out)
                .env("CARGO_TARGET_DIR", &target_dir)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{name} at {level:?}:\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}

#[test]
fn slug_is_blanked_and_its_helper_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("blank");
    let result = blank("slug", Blindness::L0, &out);
    let lib = read(&out, "src/lib.rs");
    assert!(
        lib.contains("pub fn slugify(input: &str) -> String {\n    todo!()\n}"),
        "{lib}"
    );
    assert!(!lib.contains("fold"), "{lib}");
    assert!(!lib.contains("//"), "no comments or docs at L0: {lib}");
    assert!(lib.contains("#[test]"), "visible tests stay: {lib}");
    let changes: Vec<(&str, FnAction)> = result
        .changes
        .iter()
        .map(|c| (c.path.as_str(), c.action))
        .collect();
    assert_eq!(
        changes,
        [
            ("crate::slugify", FnAction::Blanked(BlankReason::Target)),
            ("crate::fold", FnAction::Deleted),
        ]
    );
}

/// What the agents could read of a target goes to `extract.json`: its own body, when
/// `todo!()` would not compile there, and the kept functions that it uses.
#[test]
fn the_report_says_what_the_agents_could_read() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("crate");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(
        root.join("src/lib.rs"),
        "pub const SIZE: u8 = double(2);\n\
         pub const fn double(x: u8) -> u8 { x * 2 }\n\
         pub struct Meter(u8);\n\
         impl Meter { pub fn read(&self) -> u8 { clamp(self.0) } }\n\
         pub fn level(x: u8) -> u8 { clamp(x) }\n\
         pub fn plain(x: u8) -> u8 { x }\n\
         fn clamp(x: u8) -> u8 { x.min(9) }\n",
    )
    .unwrap();
    let out = dir.path().join("blank");
    let blank = blank_crate(&root, &out, &hidden_dir(&out), &options(Blindness::L0)).unwrap();
    let report = ExtractReport::new(&blank);
    let seen: Vec<(&str, bool, &[String])> = report
        .targets
        .iter()
        .map(|t| {
            assert!(t.body_nodes > 0, "{}", t.path);
            (t.path.as_str(), report.body_kept(t), &t.leaked_helpers[..])
        })
        .collect();
    let clamp = ["crate::clamp".to_owned()];
    assert_eq!(
        seen,
        [
            ("crate::double", true, &[][..]),
            ("crate::level", false, &clamp[..]),
            ("crate::plain", false, &[][..]),
        ]
    );
}

#[test]
fn dur_keeps_its_error_type_and_blanks_the_display_impl() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("blank");
    let result = blank("dur", Blindness::L0, &out);
    let lib = read(&out, "src/lib.rs");
    assert!(lib.contains("pub use error::ParseError;"), "{lib}");
    assert!(!lib.contains("unit_seconds"), "{lib}");
    let error = read(&out, "src/error.rs");
    assert!(error.contains("UnknownUnit(char)"), "{error}");
    assert!(
        !error.contains("unknown unit"),
        "the Display text is gone: {error}"
    );
    assert!(error.contains("todo!()"), "{error}");
    let actions: Vec<FnAction> = result.changes.iter().map(|c| c.action).collect();
    assert_eq!(
        actions,
        [
            FnAction::Blanked(BlankReason::Target),
            FnAction::Deleted,
            FnAction::Blanked(BlankReason::TraitImpl),
        ]
    );
}

#[test]
fn docs_follow_the_blindness_level() {
    for (level, docs) in [
        (Blindness::L0, false),
        (Blindness::L1, true),
        (Blindness::L2, true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("blank");
        blank("stats", level, &out);
        let lib = read(&out, "src/lib.rs");
        assert_eq!(
            lib.contains("/// The median of `values`"),
            docs,
            "{level:?}: {lib}"
        );
        assert_eq!(
            lib.contains("//! Summary statistics."),
            docs,
            "{level:?}: {lib}"
        );
        assert!(!lib.contains("Planted"), "{level:?}: {lib}");
        assert!(!lib.contains("sorted_copy"), "{level:?}: {lib}");
    }
}

#[test]
fn l1_keeps_docs_of_public_items_in_private_modules() {
    // `ParseError` is declared in the private module `error` and re-exported.
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("blank");
    blank("dur", Blindness::L1, &out);
    let error = read(&out, "src/error.rs");
    assert!(
        error.contains("/// Why a duration could not be parsed."),
        "{error}"
    );
    assert!(error.contains("/// The input is empty."), "{error}");
}

#[test]
fn the_manifest_is_standalone() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("blank");
    blank("range", Blindness::L0, &out);
    let manifest: toml::Table = read(&out, "Cargo.toml").parse().unwrap();
    assert!(manifest.contains_key("workspace"));
    assert_eq!(manifest["package"]["name"].as_str(), Some("range"));
}

#[test]
fn refuses_to_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("blank");
    blank("range", Blindness::L0, &out);
    let other = dir.path().join("other");
    let err = blank_crate(&fixture("range"), &out, &other, &options(Blindness::L0));
    assert!(err.is_err());
    let err = blank_crate(
        &fixture("range"),
        &other,
        &hidden_dir(&out),
        &options(Blindness::L0),
    );
    assert!(err.is_err());
}

fn cargo() -> String {
    std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned())
}

#[test]
fn dur_splits_each_group_and_records_the_hidden_tests() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("blank");
    let result = blank("dur", Blindness::L0, &out);
    let count = |group: TestGroup, hidden: bool| {
        result
            .tests
            .iter()
            .filter(|t| t.group == group && t.hidden == hidden)
            .count()
    };
    // 10 unit tests, 3 integration tests, 2 doctests (the `text` block is not one); 20% hidden,
    // rounded, per group.
    assert_eq!(
        (count(TestGroup::Unit, false), count(TestGroup::Unit, true)),
        (8, 2)
    );
    assert_eq!(
        (
            count(TestGroup::Integration, false),
            count(TestGroup::Integration, true)
        ),
        (2, 1)
    );
    assert_eq!(
        (
            count(TestGroup::Doctest, false),
            count(TestGroup::Doctest, true)
        ),
        (2, 0)
    );
    assert!(result.unconverted_doctests.is_empty());

    let manifest: HiddenManifest =
        serde_json::from_str(&read(&hidden_dir(&out), HIDDEN_MANIFEST)).unwrap();
    assert_eq!(manifest.tests.len(), 3);
    for hidden in &manifest.tests {
        let name = hidden.id.rsplit("::").next().unwrap();
        let file = read(&out, hidden.file.to_str().unwrap());
        assert!(
            !file.contains(&format!("fn {name}()")),
            "{} is still visible",
            hidden.id
        );
        assert!(
            hidden.source.contains(&format!("fn {name}()")),
            "{}",
            hidden.source
        );
        match hidden.group {
            TestGroup::Unit => {
                assert_eq!(hidden.file, PathBuf::from("src/lib.rs"));
                assert_eq!(hidden.module, ["tests"]);
            }
            TestGroup::Integration => {
                assert_eq!(hidden.file, PathBuf::from("tests/api.rs"));
                assert!(hidden.module.is_empty());
            }
            TestGroup::Doctest => unreachable!(),
        }
    }

    let doctests = read(&out, "tests/molde_doctests.rs");
    assert!(
        doctests.contains("fn doctest_parse_duration_0()"),
        "{doctests}"
    );
    assert!(
        doctests.contains("#[should_panic]\nfn doctest_parse_duration_1()"),
        "{doctests}"
    );
}

#[test]
fn the_visible_tests_are_the_same_at_every_level() {
    let dir = tempfile::tempdir().unwrap();
    let mut seen = Vec::new();
    for level in LEVELS {
        let out = dir.path().join(format!("{level:?}"));
        let result = blank("slug", level, &out);
        seen.push((
            result.tests.clone(),
            read(&out, "tests/molde_doctests.rs"),
            read(&hidden_dir(&out), HIDDEN_MANIFEST),
        ));
    }
    assert_eq!(seen[0], seen[1]);
    assert_eq!(seen[1], seen[2]);
}

#[test]
fn kept_docs_lose_their_doctests_but_not_their_prose() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("blank");
    blank("dur", Blindness::L1, &out);
    let lib = read(&out, "src/lib.rs");
    assert!(
        lib.contains("/// Units are `s`, `m`, `h` and `d`."),
        "{lib}"
    );
    assert!(!lib.contains("parse_duration(\"1h1s\")"), "{lib}");
    assert!(!lib.contains("should_panic"), "{lib}");
    assert!(
        lib.contains("/// ```text\n/// 90s, 5m, 1h30m, 2d\n/// ```"),
        "{lib}"
    );
}

#[test]
fn converted_doctests_pass_against_the_original() {
    let work = tempfile::tempdir().unwrap();
    for name in ["slug", "dur"] {
        let copy = work.path().join(name);
        copy_dir(&fixture(name), &copy);
        let (text, unconverted) = doctests_as_tests(&copy).unwrap();
        assert!(unconverted.is_empty(), "{name}: {unconverted:?}");
        fs::create_dir_all(copy.join("tests")).unwrap();
        fs::write(copy.join("tests/molde_doctests.rs"), text).unwrap();
        let output = Command::new(cargo())
            .args(["test", "--offline", "--quiet", "--test", "molde_doctests"])
            .current_dir(&copy)
            .env("CARGO_TARGET_DIR", work.path().join("target"))
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{name}:\n{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(stdout.contains("2 passed"), "{name}: {stdout}");
    }
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == "target" || name == "Cargo.lock" {
            continue;
        }
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &to.join(name));
        } else {
            fs::copy(entry.path(), to.join(name)).unwrap();
        }
    }
}

/// Every Rust file under `dir`, with its path relative to `dir`.
fn rust_sources(dir: &Path) -> Vec<(PathBuf, String)> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(current) = pending.pop() {
        for entry in fs::read_dir(&current).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                if path.file_name().is_some_and(|n| n != "target") {
                    pending.push(path);
                }
            } else if path.extension().is_some_and(|e| e == "rs") {
                let text = fs::read_to_string(&path).unwrap();
                found.push((path.strip_prefix(dir).unwrap().to_path_buf(), text));
            }
        }
    }
    found.sort();
    found
}

#[test]
fn obfuscated_fixtures_still_compile_with_their_visible_tests() {
    let work = tempfile::tempdir().unwrap();
    let target_dir = work.path().join("target");
    for name in FIXTURES {
        for level in LEVELS {
            let out = work.path().join(format!("{name}-{level:?}"));
            let options = BlankOptions {
                obfuscate: true,
                ..options(level)
            };
            let result = blank_crate(&fixture(name), &out, &hidden_dir(&out), &options).unwrap();
            assert!(result.renames.is_some());
            let output = Command::new(cargo())
                .args(["check", "--all-targets", "--offline", "--quiet"])
                .current_dir(&out)
                .env("CARGO_TARGET_DIR", &target_dir)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{name} at {level:?}:\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}

#[test]
fn obfuscation_keeps_behavior() {
    // With no function selected, nothing is blanked but trait impls (and the fixtures other than
    // `dur` have none), so the visible tests of the obfuscated crate must pass.
    let work = tempfile::tempdir().unwrap();
    let target_dir = work.path().join("target");
    let nothing = FnFilter::new(&["crate::no_such_function"], &[] as &[&str]).unwrap();
    for name in FIXTURES.iter().filter(|n| **n != "dur") {
        let out = work.path().join(name);
        let options = BlankOptions {
            filter: nothing.clone(),
            obfuscate: true,
            ..options(Blindness::L1)
        };
        blank_crate(&fixture(name), &out, &hidden_dir(&out), &options).unwrap();
        let output = Command::new(cargo())
            .args(["test", "--offline", "--quiet"])
            .current_dir(&out)
            .env("CARGO_TARGET_DIR", &target_dir)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{name}:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn obfuscated_dur_shows_none_of_its_names() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("blank");
    let options = BlankOptions {
        obfuscate: true,
        ..options(Blindness::L1)
    };
    let result = blank_crate(&fixture("dur"), &out, &hidden_dir(&out), &options).unwrap();
    let map = result.renames.unwrap();
    assert_eq!(map.crate_name, "dur");
    assert_eq!(map.path("dur::parse_duration"), "target_crate::fn_1");

    let sources = rust_sources(&out);
    let files: Vec<&Path> = sources.iter().map(|(p, _)| p.as_path()).collect();
    assert!(files.contains(&Path::new("tests/test1.rs")), "{files:?}");
    for (path, text) in &sources {
        for name in [
            "parse_duration",
            "MissingNumber",
            "dur::",
            "a_day_and_a_half",
        ] {
            assert!(
                !text.contains(name),
                "{name} in {}:\n{text}",
                path.display()
            );
        }
    }
    // `std::string::ParseError` exists, so the name may refer to std somewhere: it stays.
    assert!(!map.idents.contains_key("ParseError"));
    assert!(read(&out, "src/error.rs").contains("pub enum ParseError"));
    let manifest = read(&out, "Cargo.toml");
    assert!(manifest.contains("name = \"target_crate\""), "{manifest}");

    let hidden: HiddenManifest =
        serde_json::from_str(&read(&hidden_dir(&out), HIDDEN_MANIFEST)).unwrap();
    assert!(hidden.obfuscated);
    for test in &hidden.tests {
        assert!(!test.source.contains("parse_duration"), "{}", test.source);
        assert!(
            !test.file.starts_with("tests/api"),
            "{}",
            test.file.display()
        );
    }
}
