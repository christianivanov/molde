//! The serde fallback (SPEC.md §5.4): the crate's types that code outside the crate cannot build
//! field by field (private fields, `#[non_exhaustive]`) but that derive `Serialize` and
//! `Deserialize`. Each side builds its value from the mirror's JSON, and a value is observed as
//! its canonical JSON.
//!
//! Part of every harness that has such types; molde writes it next to `support.rs`.

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::support::{Json, Ov, json_string, serde_text};

/// Whether `T`'s `Deserialize` accepts the mirror `value`. Strategies keep only the values the
/// original accepts.
pub fn accepts<T: DeserializeOwned>(value: &dyn Json) -> bool {
    serde_json::from_str::<T>(&serde_text(value)).is_ok()
}

/// A `T` built by its `Deserialize` from the mirror `value`. Panics when `T` refuses it: for a
/// rebuild, a divergence from the original, which accepted it.
pub fn build<T: DeserializeOwned>(value: &dyn Json, name: &str) -> T {
    let text = serde_text(value);
    match serde_json::from_str(&text) {
        Ok(built) => built,
        Err(error) => panic!("molde: `{name}` does not deserialize from {text}: {error}"),
    }
}

/// Observes `value` as JSON with object keys sorted, so that the original and a rebuild that
/// put the same entries in another order give the same text. serde_json writes `NaN` and the
/// infinities as `null`. An enum's variant is its name as serde writes it: a string, or the
/// only key of an object.
pub fn observe<T: Serialize + ?Sized>(value: &T) -> Ov {
    match serde_json::to_value(value) {
        Ok(value) => {
            let variant = match &value {
                Value::String(name) => Some(name.clone()),
                Value::Object(map) if map.len() == 1 => map.keys().next().cloned(),
                _ => None,
            };
            let mut text = String::new();
            canonical(&value, &mut text);
            Ov::Json { text, variant }
        }
        Err(error) => Ov::Text(format!("<Serialize failed: {error}>")),
    }
}

fn canonical(value: &Value, out: &mut String) {
    match value {
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            out.push('{');
            for (i, (key, item)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&json_string(key));
                out.push(':');
                canonical(item, out);
            }
            out.push('}');
        }
        other => out.push_str(&other.to_string()),
    }
}
