//! The harness end to end: an original and two rebuilds, generated, built and run in a local
//! sandbox. Needs the network the first time, to fetch proptest.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::Path;
use std::time::Duration;

use molde_diff::{
    End, Observation, PairArgs, Planned, Side, Sizes, build, evaluate, fetch_dependencies,
    generate, pair_seed, plan, run_pair,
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
    let dictionary = molde_extract::dictionary(&original).unwrap();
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
        mutant: None,
        dictionary: &dictionary,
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
                first_only: false,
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

    // Every side on inputs that pairs found.
    let ids = ["r00".to_owned(), "r01".to_owned()];
    let mut all_sides = |target: usize, inputs: &[&str]| {
        let done = evaluate(&mut sandbox, target, &ids, 200, inputs).unwrap();
        assert_eq!(done.len(), inputs.len());
        done.into_iter()
            .map(|e| {
                assert_eq!(e.error, None);
                let sides: Vec<&str> = e.outcomes.iter().map(|o| o.side.as_str()).collect();
                assert_eq!(sides, ["orig", "r00", "r01"]);
                let groups: Vec<usize> = e.outcomes.iter().map(|o| o.group).collect();
                let did: Vec<Observation> = e.outcomes.into_iter().map(|o| o.did).collect();
                (did, groups)
            })
            .collect::<Vec<_>>()
    };
    let value = |v: &str| Observation::Value(v.into());
    let half = all_sides(0, &["-3", "4"]);
    assert_eq!(
        half[0],
        (vec![value("-1"), value("-1"), value("-2")], vec![0, 0, 1])
    );
    assert_eq!(half[1], (vec![value("2"); 3], vec![0; 3]));
    // spin: a hang ends its process, not the evaluation.
    let spin = all_sides(3, &["7", "1", "23"]);
    assert_eq!(
        spin[0],
        (
            vec![value("7"), value("7"), Observation::Timeout],
            vec![0, 0, 1]
        )
    );
    assert_eq!(spin[1], (vec![value("1"); 3], vec![0; 3]));
    assert_eq!(spin[2].0[2], Observation::Timeout);
    // deep: a crash is that side's outcome, on its input only.
    let deep = all_sides(4, &["1", "3", "4", "7"]);
    for (i, n) in [(0, "1"), (2, "4")] {
        assert_eq!(deep[i], (vec![value(n); 3], vec![0; 3]));
    }
    for (i, n) in [(1, "3"), (3, "7")] {
        assert_eq!(deep[i].0[..2], [value(n), value(n)]);
        assert!(matches!(deep[i].0[2], Observation::Crash(_)), "{deep:?}");
        assert_eq!(deep[i].1, [0, 0, 1]);
    }
    // nesting: an input of the crate's types, as the pair saved it.
    let nested = &pair.divergences[0];
    let (did, groups) = all_sides(8, &[&nested.replay]).remove(0);
    assert_eq!(did[1..], [nested.original.clone(), nested.rebuilt.clone()]);
    assert_eq!(groups, [0, 0, 1]);

    // An unknown rebuild is the caller's mistake.
    let pair = run(&mut sandbox, 0, "r99");
    assert!(matches!(pair.end, End::Aborted { .. }), "{pair:?}");
}

/// Types that code outside the crate cannot build field by field, with serde's derives behind a
/// feature (OPEN_QUESTIONS Q15) and names that serde changes.
const SERDE_ORIGINAL: &str = r#"
use std::collections::BTreeMap;

#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
pub struct Account { owner: String, balance_cents: i64, tags: BTreeMap<String, u8>, kind: Kind }

#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
#[non_exhaustive]
pub enum Kind { Savings, Checking { overdraft_limit: u32 } }

/// Only up to 100: serde builds it through `TryFrom`, which refuses the rest.
#[derive(Clone, Copy)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "u8", into = "u8"))]
pub struct Percent(u8);

impl TryFrom<u8> for Percent {
    type Error = String;
    fn try_from(value: u8) -> Result<Self, String> {
        if value <= LIMIT { Ok(Percent(value)) } else { Err(format!("{value} > {LIMIT}")) }
    }
}
impl From<Percent> for u8 {
    fn from(p: Percent) -> u8 { p.0 }
}

pub fn total(accounts: &[Account]) -> i64 {
    accounts.iter().fold(0i64, |sum, a| sum.wrapping_add(a.balance_cents))
}
pub fn reclassify(a: Account, kind: Kind) -> Account { Account { kind, ..a } }
pub fn interest(p: Percent, cents: u32) -> u64 { u64::from(cents) * u64::from(p.0) / 100 }
pub fn tag_count(a: &Account) -> usize { TAGS(a.tags.len()) }

