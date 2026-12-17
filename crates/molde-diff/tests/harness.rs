//! The harness end to end: an original and two rebuilds, generated, built and run in a local
//! sandbox. Needs the network the first time, to fetch proptest.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::Path;
use std::time::Duration;

use molde_diff::{
    End, Observation, PairArgs, Planned, Side, Sizes, build, fetch_dependencies, generate,
    pair_seed, plan, run_pair,
};
use molde_extract::{CrateSource, ExtractReport, FnFilter, TargetEntry, select, user_types};
use molde_sandbox::{Limits, Sandbox};

const ORIGINAL: &str = r#"
use std::collections::HashMap;

pub fn half(x: i32) -> i32 { x / 2 }
pub fn first_word(s: &str) -> &str { s.split(' ').next().unwrap_or("") }
pub fn add(a: u8, b: u8) -> u8 { a + b }
pub fn spin(n: u8) -> u8 { n }
pub fn deep(n: u32) -> u32 { n }
pub fn tally(words: &[String]) -> HashMap<String, usize> {
    let mut counts = HashMap::new();
    for w in words { *counts.entry(w.clone()).or_insert(0) += 1; }
    counts
}
pub fn custom(e: Error) -> u8 { 0 }
pub enum Error { Bad }

// Crate types without `Clone` or `Debug`, one of them recursive.
pub struct Point { pub x: i32, pub y: i32 }
pub enum Shape { Dot(Point), Poly { points: Vec<Point> }, Group(Vec<Shape>) }

pub fn leftmost(s: &Shape) -> Option<Point> {
    match s {
        Shape::Dot(p) => Some(Point { x: p.x, y: p.y }),
        Shape::Poly { points } => points.iter().min_by_key(|p| p.x).map(|p| Point { x: p.x, y: p.y }),
        Shape::Group(g) => g.iter().filter_map(leftmost).min_by_key(|p| p.x),
    }
}
pub fn nesting(s: &Shape) -> usize {
    match s { Shape::Group(g) => 1 + g.iter().map(nesting).max().unwrap_or(0), _ => 0 }
}
"#;

/// Differs from the original on every function but `first_word`, `tally`, `custom` and
/// `leftmost`.
const DIVERGENT: &str = r#"
use std::collections::HashMap;

pub fn half(x: i32) -> i32 { x >> 1 }
pub fn first_word(s: &str) -> &str { s.split(' ').next().unwrap_or("") }
pub fn add(a: u8, b: u8) -> u8 { a.wrapping_add(b) }
pub fn spin(n: u8) -> u8 { if n % 16 == 7 { loop { std::hint::spin_loop() } } n }
pub fn deep(n: u32) -> u32 { if n % 4 == 3 { std::process::abort() } n }
pub fn tally(words: &[String]) -> HashMap<String, usize> {
    let mut counts = HashMap::new();
    for w in words.iter().rev() { *counts.entry(w.clone()).or_insert(0) += 1; }
    counts
}
pub fn custom(e: Error) -> u8 { 0 }
pub enum Error { Bad }

// Crate types without `Clone` or `Debug`, one of them recursive.
pub struct Point { pub x: i32, pub y: i32 }
pub enum Shape { Dot(Point), Poly { points: Vec<Point> }, Group(Vec<Shape>) }

pub fn leftmost(s: &Shape) -> Option<Point> {
    match s {
        Shape::Dot(p) => Some(Point { x: p.x, y: p.y }),
        Shape::Poly { points } => points.iter().min_by_key(|p| p.x).map(|p| Point { x: p.x, y: p.y }),
        Shape::Group(g) => g.iter().filter_map(leftmost).min_by_key(|p| p.x),
    }
}
pub fn nesting(s: &Shape) -> usize {
    match s { Shape::Group(g) => 1 + g.iter().map(nesting).sum::<usize>(), _ => 0 }
}
"#;

fn write_crate(dir: &Path, package: &str, lib: &str) {
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(
        dir.join("Cargo.toml"),
        format!("[package]\nname = \"{package}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n"),
    )
    .unwrap();
    fs::write(dir.join("src/lib.rs"), lib).unwrap();
}

