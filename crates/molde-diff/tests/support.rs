//! The harness's support code, compiled here as the harness compiles it.

#![allow(clippy::unwrap_used)]

#[path = "../harness/support.rs"]
mod support;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Duration;

use proptest::prelude::*;
use support::{Norm, Obs, Observe, Ov, Run, json_string, observe, to_json};

#[test]
fn values_render_canonically() {
    assert_eq!(observe(&Some(vec![1u8, 2])), "Some([1, 2])");
    assert_eq!(observe(&(("a".to_owned()),)), "(\"a\",)");
    assert_eq!(observe(&Ok::<(), String>(())), "Ok(())");
    assert_eq!(observe(&Err::<u8, &str>("no")), "Err(\"no\")");
    assert_eq!(observe(&[f64::NAN, -0.0, 0.5]), "[NaN, -0.0, 0.5]");
    assert_eq!(observe("é\n"), "\"é\\n\"");
    let ordered: BTreeMap<u8, char> = [(2, 'b'), (1, 'a')].into();
    assert_eq!(observe(&ordered), "{1: 'a', 2: 'b'}");
}

#[test]
fn hash_collections_ignore_their_order() {
    let mut a = HashMap::new();
    let mut b = HashMap::new();
    for i in 0..50u32 {
        a.insert(i, i * 2);
    }
    for i in (0..50u32).rev() {
        b.insert(i, i * 2);
    }
    assert_eq!(observe(&a), observe(&b));
    let set: HashSet<&str> = ["b", "a"].into();
    assert_eq!(observe(&set), "{\"a\", \"b\"}");
}

#[test]
fn observations_agree_on_behavior() {
    let plain = Norm::default();
    let value = |v: &str| Obs::Value(Ov::Text(v.to_owned()));
    assert!(value("1").agrees(&value("1"), &plain));
    assert!(!value("1").agrees(&value("2"), &plain));
    assert!(Obs::Panic(Some("a".into())).agrees(&Obs::Panic(None), &plain));
    assert!(Obs::Timeout.agrees(&Obs::Timeout, &plain));
    assert!(!Obs::Timeout.agrees(&Obs::Panic(None), &plain));
    let messages = Norm {
        compare_panic_messages: true,
        ..Norm::default()
    };
    assert!(!Obs::Panic(Some("a".into())).agrees(&Obs::Panic(None), &messages));
    assert!(Obs::Panic(Some("a".into())).agrees(&Obs::Panic(Some("a".into())), &messages));
    assert_eq!(json_string("a\"b\\c\n\u{1}"), "\"a\\\"b\\\\c\\n\\u0001\"");
}

