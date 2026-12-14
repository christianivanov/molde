//! Target selection on the fixtures of SPEC §11.

use std::fs;
use std::path::{Path, PathBuf};

use molde_core::config::TargetConfig;
use molde_extract::{CrateSource, Eligibility, FnFilter, TargetKind, select};

/// Each fixture and the one function it is about (SPEC §11).
const FIXTURES: &[(&str, &str)] = &[
    ("buggy", "crate::is_leap"),
    ("dur", "crate::parse_duration"),
    ("overfit", "crate::fizz"),
    ("range", "crate::clamp_range"),
    ("slug", "crate::slugify"),
    ("stats", "crate::median"),
    ("tight", "crate::add"),
];

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

#[test]
fn every_fixture_is_listed() {
    let mut on_disk: Vec<String> = fs::read_dir(fixtures_dir())
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.path().join("Cargo.toml").is_file())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    on_disk.sort();
    let listed: Vec<&str> = FIXTURES.iter().map(|(name, _)| *name).collect();
    assert_eq!(on_disk, listed);
}

#[test]
fn each_fixture_has_exactly_its_function_as_an_eligible_target() {
    let filter = FnFilter::from_config(&TargetConfig::default()).unwrap();
    for (name, function) in FIXTURES {
        let source = CrateSource::load(&fixtures_dir().join(name)).unwrap();
        let targets = select(&source, &filter);
        assert_eq!(targets.len(), 1, "{name}: {targets:#?}");
        let target = &targets[0];
        assert_eq!(target.path, *function, "{name}");
        assert_eq!(target.public_path.as_deref(), Some(*function), "{name}");
        assert_eq!(target.kind, TargetKind::Free, "{name}");
        assert_eq!(target.file, PathBuf::from("src/lib.rs"), "{name}");
        assert_eq!(target.eligibility, Eligibility::Eligible, "{name}");
    }
}

#[test]
fn reports_where_the_function_is() {
    let source = CrateSource::load(&fixtures_dir().join("slug")).unwrap();
    let targets = select(&source, &FnFilter::all());
    let text = fs::read_to_string(fixtures_dir().join("slug/src/lib.rs")).unwrap();
    let line = text
        .lines()
        .position(|l| l.starts_with("pub fn slugify"))
        .unwrap()
        + 1;
    assert_eq!(targets[0].line, line);
}

#[test]
fn dur_error_type_is_reached_through_its_reexport() {
    // `ParseError` lives in the private module `error` and is re-exported at the root. It is a
    // fully public enum, so `Result<u64, ParseError>` is eligible.
    let source = CrateSource::load(&fixtures_dir().join("dur")).unwrap();
    let modules: Vec<String> = source.modules().iter().map(|m| m.path_string()).collect();
    assert_eq!(modules, ["crate", "crate::error", "crate::tests"]);
    assert!(source.modules()[2].cfg_test);
    let targets = select(&source, &FnFilter::all());
    assert!(targets[0].eligibility.is_eligible());
}

#[test]
fn excluding_the_function_leaves_nothing() {
    let source = CrateSource::load(&fixtures_dir().join("stats")).unwrap();
    let filter = FnFilter::new(&["crate::**"], &["crate::median"]).unwrap();
    assert!(select(&source, &filter).is_empty());
}