#[test]
fn the_harness_tells_rebuilds_apart() {
    let tmp = tempfile::tempdir().unwrap();
    let original = tmp.path().join("original");
    let same = tmp.path().join("r00");
    let divergent = tmp.path().join("r01");
    write_crate(&original, "calc", ORIGINAL);
    write_crate(&same, "calc", ORIGINAL);
    write_crate(&divergent, "calc", DIVERGENT);

    let source = CrateSource::load(&original).unwrap();
    let selected = select(&source, &FnFilter::all());
    let report = ExtractReport {
        schema_version: 1,
        targets: selected.iter().map(TargetEntry::from).collect(),
        types: user_types(&source, &selected),
        changes: Vec::new(),
        tests: Vec::new(),
        unconverted_doctests: Vec::new(),
        renames: None,
    };
    let planned = plan(&report);
    let mut targets = Vec::new();
    for p in planned {
        match p {
            Planned::Exercised(t) => targets.push(t),
            Planned::Skipped { path, reason } => panic!("{path}: {reason}"),
        }
    }
    let names: Vec<&str> = targets.iter().map(|t| t.path.as_str()).collect();
    assert_eq!(
        names,
        [
            "crate::half",
            "crate::first_word",
            "crate::add",
            "crate::spin",
            "crate::deep",
            "crate::tally",
            "crate::custom",
            "crate::leftmost",
            "crate::nesting"
        ]
    );

    let harness = tmp.path().join("harness");
    let spec = molde_diff::HarnessSpec {
        original: &original,
        rebuilds: vec![("r00".into(), &same), ("r01".into(), &divergent)],
        targets: targets.clone(),
        types: &report.types,
        renames: None,
        sizes: Sizes {
            max_collection_len: 8,
            max_string_len: 16,
        },
    };
    generate(&spec, &harness).unwrap();
    fetch_dependencies(&harness).unwrap();
    let mut sandbox =
        Sandbox::local(&harness, Limits::default(), Duration::from_secs(1800)).unwrap();
    build(&mut sandbox).unwrap();

    let run = |sandbox: &mut Sandbox, target: usize, rebuild: &str| {
        let path = &targets[target].path;
        run_pair(
            sandbox,
            PairArgs {
                target,
                rebuild,
                cases: 300,
                seed: pair_seed(42, path, rebuild),
                timeout_ms: 200,
            },
        )
        .unwrap()
    };

    // A verbatim copy agrees everywhere, the same number of cases every time.
    for (index, target) in targets.iter().enumerate() {
        let pair = run(&mut sandbox, index, "r00");
        assert!(pair.divergences.is_empty(), "{}: {pair:?}", target.path);
        assert_eq!(pair.end, End::Completed);
        assert_eq!(pair.cases, 300);
    }

    // half: values differ, on negative odd numbers, each divergence shrunk and reported once.
    let pair = run(&mut sandbox, 0, "r01");
    assert_eq!(pair.end, End::Completed);
    assert!(!pair.divergences.is_empty() && pair.divergences.len() <= 8);
    let mut inputs = Vec::new();
    for d in &pair.divergences {
        let (Observation::Value(o), Observation::Value(r)) = (&d.original, &d.rebuilt) else {
            panic!("{d:?}")
        };
        let x: i32 = d.input.trim_matches(['(', ')', ',']).parse().unwrap();
        assert!(x < 0 && x % 2 != 0, "{}", d.input);
        assert_eq!(d.input_json, serde_json::json!([x]));
        assert_eq!(o.parse::<i32>().unwrap(), x / 2);
        assert_eq!(r.parse::<i32>().unwrap(), x >> 1);
        assert!(d.shrunk);
        assert!(!inputs.contains(&x));
        inputs.push(x);
    }
    // The same seed finds the same divergences.
    assert_eq!(run(&mut sandbox, 0, "r01"), pair);

    // first_word returns a reference into its input: it agrees.
    assert!(run(&mut sandbox, 1, "r01").divergences.is_empty());

    // add: the original panics on overflow, the rebuild wraps.
    let pair = run(&mut sandbox, 2, "r01");
    let d = &pair.divergences[0];
    assert!(
        matches!(&d.original, Observation::Panic(Some(m)) if m.contains("overflow")),
        "{d:?}"
    );
    assert!(matches!(d.rebuilt, Observation::Value(_)), "{d:?}");
    let sum: u32 = d
        .input_json
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_u64().unwrap() as u32)
        .sum();
    assert!(sum > 255, "{d:?}");

    // spin: the rebuild hangs once; the harness reports it unshrunk and stops searching.
    let pair = run(&mut sandbox, 3, "r01");
    assert_eq!(pair.end, End::Completed);
    assert_eq!(pair.hung, 1);
    let [d] = pair.divergences.as_slice() else {
        panic!("{pair:?}")
    };
    assert_eq!(d.rebuilt, Observation::Timeout);
    assert!(!d.shrunk);
    assert_eq!(d.input_json[0].as_u64().unwrap() % 16, 7);

    // deep: the rebuild aborts the process; the supervisor names the call, and it is a
    // divergence too.
    let pair = run(&mut sandbox, 4, "r01");
    let End::Crash { side, input, .. } = &pair.end else {
        panic!("{pair:?}")
    };
    assert_eq!(*side, Side::Rebuild);
    let d = pair.divergences.last().unwrap();
    assert_eq!(&d.input, input);
    assert_eq!(d.input_json[0].as_u64().unwrap() % 4, 3);
    assert!(matches!(d.original, Observation::Value(_)), "{d:?}");
    assert!(matches!(d.rebuilt, Observation::Crash(_)), "{d:?}");
    assert!(pair.cases > 0);

    // tally: hash maps built in another order are still equal.
    assert!(run(&mut sandbox, 5, "r01").divergences.is_empty());

    // custom and leftmost: crate types in and out, built on each side, observed alike.
    assert!(run(&mut sandbox, 6, "r01").divergences.is_empty());
    assert!(run(&mut sandbox, 7, "r01").divergences.is_empty());

    // nesting: the rebuild adds the depths of nested groups up. Shrinking empties what it can,
    // but proptest cannot replace a group by its child, so the input keeps some nesting: two
    // empty groups side by side, somewhere.
    let pair = run(&mut sandbox, 8, "r01");
    assert_eq!(pair.end, End::Completed);
    assert!(!pair.divergences.is_empty());
    for d in &pair.divergences {
        assert!(d.shrunk);
        assert!(d.input.contains("Group([]), Group([])"), "{d:?}");
        assert!(
            !d.input.contains("Dot") && !d.input.contains("Poly"),
            "{d:?}"
        );
        assert!(d.input_json[0]["Group"].is_array(), "{d:?}");
        let (Observation::Value(o), Observation::Value(r)) = (&d.original, &d.rebuilt) else {
            panic!("{d:?}")
        };
        assert!(
            o.parse::<usize>().unwrap() < r.parse::<usize>().unwrap(),
            "{d:?}"
        );
    }

    // An unknown rebuild is the caller's mistake.
    let pair = run(&mut sandbox, 0, "r99");
    assert!(matches!(pair.end, End::Aborted { .. }), "{pair:?}");
}
