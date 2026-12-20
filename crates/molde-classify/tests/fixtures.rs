//! The literal heuristic on the fixtures' pre-written rebuilds (SPEC.md §11): only the overfit
//! fixture's hardcoded FizzBuzz is caught.

#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};

use molde_classify::{TargetRef, find_hardcoding, visible_test_literals};
use molde_extract::{CrateSource, FnFilter, TargetKind, select};

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

fn targets(root: &Path) -> Vec<TargetRef> {
    let source = CrateSource::load(root).unwrap();
    select(&source, &FnFilter::all())
        .into_iter()
        .map(|t| TargetRef {
            name: t.path.rsplit("::").next().unwrap().to_owned(),
            self_ty: match t.kind {
                TargetKind::Free => None,
                TargetKind::Associated { self_ty } => Some(self_ty),
            },
            path: t.path,
            file: t.file,
        })
        .collect()
}

#[test]
fn only_the_hardcoded_rebuild_is_caught() {
    let mut caught = Vec::new();
    let mut fixtures: Vec<PathBuf> = fs::read_dir(fixtures_dir())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.join("Cargo.toml").is_file())
        .collect();
    fixtures.sort();
    assert_eq!(fixtures.len(), 7);
    for fixture in &fixtures {
        // The fixture's whole suite, as visible tests.
        let literals = visible_test_literals(fixture).unwrap();
        assert!(!literals.is_empty());
        let targets = targets(fixture);
        let mut rebuilds: Vec<PathBuf> = fs::read_dir(fixture.join("rebuilds"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        rebuilds.sort();
        assert_eq!(rebuilds.len(), 5);
        for rebuild in rebuilds {
            for found in find_hardcoding(&rebuild, &targets, &literals).unwrap() {
                let literals: Vec<String> =
                    found.literals.iter().map(|l| l.literal.clone()).collect();
                caught.push((
                    rebuild.file_name().unwrap().to_string_lossy().into_owned(),
                    found.function,
                    literals,
                ));
            }
        }
    }
    let expected = vec![(
        "05-hardcoded".to_owned(),
        "crate::fizz".to_owned(),
        ["3", "5", "9", "10", "15", "30"].map(String::from).to_vec(),
    )];
    assert_eq!(caught, expected);
}