#[test]
fn inputs_render_as_json() {
    assert_eq!(to_json(&(1u8, -2i64, true)), "[1,-2,true]");
    assert_eq!(
        to_json(&(f64::NAN, f32::INFINITY, -f64::INFINITY, 0.5f64)),
        r#"["NaN","inf","-inf",0.5]"#
    );
    assert_eq!(to_json(&("a\"".to_owned(), 'é', ())), r#"["a\"","é",null]"#);
    assert_eq!(to_json(&(None::<u8>, Some(3u8))), "[null,3]");
    assert_eq!(
        to_json(&(Ok::<u8, String>(1), Err::<u8, String>("no".into()))),
        r#"[{"Ok":1},{"Err":"no"}]"#
    );
    let map: HashMap<String, Vec<u8>> = [("b".into(), vec![2]), ("a".into(), vec![])].into();
    assert_eq!(to_json(&map), r#"[["a",[]],["b",[2]]]"#);
    let set: BTreeSet<i8> = [3, -1].into();
    assert_eq!(to_json(&([1u16, 2], set)), "[[1,2],[-1,3]]");
    let big = (u128::MAX,);
    assert_eq!(to_json(&big), format!("[{}]", u128::MAX));
}

fn run(cases: u32, seed: u64, timeout_ms: u64) -> (Run, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let progress = dir.path().join("progress");
    (
        Run::new(cases, seed, Duration::from_millis(timeout_ms), progress),
        dir,
    )
}

fn value<T: Observe>(v: T) -> Obs {
    Obs::Value(v.observe())
}

fn summary(line: &str) -> serde_json::Value {
    serde_json::from_str(line).unwrap()
}

#[test]
fn divergences_shrink_to_minimal_inputs() {
    let (run, _dir) = run(500, 1, 1000);
    // Differs from 100 up and from -51 down: two distinct minimal inputs.
    let line = run.pair(
        (any::<i32>(),),
        |&(x,)| value(x),
        |&(x,)| value(if !(-50..100).contains(&x) { x / 2 } else { x }),
        Norm::default(),
    );
    let end = summary(&line);
    assert_eq!(end["end"], "completed");
    // Divergences are everywhere: the search stops at its cap of rounds, cases unspent.
    let cases = end["cases"].as_u64().unwrap();
    assert!((2..500).contains(&cases), "{cases}");
    let found: Vec<serde_json::Value> = run
        .divergences()
        .iter()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap()["divergence"].clone())
        .collect();
    let inputs: BTreeSet<&str> = found.iter().map(|d| d["input"].as_str().unwrap()).collect();
    assert_eq!(inputs, ["(-51,)", "(100,)"].into(), "{found:?}");
    let first = found.iter().find(|d| d["input"] == "(100,)").unwrap();
    assert_eq!(first["input_json"], serde_json::json!([100]));
    assert_eq!(first["original"], serde_json::json!({"value": "100"}));
    assert_eq!(first["rebuilt"], serde_json::json!({"value": "50"}));
    assert_eq!(first["shrunk"], true);
}

#[test]
fn the_same_seed_finds_the_same_divergences() {
    let search = |seed| {
        let (run, _dir) = run(300, seed, 1000);
        let line = run.pair(
            (proptest::collection::vec(any::<u8>(), 0..8),),
            |(v,): &(Vec<u8>,)| value(v.iter().map(|&b| u32::from(b)).sum::<u32>()),
            |(v,): &(Vec<u8>,)| value(v.iter().map(|&b| u32::from(b & 0x7f)).sum::<u32>()),
            Norm::default(),
        );
        (line, run.divergences())
    };
    let a = search(9);
    assert_eq!(a, search(9));
    assert!(a.1[0].contains(r#""input":"([128],)""#), "{a:?}");
}

#[test]
fn a_hang_is_reported_unshrunk_and_ends_the_search() {
    let (run, _dir) = run(400, 3, 50);
    let line = run.pair(
        (0u32..1000,),
        |&(x,)| value(x),
        |&(x,)| {
            run.call(move || {
                if x % 10 == 7 {
                    std::thread::sleep(Duration::from_millis(400));
                }
                x.observe()
            })
        },
        Norm::default(),
    );
    let end = summary(&line);
    assert_eq!(end["end"], "completed");
    assert_eq!(end["hung"], 1);
    assert!(end["cases"].as_u64().unwrap() < 400);
    let found = run.divergences();
    assert_eq!(found.len(), 1);
    let d: serde_json::Value = serde_json::from_str(&found[0]).unwrap();
    assert_eq!(d["divergence"]["rebuilt"], "timeout");
    assert_eq!(d["divergence"]["shrunk"], false);
}

#[test]
fn panics_agree_whatever_their_messages() {
    let (run, _dir) = run(200, 5, 1000);
    let line = run.pair(
        (any::<u8>(),),
        |&(x,)| {
            run.call(move || {
                if x > 200 {
                    panic!("big: {x}")
                } else {
                    x.observe()
                }
            })
        },
        |&(x,)| {
            run.call(move || {
                if x > 200 {
                    panic!("too big")
                } else {
                    x.observe()
                }
            })
        },
        Norm::default(),
    );
    let end = summary(&line);
    assert_eq!(
        (&end["end"], &end["cases"]),
        (&"completed".into(), &200.into())
    );
    assert!(run.divergences().is_empty());
}

/// Two observations of `a` and `b`, compared under `norm`.
fn agree<A: Observe, B: Observe>(a: A, b: B, norm: Norm) -> bool {
    norm.same(&a.observe(), &b.observe())
}

#[test]
fn floats_agree_within_ulps_or_epsilon() {
    let exact = Norm::default();
    let ulps = |n| Norm {
        float_ulps: Some(n),
        ..Norm::default()
    };
    let epsilon = |e| Norm {
        float_epsilon: Some(e),
        ..Norm::default()
    };
    let next = f64::from_bits(1.0f64.to_bits() + 1);
    assert!(!agree(1.0, next, exact));
    assert!(agree(1.0, next, ulps(1)));
    assert!(!agree(1.0, f64::from_bits(1.0f64.to_bits() + 2), ulps(1)));
    // f32 counts its own ULPs.
    let next32 = f32::from_bits(1.0f32.to_bits() + 1);
    assert!(agree(1.0f32, next32, ulps(1)));
    // Across zero: the smallest positive and negative floats are 2 ULPs apart.
    assert!(agree(f64::from_bits(1), -f64::from_bits(1), ulps(2)));
    assert!(!agree(f64::from_bits(1), -f64::from_bits(1), ulps(1)));
    assert!(agree(0.1 + 0.2, 0.3, epsilon(1e-9)));
    assert!(!agree(0.1, 0.2, epsilon(1e-9)));
    // Exact text tells -0.0 from 0.0 and puts every NaN together; a tolerance joins the zeros.
    assert!(!agree(-0.0, 0.0, exact));
    assert!(agree(-0.0, 0.0, ulps(0)));
    assert!(agree(f64::NAN, -f64::NAN, exact));
    assert!(agree(f64::NAN, f64::NAN, epsilon(1.0)));
    assert!(!agree(f64::NAN, 1.0, epsilon(1.0)));
    assert!(agree(f64::INFINITY, f64::INFINITY, epsilon(1.0)));
    assert!(!agree(f64::INFINITY, f64::MAX, ulps(1000)));
    // Inside other values, and inside sets, which text order may have put apart.
    assert!(agree(
        Some(vec![(1u8, 0.3)]),
        Some(vec![(1u8, 0.1 + 0.2)]),
        epsilon(1e-9)
    ));
    assert!(!agree(
        Some(vec![(1u8, 0.3)]),
        Some(vec![(2u8, 0.3)]),
        epsilon(1e-9)
    ));
    let a: HashMap<u8, f64> = [(1, 0.3), (2, 2.0)].into();
    let b: HashMap<u8, f64> = [(1, 0.1 + 0.2), (2, 2.0)].into();
    assert!(agree(a, b, epsilon(1e-9)));
}

#[test]
fn unordered_lists_agree_as_multisets() {
    let unordered = Norm {
        unordered: true,
        ..Norm::default()
    };
    assert!(!agree(vec![1, 2, 2], vec![2, 1, 2], Norm::default()));
    assert!(agree(vec![1, 2, 2], vec![2, 1, 2], unordered));
    assert!(!agree(vec![1, 2, 2], vec![2, 1, 1], unordered));
    assert!(!agree(vec![1, 2], vec![2, 1, 1], unordered));
    // Nested lists too, but not tuples.
    assert!(agree(
        vec![vec![1, 2], vec![3]],
        vec![vec![3], vec![2, 1]],
        unordered
    ));
    assert!(!agree((1, 2), (2, 1), unordered));
}

#[test]
fn errors_can_agree_by_variant_only() {
    let by_variant = Norm {
        err_variant_only: true,
        ..Norm::default()
    };
    let variant = |name: &str, detail: u8| Ov::Result {
        ok: false,
        value: Box::new(support::observe_fields(
            name,
            true,
            support::Style::Tuple,
            &[("0", &detail as &dyn Observe)],
        )),
    };
    assert!(!Norm::default().same(&variant("Bad", 1), &variant("Bad", 2)));
    assert!(by_variant.same(&variant("Bad", 1), &variant("Bad", 2)));
    assert!(!by_variant.same(&variant("Bad", 1), &variant("Worse", 1)));
    // An error that is not an enum: any two agree. `Ok` values are still compared.
    assert!(agree(
        Err::<u8, String>("a".into()),
        Err::<u8, String>("b".into()),
        by_variant
    ));
    assert!(!agree(Ok::<u8, String>(1), Ok::<u8, String>(2), by_variant));
    assert!(!agree(
        Ok::<u8, String>(1),
        Err::<u8, String>("a".into()),
        by_variant
    ));
    // A variant through serde: its name, from the JSON.
    let json = |text: &str, variant: &str| Ov::Result {
        ok: false,
        value: Box::new(Ov::Json {
            text: text.into(),
            variant: Some(variant.into()),
        }),
    };
    assert!(by_variant.same(&json(r#"{"bad":1}"#, "bad"), &json(r#"{"bad":2}"#, "bad")));
}

#[test]
fn normalizers_decide_divergences() {
    // The rebuild sums in another order: a float tolerance hides the difference.
    let sum = |v: &[f64]| v.iter().sum::<f64>();
    let rev = |v: &[f64]| v.iter().rev().sum::<f64>();
    let strategy = (proptest::collection::vec(-1e6..1e6f64, 0..8),);
    let search = |norm: Norm| {
        let (run, _dir) = run(300, 4, 1000);
        run.pair(
            strategy.clone(),
            |(v,): &(Vec<f64>,)| value(sum(v)),
            |(v,): &(Vec<f64>,)| value(rev(v)),
            norm,
        );
        run.divergences().len()
    };
    assert!(search(Norm::default()) > 0);
    let relaxed = Norm {
        float_epsilon: Some(1e-6),
        ..Norm::default()
    };
    assert_eq!(search(relaxed), 0);
}