/// Internally tagged: not the form the harness writes, so no generated value deserializes.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(tag = "type"))]
#[non_exhaustive]
pub enum Tagged { A, B { x: u8 } }
pub fn untag(t: Tagged) -> u8 { match t { Tagged::A => 0, Tagged::B { x } => x } }
"#;

fn write_serde_crate(dir: &Path, limit: u8, tags: &str) {
    let lib = format!(
        "const LIMIT: u8 = {limit};\n#[allow(non_snake_case)] fn TAGS(n: usize) -> usize {{ {tags} }}\n{SERDE_ORIGINAL}"
    );
    write_crate(dir, "bank", &lib);
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"bank\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n\n\
         [dependencies]\nserde = { version = \"1\", features = [\"derive\"], optional = true }\n",
    )
    .unwrap();
}

#[test]
fn the_serde_fallback_builds_what_the_harness_cannot() {
    let tmp = tempfile::tempdir().unwrap();
    let original = tmp.path().join("original");
    let same = tmp.path().join("r00");
    let divergent = tmp.path().join("r01");
    write_serde_crate(&original, 100, "n");
    write_serde_crate(&same, 100, "n");
    // Refuses percentages over 50, and counts at most three tags.
    write_serde_crate(&divergent, 50, "n.min(3)");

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
    let targets: Vec<_> = plan(&report)
        .into_iter()
        .map(|p| match p {
            Planned::Exercised(t) => t,
            Planned::Skipped { path, reason } => panic!("{path}: {reason}"),
        })
        .collect();
    let names: Vec<&str> = targets.iter().map(|t| t.path.as_str()).collect();
    assert_eq!(
        names,
        [
            "crate::total",
            "crate::reclassify",
            "crate::interest",
            "crate::tag_count",
            "crate::untag"
        ]
    );

    let harness = tmp.path().join("harness");
    let dictionary = molde_extract::dictionary(&original).unwrap();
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
        mutant: None,
        dictionary: &dictionary,
    };
    generate(&spec, &harness).unwrap();
    let manifest = fs::read_to_string(harness.join("Cargo.toml")).unwrap();
    assert!(manifest.contains("features = [\"serde\"]"), "{manifest}");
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
                seed: pair_seed(7, path, rebuild),
                timeout_ms: 1000,
                first_only: false,
            },
        )
        .unwrap()
    };

    // A verbatim copy agrees everywhere. Every case ran: the original's `Deserialize` accepted
    // values generated with serde's names (`balanceCents`, `checking`).
    for (index, target) in targets.iter().enumerate().take(4) {
        let pair = run(&mut sandbox, index, "r00");
        assert!(pair.divergences.is_empty(), "{}: {pair:?}", target.path);
        assert_eq!(pair.end, End::Completed, "{}", target.path);
        assert_eq!(pair.cases, 300, "{}", target.path);
    }

    // untag: the original refuses every value, and the pair says why.
    let pair = run(&mut sandbox, 4, "r00");
    let End::Aborted { reason } = &pair.end else {
        panic!("{pair:?}")
    };
    assert!(reason.contains("`Deserialize` refused"), "{reason}");

    // total and reclassify: the same in the rebuild, results compared as serde's JSON.
    assert!(run(&mut sandbox, 0, "r01").divergences.is_empty());
    assert!(run(&mut sandbox, 1, "r01").divergences.is_empty());

    // interest: the rebuild's `Deserialize` refuses what the original accepts. Only values the
    // original accepts are generated, so no percentage is over 100; the smallest the rebuild
    // refuses is 51.
    let pair = run(&mut sandbox, 2, "r01");
    assert_eq!(pair.end, End::Completed);
    let first = pair.divergences.first().expect("a divergence");
    assert!(first.input.starts_with("(Percent(51), "), "{first:?}");
    assert_eq!(first.input_json[0], serde_json::json!(51));
    assert!(matches!(first.original, Observation::Value(_)), "{first:?}");
    let Observation::Panic(Some(message)) = &first.rebuilt else {
        panic!("{first:?}")
    };
    assert!(message.contains("does not deserialize"), "{message}");

    // tag_count: a map inside a private field, generated as a JSON object.
    let pair = run(&mut sandbox, 3, "r01");
    let first = pair.divergences.first().expect("a divergence");
    assert_eq!(
        first.input_json[0]["tags"].as_array().map(Vec::len),
        Some(4),
        "{first:?}"
    );
    assert_eq!(first.original, Observation::Value("4".into()));
    assert_eq!(first.rebuilt, Observation::Value("3".into()));
    let ids = ["r00".to_owned(), "r01".to_owned()];
    let done = evaluate(&mut sandbox, 3, &ids, 1000, &[&first.replay]).unwrap();
    assert_eq!(done[0].error, None);
    let groups: Vec<usize> = done[0].outcomes.iter().map(|o| o.group).collect();
    assert_eq!(groups, [0, 0, 1], "{done:?}");
}
