//! The harness's support code, compiled here as the harness compiles it.

#![allow(clippy::unwrap_used)]

#[path = "../harness/support.rs"]
mod support;

use std::collections::{BTreeMap, HashMap, HashSet};

use support::{Obs, json_string, observe};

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
    let value = |v: &str| Obs::Value(v.to_owned());
    assert!(value("1").agrees(&value("1")));
    assert!(!value("1").agrees(&value("2")));
    assert!(Obs::Panic(Some("a".into())).agrees(&Obs::Panic(None)));
    assert!(Obs::Timeout.agrees(&Obs::Timeout));
    assert!(!Obs::Timeout.agrees(&Obs::Panic(None)));
    assert_eq!(json_string("a\"b\\c\n\u{1}"), "\"a\\\"b\\\\c\\n\\u0001\"");
}
