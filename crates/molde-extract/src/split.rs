//! The seeded visible/hidden test split (SPEC §5.1.5).
//!
//! The unit of the split is one test function: a `#[test]` function (or `#[tokio::test]`,
//! `#[test_case]`, `#[rstest]`, ...) in the library or in `tests/`, a macro invocation that
//! generates tests (`proptest! { #[test] ... }`), or one doctest. Tests fall in three groups (unit,
//! integration, doctest) and each group is split on its own, so each loses its share.
//!
//! Within a group, every test gets a pseudo-random rank from the seed and its id; the
//! `round(ratio × n)` lowest-ranked tests are hidden, but at least one test of the group stays
//! visible. The rank uses FNV-1a and SplitMix64, written out here, so the split of a given seed
//! never changes with the Rust version or a dependency.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use syn::{Attribute, Item};

use crate::blank::FnKey;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TestGroup {
    /// In the library's source files.
    Unit,
    /// In `tests/`.
    Integration,
    /// In doc comments.
    Doctest,
}

/// One test, and which side of the split it fell on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestCase {
    /// Unit tests: `crate::tests::name`. Integration tests: `tests/api.rs::name`. Doctests:
    /// `crate::slugify#0` (the documented item, then the block's index).
    pub id: String,
    pub group: TestGroup,
    pub hidden: bool,
}

/// A test function (or test-generating macro) found in a source file.
pub(crate) struct FoundTest {
    pub id: String,
    pub key: FnKey,
    /// Inline modules between the file's top and the test.
    pub module: Vec<String>,
    /// The item, printed.
    pub source: String,
}

/// Attributes that make a function a test.
const TEST_ATTRIBUTES: &[&str] = &["test", "test_case", "rstest", "quickcheck"];

fn is_test_attr(attr: &Attribute) -> bool {
    let path = attr.path();
    path.segments.len() <= 2
        && path
            .segments
            .last()
            .is_some_and(|s| TEST_ATTRIBUTES.iter().any(|t| s.ident == t))
}

/// Whether a macro invocation's tokens contain a `#[test]`.
fn generates_tests(tokens: proc_macro2::TokenStream) -> bool {
    let mut previous_pound = false;
    for tree in tokens {
        match tree {
            proc_macro2::TokenTree::Punct(p) => previous_pound = p.as_char() == '#',
            proc_macro2::TokenTree::Group(g) => {
                let is_test = previous_pound
                    && g.delimiter() == proc_macro2::Delimiter::Bracket
                    && g.stream().into_iter().next().is_some_and(
                        |t| matches!(t, proc_macro2::TokenTree::Ident(i) if i == "test"),
                    );
                if is_test || generates_tests(g.stream()) {
                    return true;
                }
                previous_pound = false;
            }
            _ => previous_pound = false,
        }
    }
    false
}

/// The tests in a file. `base` prefixes their ids (`crate::parse` or `tests/api.rs`).
pub(crate) fn find_tests(file: &syn::File, path: &Path, base: &str) -> Vec<FoundTest> {
    let mut found = Vec::new();
    walk(&file.items, path, base, &mut Vec::new(), &mut found);
    found
}

