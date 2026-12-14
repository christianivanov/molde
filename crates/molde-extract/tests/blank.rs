//! The blank crates of the fixtures (SPEC §5.1.3–4). Acceptance: `cargo check` passes on each, at
//! every blindness level, tests included.

// Test helpers may panic: SPEC §15 only bans unwrap()/expect() in library code.
#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use molde_core::config::Blindness;
use molde_extract::{BlankCrate, BlankOptions, BlankReason, FnAction, FnFilter, blank_crate};

const FIXTURES: &[&str] = &["buggy", "dur", "overfit", "range", "slug", "stats", "tight"];
const LEVELS: [Blindness; 3] = [Blindness::L0, Blindness::L1, Blindness::L2];

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures")
        .join(name)
}

fn blank(name: &str, level: Blindness, out: &Path) -> BlankCrate {
    let options = BlankOptions {
        filter: FnFilter::all(),
        blindness: level,
    };
    blank_crate(&fixture(name), out, &options).unwrap()
}

fn read(dir: &Path, path: &str) -> String {
    fs::read_to_string(dir.join(path)).unwrap()
}

#[test]
fn every_blank_fixture_passes_cargo_check_with_its_tests() {
    let work = tempfile::tempdir().unwrap();
    let target_dir = work.path().join("target");
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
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
    let result = blank("slug", Blindness::L0, dir.path());
    let lib = read(dir.path(), "src/lib.rs");
    assert!(
        lib.contains("pub fn slugify(input: &str) -> String {\n    todo!()\n}"),
        "{lib}"
    );
    assert!(!lib.contains("fold"), "{lib}");
    assert!(!lib.contains("//"), "no comments or docs at L0: {lib}");
    assert!(
        lib.contains("fn lowercases_and_joins_words()"),
        "tests stay: {lib}"
    );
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

#[test]
fn dur_keeps_its_error_type_and_blanks_the_display_impl() {
    let dir = tempfile::tempdir().unwrap();
    let result = blank("dur", Blindness::L0, dir.path());
    let lib = read(dir.path(), "src/lib.rs");
    assert!(lib.contains("pub use error::ParseError;"), "{lib}");
    assert!(!lib.contains("unit_seconds"), "{lib}");
    let error = read(dir.path(), "src/error.rs");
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
        blank("stats", level, dir.path());
        let lib = read(dir.path(), "src/lib.rs");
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
    blank("dur", Blindness::L1, dir.path());
    let error = read(dir.path(), "src/error.rs");
    assert!(
        error.contains("/// Why a duration could not be parsed."),
        "{error}"
    );
    assert!(error.contains("/// The input is empty."), "{error}");
}

#[test]
fn the_manifest_is_standalone() {
    let dir = tempfile::tempdir().unwrap();
    blank("range", Blindness::L0, dir.path());
    let manifest: toml::Table = read(dir.path(), "Cargo.toml").parse().unwrap();
    assert!(manifest.contains_key("workspace"));
    assert_eq!(manifest["package"]["name"].as_str(), Some("range"));
}

#[test]
fn refuses_to_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    blank("range", Blindness::L0, dir.path());
    let options = BlankOptions {
        filter: FnFilter::all(),
        blindness: Blindness::L0,
    };
    assert!(blank_crate(&fixture("range"), dir.path(), &options).is_err());
}
