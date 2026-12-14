//! Reading the attributes that matter to selection.

use syn::{Attribute, Item, Meta};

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

/// Whether `#[derive(...)]` lists both `Serialize` and `Deserialize` (by their last path segment,
/// so `serde::Serialize` counts). `cfg_attr`-gated derives do not count.
pub(crate) fn derives_serde(attrs: &[Attribute]) -> bool {
    let mut serialize = false;
    let mut deserialize = false;
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("derive")) {
        // A derive list that does not parse is left to rustc to reject.
        let _ = attr.parse_nested_meta(|meta| {
            if let Some(last) = meta.path.segments.last() {
                serialize |= last.ident == "Serialize";
                deserialize |= last.ident == "Deserialize";
            }
            Ok(())
        });
    }
    serialize && deserialize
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
        assert!(!derives_serde(&attrs(
            "#[cfg_attr(feature = \"serde\", derive(Serialize, Deserialize))]"
        )));
    }

    #[test]
    fn recognizes_non_exhaustive() {
        assert!(is_non_exhaustive(&attrs("#[non_exhaustive]")));
        assert!(!is_non_exhaustive(&attrs("#[derive(Debug)]")));
    }
}