fn walk(
    items: &[Item],
    path: &Path,
    base: &str,
    module: &mut Vec<String>,
    found: &mut Vec<FoundTest>,
) {
    let prefix = std::iter::once(base.to_owned())
        .chain(module.iter().cloned())
        .collect::<Vec<_>>()
        .join("::");
    let mut macro_count = 0;
    for item in items {
        match item {
            Item::Fn(f) if f.attrs.iter().any(is_test_attr) => {
                let start = f.sig.ident.span().start();
                found.push(FoundTest {
                    id: format!("{prefix}::{}", f.sig.ident),
                    key: (path.to_path_buf(), start.line, start.column + 1),
                    module: module.clone(),
                    source: print_item(item),
                });
            }
            Item::Macro(m) if m.ident.is_none() && generates_tests(m.mac.tokens.clone()) => {
                let Some(first) = m.mac.path.segments.first() else {
                    continue;
                };
                let start = first.ident.span().start();
                let name = m
                    .mac
                    .path
                    .segments
                    .last()
                    .map_or_else(String::new, |s| s.ident.to_string());
                found.push(FoundTest {
                    id: format!("{prefix}::{name}!#{macro_count}"),
                    key: (path.to_path_buf(), start.line, start.column + 1),
                    module: module.clone(),
                    source: print_item(item),
                });
                macro_count += 1;
            }
            Item::Mod(m) => {
                if let Some((_, items)) = &m.content {
                    module.push(m.ident.to_string());
                    walk(items, path, base, module, found);
                    module.pop();
                }
            }
            _ => {}
        }
    }
}

fn print_item(item: &Item) -> String {
    let mut file: syn::File = syn::parse_quote!();
    file.items.push(item.clone());
    prettyplease::unparse(&file)
}

/// The macro key used in [`FoundTest::key`], for an item already found.
pub(crate) fn macro_key(path: &Path, mac: &syn::ItemMacro) -> Option<FnKey> {
    let start = mac.mac.path.segments.first()?.ident.span().start();
    Some((path.to_path_buf(), start.line, start.column + 1))
}

/// Marks the hidden tests of each group.
pub(crate) fn split(cases: &mut [TestCase], hidden_ratio: f64, seed: u64) {
    for group in [TestGroup::Unit, TestGroup::Integration, TestGroup::Doctest] {
        let mut ranked: Vec<(u64, usize)> = cases
            .iter()
            .enumerate()
            .filter(|(_, c)| c.group == group)
            .map(|(i, c)| (rank(seed, group, &c.id), i))
            .collect();
        ranked.sort();
        let n = ranked.len();
        // The count is small and the ratio is in [0, 1), so the conversions are exact.
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss
        )]
        let wanted = (hidden_ratio * n as f64).round() as usize;
        let hidden = wanted.min(n.saturating_sub(1));
        for (_, i) in ranked.into_iter().take(hidden) {
            cases[i].hidden = true;
        }
    }
}

fn rank(seed: u64, group: TestGroup, id: &str) -> u64 {
    let tag = match group {
        TestGroup::Unit => "unit",
        TestGroup::Integration => "integration",
        TestGroup::Doctest => "doctest",
    };
    splitmix64(seed ^ fnv1a(&format!("{tag}:{id}")))
}

