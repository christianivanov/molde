//! Reading the attributes that matter to selection.

use syn::punctuated::Punctuated;
use syn::{Attribute, Item, Lit, Meta, MetaList, MetaNameValue, Path, Token};

/// `#[cfg(test)]`. Other `cfg` predicates are ignored: the item counts as present.
pub(crate) fn is_cfg_test(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| match &attr.meta {
        Meta::List(list) if list.path.is_ident("cfg") => list.tokens.to_string() == "test",
        _ => false,
    })
}

/// The predicates of the `#[cfg(...)]` attributes, as token text.
pub(crate) fn cfg_predicates(attrs: &[Attribute]) -> Vec<String> {
    attrs
        .iter()
        .filter_map(|attr| match &attr.meta {
            Meta::List(list) if list.path.is_ident("cfg") => Some(list.tokens.to_string()),
            _ => None,
        })
        .collect()
}

/// `#[test]`, or `#[cfg(test)]`: the item is not part of the library.
pub(crate) fn is_test_only(attrs: &[Attribute]) -> bool {
    is_cfg_test(attrs) || attrs.iter().any(|attr| attr.path().is_ident("test"))
}

/// [`is_test_only`] for an item's attributes. Modules count only with `#[cfg(test)]`.
pub(crate) fn item_is_test_only(item: &Item) -> bool {
    let attrs = match item {
        Item::Fn(i) => &i.attrs,
        Item::Impl(i) => &i.attrs,
        Item::Mod(i) => return is_cfg_test(&i.attrs),
        Item::Struct(i) => &i.attrs,
        Item::Enum(i) => &i.attrs,
        Item::Union(i) => &i.attrs,
        Item::Const(i) => &i.attrs,
        Item::Static(i) => &i.attrs,
        Item::Trait(i) => &i.attrs,
        Item::Type(i) => &i.attrs,
        Item::Use(i) => &i.attrs,
        Item::Macro(i) => &i.attrs,
        _ => return false,
    };
    is_test_only(attrs)
}

/// `#[non_exhaustive]`.
pub(crate) fn is_non_exhaustive(attrs: &[Attribute]) -> bool {
    attrs
        .iter()
        .any(|attr| attr.path().is_ident("non_exhaustive"))
}

/// How a type gets `Serialize` and `Deserialize` from serde's derives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SerdeDerive {
    /// Not both, or under different features.
    No,
    /// `#[derive(Serialize, Deserialize)]`, in one attribute or two.
    Always,
    /// At least one of them only with this Cargo feature:
    /// `#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]`.
    Feature(String),
}

/// Whether `#[derive(...)]` lists both `Serialize` and `Deserialize` (by their last path segment,
/// so `serde::Serialize` counts), unconditionally or behind one `cfg_attr(feature = "...")`.
pub(crate) fn derives_serde(attrs: &[Attribute]) -> bool {
    serde_derive(attrs) != SerdeDerive::No
}

/// How `attrs` derive serde's traits. A `cfg_attr` counts only with a plain `feature = "..."`
/// predicate.
pub(crate) fn serde_derive(attrs: &[Attribute]) -> SerdeDerive {
    // For each trait, the condition it is derived under: `None` for always.
    let mut serialize: Vec<Option<String>> = Vec::new();
    let mut deserialize: Vec<Option<String>> = Vec::new();
    let mut note = |paths: &[Path], feature: Option<&str>| {
        for path in paths {
            if let Some(last) = path.segments.last() {
                if last.ident == "Serialize" {
                    serialize.push(feature.map(str::to_owned));
                } else if last.ident == "Deserialize" {
                    deserialize.push(feature.map(str::to_owned));
                }
            }
        }
    };
    for attr in attrs {
        match &attr.meta {
            Meta::List(list) if list.path.is_ident("derive") => note(&derive_paths(list), None),
            Meta::List(list) if list.path.is_ident("cfg_attr") => {
                let Some((feature, metas)) = cfg_attr_feature(list) else {
                    continue;
                };
                for meta in metas {
                    if let Meta::List(inner) = meta
                        && inner.path.is_ident("derive")
                    {
                        note(&derive_paths(&inner), Some(&feature));
                    }
                }
            }
            _ => {}
        }
    }
    let best = |found: &[Option<String>]| -> Option<Option<String>> {
        if found.iter().any(Option::is_none) {
            Some(None)
        } else {
            found.first().cloned()
        }
    };
    match (best(&serialize), best(&deserialize)) {
        (Some(None), Some(None)) => SerdeDerive::Always,
        (Some(None), Some(Some(f))) | (Some(Some(f)), Some(None)) => SerdeDerive::Feature(f),
        (Some(Some(a)), Some(Some(b))) if a == b => SerdeDerive::Feature(a),
        _ => SerdeDerive::No,
    }
}

