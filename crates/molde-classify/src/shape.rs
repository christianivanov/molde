//! The shape of an input: what is special about it (SPEC.md §5.5, clustering).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use molde_extract::{Fields, Shape, Ty, UserType};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Something special about an input, anywhere inside it. Only what shrinking would remove if the
/// divergence did not need it: zero, or a short list, is where shrinking ends, so it says nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Feature {
    /// An empty string or collection.
    Empty,
    /// A negative number.
    Negative,
    /// A character outside ASCII.
    NonAscii,
    /// The largest value of a number's type, or the smallest of a signed one.
    Boundary,
    Infinite,
    Nan,
}

impl fmt::Display for Feature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "empty",
            Self::Negative => "negative",
            Self::NonAscii => "non-ASCII",
            Self::Boundary => "boundary value",
            Self::Infinite => "infinite",
            Self::Nan => "NaN",
        })
    }
}

/// The features of an input: `json` holds the arguments, of types `inputs`, as the harness
/// writes them (`input_json`). `types` are the crate's types.
pub fn features(json: &Value, inputs: &[&Ty], types: &[UserType]) -> BTreeSet<Feature> {
    let mut walk = Walk {
        types: types.iter().map(|t| (t.path.as_str(), t)).collect(),
        found: BTreeSet::new(),
    };
    walk.items(json, inputs);
    walk.found
}

struct Walk<'a> {
    types: BTreeMap<&'a str, &'a UserType>,
    found: BTreeSet<Feature>,
}

impl Walk<'_> {
    /// A JSON array with one item per type.
    fn items(&mut self, json: &Value, tys: &[&Ty]) {
        for (item, ty) in json.as_array().into_iter().flatten().zip(tys) {
            self.value(item, ty);
        }
    }

    /// A JSON array of items of type `ty`.
    fn list(&mut self, json: &Value, ty: &Ty) {
        for item in json.as_array().into_iter().flatten() {
            self.value(item, ty);
        }
    }

    fn collection(&mut self, json: &Value) {
        if json.as_array().is_some_and(Vec::is_empty) {
            self.found.insert(Feature::Empty);
        }
    }

    fn value(&mut self, json: &Value, ty: &Ty) {
        match ty {
            Ty::Prim { name } => self.prim(json, name),
            Ty::Unit => {}
            Ty::String | Ty::Str => {
                if json.as_str().is_some_and(str::is_empty) {
                    self.found.insert(Feature::Empty);
                }
                self.text(json);
            }
            Ty::Ref { to } => self.value(json, to),
            Ty::Slice { of } | Ty::Vec { of } | Ty::HashSet { of } | Ty::BTreeSet { of } => {
                self.collection(json);
                self.list(json, of);
            }
            Ty::Array { of, .. } => self.list(json, of),
            Ty::Option { of } => {
                if !json.is_null() {
                    self.value(json, of);
                }
            }
            Ty::Result { ok, err } => {
                if let Some(v) = json.get("Ok") {
                    self.value(v, ok);
                } else if let Some(e) = json.get("Err") {
                    self.value(e, err);
                }
            }
            Ty::Tuple { items } => self.items(json, &items.iter().collect::<Vec<_>>()),
            Ty::HashMap { key, value } | Ty::BTreeMap { key, value } => {
                self.collection(json);
                for entry in json.as_array().into_iter().flatten() {
                    self.items(entry, &[key, value]);
                }
            }
            Ty::User { path } => self.user(json, path),
        }
    }

    /// A value of one of the crate's types: a struct's fields, or `"Name"` or `{"Name": fields}`
    /// for a variant.
    fn user(&mut self, json: &Value, path: &str) {
        let Some(shape) = self.types.get(path).and_then(|t| t.shape.as_ref()) else {
            return;
        };
        match shape {
            Shape::Struct { fields } => self.fields(json, fields),
            Shape::Enum { variants } => {
                let Some((name, payload)) = json.as_object().and_then(|o| o.iter().next()) else {
                    return;
                };
                if let Some(v) = variants.iter().find(|v| plain(&v.name) == name) {
                    self.fields(payload, &v.fields);
                }
            }
        }
    }

    fn fields(&mut self, json: &Value, fields: &Fields) {
        match fields {
            Fields::Unit => {}
            Fields::Tuple { types } if types.len() == 1 => self.value(json, &types[0]),
            Fields::Tuple { types } => self.items(json, &types.iter().collect::<Vec<_>>()),
            Fields::Named { fields } => {
                for f in fields {
                    if let Some(v) = json.get(plain(&f.name)) {
                        self.value(v, &f.ty);
                    }
                }
            }
        }
    }

    fn text(&mut self, json: &Value) {
        if json.as_str().is_some_and(|s| !s.is_ascii()) {
            self.found.insert(Feature::NonAscii);
        }
    }

    fn prim(&mut self, json: &Value, name: &str) {
        if name == "char" {
            return self.text(json);
        }
        // How JSON holds the floats it has no numbers for.
        match json.as_str() {
            Some("NaN") => {
                self.found.insert(Feature::Nan);
            }
            Some("inf") => {
                self.found.insert(Feature::Infinite);
            }
            Some("-inf") => {
                self.found.extend([Feature::Infinite, Feature::Negative]);
            }
            _ => {}
        }
        let Some(number) = json.as_number() else {
            return;
        };
        if number.as_f64().is_some_and(|n| n < 0.0) {
            self.found.insert(Feature::Negative);
        }
        if extremes(name).iter().any(|e| {
            // As text when it is exact; a number too long for JSON readers came as a float.
            number.to_string() == *e || (number.is_f64() && number.as_f64() == e.parse().ok())
        }) {
            self.found.insert(Feature::Boundary);
        }
    }
}