fn fnv1a(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Where a hidden test lives, so it can be put back into a rebuild (T4.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HiddenTest {
    pub id: String,
    pub group: TestGroup,
    /// The file it belongs in, relative to the crate root. For doctests, the generated test file.
    pub file: PathBuf,
    /// The inline modules, inside that file, that enclose it.
    pub module: Vec<String>,
    /// The test item, printed.
    pub source: String,
}

/// `hidden_tests/manifest.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HiddenManifest {
    pub schema_version: u32,
    pub seed: u64,
    pub hidden_ratio: f64,
    /// Whether the crate was obfuscated. If so, each test's file, module and source use the new
    /// names, as in the blank crate; its id keeps the original ones.
    #[serde(default)]
    pub obfuscated: bool,
    pub tests: Vec<HiddenTest>,
}

/// The manifest's schema version.
pub const HIDDEN_SCHEMA_VERSION: u32 = 1;

/// The key [`find_tests`] gives an item, if it can be a test.
pub(crate) fn item_key(path: &Path, item: &Item) -> Option<FnKey> {
    match item {
        Item::Fn(f) => {
            let start = f.sig.ident.span().start();
            Some((path.to_path_buf(), start.line, start.column + 1))
        }
        Item::Macro(m) if m.ident.is_none() => macro_key(path, m),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(source: &str, base: &str) -> Vec<String> {
        let file = syn::parse_file(source).unwrap();
        find_tests(&file, Path::new("src/lib.rs"), base)
            .into_iter()
            .map(|t| t.id)
            .collect()
    }

    #[test]
    fn finds_test_functions_and_test_macros() {
        let found = ids(
            "#[test] fn top() {}
             fn not_a_test() {}
             #[cfg(test)]
             mod tests {
                 #[test] fn plain() {}
                 #[tokio::test] async fn tokio() {}
                 #[test_case(1)] fn case(x: u8) {}
                 #[ignore] #[test] fn ignored() {}
                 proptest! { #[test] fn prop(x in 0..10u8) {} }
                 some_macro! { fn helper() {} }
                 mod inner { #[test] fn deep() {} }
             }",
            "crate::m",
        );
        assert_eq!(
            found,
            [
                "crate::m::top",
                "crate::m::tests::plain",
                "crate::m::tests::tokio",
                "crate::m::tests::case",
                "crate::m::tests::ignored",
                "crate::m::tests::proptest!#0",
                "crate::m::tests::inner::deep",
            ]
        );
    }

    fn cases(group: TestGroup, n: usize) -> Vec<TestCase> {
        (0..n)
            .map(|i| TestCase {
                id: format!("crate::tests::t{i}"),
                group,
                hidden: false,
            })
            .collect()
    }

    fn hidden(cases: &[TestCase]) -> Vec<&str> {
        cases
            .iter()
            .filter(|c| c.hidden)
            .map(|c| c.id.as_str())
            .collect()
    }

    #[test]
    fn hides_the_rounded_share_of_each_group() {
        for (n, expected) in [
            (0, 0),
            (1, 0),
            (2, 0),
            (3, 1),
            (5, 1),
            (8, 2),
            (10, 2),
            (12, 2),
        ] {
            let mut all = cases(TestGroup::Unit, n);
            split(&mut all, 0.2, 42);
            assert_eq!(hidden(&all).len(), expected, "n = {n}");
        }
        let mut all = cases(TestGroup::Unit, 2);
        split(&mut all, 0.9, 42);
        assert_eq!(hidden(&all).len(), 1, "one test always stays visible");
        let mut all = cases(TestGroup::Unit, 10);
        split(&mut all, 0.0, 42);
        assert!(hidden(&all).is_empty());
    }

    #[test]
    fn groups_are_split_on_their_own() {
        let mut all = cases(TestGroup::Unit, 10);
        all.extend(cases(TestGroup::Doctest, 5));
        split(&mut all, 0.2, 7);
        let unit = all
            .iter()
            .filter(|c| c.hidden && c.group == TestGroup::Unit)
            .count();
        let doc = all
            .iter()
            .filter(|c| c.hidden && c.group == TestGroup::Doctest)
            .count();
        assert_eq!((unit, doc), (2, 1));
    }

    #[test]
    fn the_seed_decides_and_nothing_else() {
        let run = |seed| {
            let mut all = cases(TestGroup::Unit, 20);
            split(&mut all, 0.2, seed);
            hidden(&all)
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        assert_eq!(run(42), run(42));
        assert_ne!(run(42), run(43));
        // Pinned, so a change to the ranking is a visible, deliberate change.
        assert_eq!(
            run(42),
            [
                "crate::tests::t5",
                "crate::tests::t14",
                "crate::tests::t16",
                "crate::tests::t17"
            ]
        );
    }

    #[test]
    fn the_order_of_discovery_does_not_matter() {
        let mut forward = cases(TestGroup::Unit, 12);
        let mut backward: Vec<TestCase> = forward.iter().rev().cloned().collect();
        split(&mut forward, 0.25, 1);
        split(&mut backward, 0.25, 1);
        let mut a = hidden(&forward);
        let mut b = hidden(&backward);
        a.sort_unstable();
        b.sort_unstable();
        assert_eq!(a, b);
    }
}