/// The paths in `derive(...)`. A list that does not parse is left to rustc to reject.
fn derive_paths(list: &MetaList) -> Vec<Path> {
    list.parse_args_with(Punctuated::<Path, Token![,]>::parse_terminated)
        .map(|paths| paths.into_iter().collect())
        .unwrap_or_default()
}

/// `cfg_attr(feature = "name", attr, ...)`: the feature and the attributes.
fn cfg_attr_feature(list: &MetaList) -> Option<(String, Vec<Meta>)> {
    let metas = list
        .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
        .ok()?;
    let mut metas = metas.into_iter();
    let Meta::NameValue(predicate) = metas.next()? else {
        return None;
    };
    if !predicate.path.is_ident("feature") {
        return None;
    }
    let syn::Expr::Lit(syn::ExprLit {
        lit: Lit::Str(feature),
        ..
    }) = &predicate.value
    else {
        return None;
    };
    Some((feature.value(), metas.collect()))
}

/// The items of every `#[serde(...)]`, also behind `cfg_attr(feature = "...")`.
fn serde_metas(attrs: &[Attribute]) -> Vec<Meta> {
    let mut out = Vec::new();
    let mut take = |list: &MetaList| {
        if let Ok(items) = list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated) {
            out.extend(items);
        }
    };
    for attr in attrs {
        match &attr.meta {
            Meta::List(list) if list.path.is_ident("serde") => take(list),
            Meta::List(list) if list.path.is_ident("cfg_attr") => {
                for meta in cfg_attr_feature(list).map(|(_, m)| m).unwrap_or_default() {
                    if let Meta::List(inner) = meta
                        && inner.path.is_ident("serde")
                    {
                        take(&inner);
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// The value of serde's `key = "..."` or, for input, of `key(deserialize = "...")`.
fn serde_value(attrs: &[Attribute], key: &str) -> Option<String> {
    serde_metas(attrs).into_iter().find_map(|meta| match meta {
        Meta::NameValue(nv) if nv.path.is_ident(key) => lit_str(&nv.value),
        Meta::List(list) if list.path.is_ident(key) => list
            .parse_args_with(Punctuated::<MetaNameValue, Token![,]>::parse_terminated)
            .ok()?
            .into_iter()
            .find(|nv| nv.path.is_ident("deserialize"))
            .and_then(|nv| lit_str(&nv.value)),
        _ => None,
    })
}

fn lit_str(expr: &syn::Expr) -> Option<String> {
    match expr {
        syn::Expr::Lit(syn::ExprLit {
            lit: Lit::Str(s), ..
        }) => Some(s.value()),
        _ => None,
    }
}

/// `#[serde(rename = "...")]` on a field or a variant: the name serde reads.
pub(crate) fn serde_rename(attrs: &[Attribute]) -> Option<String> {
    serde_value(attrs, "rename")
}

/// `#[serde(rename_all = "...")]`: the rule for the fields of a struct or a variant, or for the
/// variants of an enum.
pub(crate) fn serde_rename_all(attrs: &[Attribute]) -> Option<String> {
    serde_value(attrs, "rename_all")
}

/// `#[serde(rename_all_fields = "...")]` on an enum: the rule for its variants' fields.
pub(crate) fn serde_rename_all_fields(attrs: &[Attribute]) -> Option<String> {
    serde_value(attrs, "rename_all_fields")
}

/// A serde `rename_all` rule applied to a variant name (`is_variant`, written in PascalCase) or a
/// field name (in snake_case), as serde does. `None` for a rule serde does not know.
pub(crate) fn apply_rename_rule(rule: &str, name: &str, is_variant: bool) -> Option<String> {
    let name = name.strip_prefix("r#").unwrap_or(name);
    let snake = |name: &str| -> String {
        if !is_variant {
            return name.to_owned();
        }
        let mut out = String::new();
        for (i, ch) in name.char_indices() {
            if i > 0 && ch.is_uppercase() {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        }
        out
    };
    let pascal = |name: &str| -> String {
        if is_variant {
            return name.to_owned();
        }
        let mut out = String::new();
        let mut capitalize = true;
        for ch in name.chars() {
            if ch == '_' {
                capitalize = true;
            } else if capitalize {
                out.push(ch.to_ascii_uppercase());
                capitalize = false;
            } else {
                out.push(ch);
            }
        }
        out
    };
    Some(match rule {
        "lowercase" if is_variant => name.to_ascii_lowercase(),
        "lowercase" | "snake_case" => snake(name),
        "UPPERCASE" if is_variant => name.to_ascii_uppercase(),
        "UPPERCASE" | "SCREAMING_SNAKE_CASE" => snake(name).to_ascii_uppercase(),
        "PascalCase" => pascal(name),
        "camelCase" => {
            let p = pascal(name);
            let mut chars = p.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_ascii_lowercase().to_string() + chars.as_str()
            })
        }
        "kebab-case" => snake(name).replace('_', "-"),
        "SCREAMING-KEBAB-CASE" => snake(name).to_ascii_uppercase().replace('_', "-"),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attrs(source: &str) -> Vec<Attribute> {
        syn::parse_str::<syn::ItemStruct>(&format!("{source} struct S;"))
            .unwrap()
            .attrs
    }

    #[test]
    fn recognizes_test_attributes() {
        assert!(is_cfg_test(&attrs("#[cfg(test)]")));
        assert!(!is_cfg_test(&attrs("#[cfg(feature = \"x\")]")));
        assert!(!is_cfg_test(&attrs("#[cfg(not(test))]")));
        assert!(is_test_only(&attrs("#[test]")));
        assert!(!is_test_only(&attrs("#[inline]")));
    }

    #[test]
    fn recognizes_serde_derives() {
        assert!(derives_serde(&attrs(
            "#[derive(Debug, Serialize, Deserialize)]"
        )));
        assert!(derives_serde(&attrs(
            "#[derive(serde::Serialize)] #[derive(serde::Deserialize)]"
        )));
        assert!(!derives_serde(&attrs("#[derive(Serialize)]")));
    }

    #[test]
    fn recognizes_serde_derives_behind_a_feature() {
        let feature = |source| serde_derive(&attrs(source));
        assert_eq!(
            feature("#[cfg_attr(feature = \"serde\", derive(Serialize, Deserialize))]"),
            SerdeDerive::Feature("serde".into())
        );
        assert_eq!(
            feature(
                "#[derive(Debug, Serialize)] \
                 #[cfg_attr(feature = \"de\", derive(serde::Deserialize), serde(rename_all = \"lowercase\"))]"
            ),
            SerdeDerive::Feature("de".into())
        );
        assert_eq!(
            feature(
                "#[derive(Serialize, Deserialize)] #[cfg_attr(feature = \"x\", derive(Serialize))]"
            ),
            SerdeDerive::Always
        );
        assert_eq!(
            feature(
                "#[cfg_attr(feature = \"a\", derive(Serialize))] \
                 #[cfg_attr(feature = \"b\", derive(Deserialize))]"
            ),
            SerdeDerive::No
        );
        assert_eq!(
            feature("#[cfg_attr(any(feature = \"serde\"), derive(Serialize, Deserialize))]"),
            SerdeDerive::No
        );
    }

    #[test]
    fn reads_serde_renames() {
        let a = attrs(
            "#[serde(default, rename_all = \"kebab-case\")] \
             #[cfg_attr(feature = \"serde\", serde(rename(serialize = \"out\", deserialize = \"in\")))]",
        );
        assert_eq!(serde_rename_all(&a).as_deref(), Some("kebab-case"));
        assert_eq!(serde_rename(&a).as_deref(), Some("in"));
        assert_eq!(
            serde_rename(&attrs("#[serde(rename = \"x\")]")).as_deref(),
            Some("x")
        );
        assert_eq!(serde_rename(&attrs("#[derive(Debug)]")), None);
    }

    #[test]
    fn applies_rename_rules_as_serde_does() {
        let field = |rule| apply_rename_rule(rule, "very_tasty", false).unwrap();
        let variant = |rule| apply_rename_rule(rule, "VeryTasty", true).unwrap();
        for (rule, f, v) in [
            ("lowercase", "very_tasty", "verytasty"),
            ("UPPERCASE", "VERY_TASTY", "VERYTASTY"),
            ("PascalCase", "VeryTasty", "VeryTasty"),
            ("camelCase", "veryTasty", "veryTasty"),
            ("snake_case", "very_tasty", "very_tasty"),
            ("SCREAMING_SNAKE_CASE", "VERY_TASTY", "VERY_TASTY"),
            ("kebab-case", "very-tasty", "very-tasty"),
            ("SCREAMING-KEBAB-CASE", "VERY-TASTY", "VERY-TASTY"),
        ] {
            assert_eq!(field(rule), f, "{rule}");
            assert_eq!(variant(rule), v, "{rule}");
        }
        assert_eq!(apply_rename_rule("r#type", "r#type", false), None);
        assert_eq!(
            apply_rename_rule("camelCase", "r#type", false).as_deref(),
            Some("type")
        );
    }

    #[test]
    fn recognizes_non_exhaustive() {
        assert!(is_non_exhaustive(&attrs("#[non_exhaustive]")));
        assert!(!is_non_exhaustive(&attrs("#[derive(Debug)]")));
    }
}