/// A name as JSON has it: without `r#`.
fn plain(name: &str) -> &str {
    name.strip_prefix("r#").unwrap_or(name)
}

/// The extreme values of a number type, in decimal. Not an unsigned type's zero.
fn extremes(name: &str) -> Vec<String> {
    macro_rules! of {
        (signed $t:ty) => {
            vec![<$t>::MIN.to_string(), <$t>::MAX.to_string()]
        };
        (unsigned $t:ty) => {
            vec![<$t>::MAX.to_string()]
        };
    }
    match name {
        "i8" => of!(signed i8),
        "i16" => of!(signed i16),
        "i32" => of!(signed i32),
        "i64" | "isize" => of!(signed i64),
        "i128" => of!(signed i128),
        "u8" => of!(unsigned u8),
        "u16" => of!(unsigned u16),
        "u32" => of!(unsigned u32),
        "u64" | "usize" => of!(unsigned u64),
        "u128" => of!(unsigned u128),
        "f32" => of!(signed f32),
        "f64" => of!(signed f64),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn ty(json: Value) -> Ty {
        serde_json::from_value(json).unwrap()
    }

    fn of(json: Value, tys: &[Ty]) -> Vec<Feature> {
        features(&json, &tys.iter().collect::<Vec<_>>(), &[])
            .into_iter()
            .collect()
    }

    #[test]
    fn features_depend_on_the_type() {
        use Feature::*;
        let prim = |name: &str| ty(json!({"kind": "prim", "name": name}));
        assert_eq!(of(json!([255]), &[prim("u8")]), [Boundary]);
        assert_eq!(of(json!([255]), &[prim("u16")]), []);
        assert_eq!(of(json!([0, 1]), &[prim("u8"), prim("i8")]), []);
        assert_eq!(of(json!([-128]), &[prim("i8")]), [Negative, Boundary]);
        assert_eq!(of(json!([u64::MAX]), &[prim("u64")]), [Boundary]);
        // Read back from text, as `divergences.jsonl` is.
        let big: Value = serde_json::from_str(&format!("[{}]", u128::MAX)).unwrap();
        assert_eq!(of(big, &[prim("u128")]), [Boundary]);
        assert_eq!(of(json!([f64::MAX]), &[prim("f64")]), [Boundary]);
        assert_eq!(of(json!(["-inf"]), &[prim("f64")]), [Negative, Infinite]);
        assert_eq!(of(json!(["NaN"]), &[prim("f32")]), [Nan]);
        assert_eq!(of(json!(["é"]), &[prim("char")]), [NonAscii]);
        // The same text in a string is only text.
        assert_eq!(of(json!(["NaN"]), &[Ty::String]), []);
        assert_eq!(of(json!([""]), &[Ty::String]), [Empty]);
    }

    #[test]
    fn features_are_found_inside_other_values() {
        use Feature::*;
        let map = ty(json!({"kind": "hash_map", "key": {"kind": "string"},
            "value": {"kind": "option", "of": {"kind": "prim", "name": "i8"}}}));
        assert_eq!(of(json!([[]]), std::slice::from_ref(&map)), [Empty]);
        assert_eq!(
            of(json!([[["a", null], ["ñ", -1]]]), &[map]),
            [Negative, NonAscii]
        );
        let types: Vec<UserType> = serde_json::from_value(json!([
            {"path": "crate::P", "name": "P", "public": true, "serde": false,
             "shape": {"kind": "struct", "fields": {"style": "named", "fields": [
                {"name": "r#type", "ty": {"kind": "prim", "name": "i32"}}]}}},
            {"path": "crate::S", "name": "S", "public": true, "serde": false,
             "shape": {"kind": "enum", "variants": [
                {"name": "Dot", "fields": {"style": "unit"}},
                {"name": "At", "fields": {"style": "tuple", "types": [
                    {"kind": "user", "path": "crate::P"}]}}]}}
        ]))
        .unwrap();
        let shape = ty(json!({"kind": "user", "path": "crate::S"}));
        let found = |json: Value| features(&json, &[&shape], &types);
        assert!(found(json!(["Dot"])).is_empty());
        assert_eq!(found(json!([{"At": {"type": -3}}])), [Negative].into());
    }
}
