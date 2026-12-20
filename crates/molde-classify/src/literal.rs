//! The literals of the visible tests: what an overfit rebuild copies (SPEC.md §5.5).

use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;

use proc_macro2::{Delimiter, TokenStream, TokenTree};
use quote::ToTokens;
use syn::{Item, Lit};

use crate::{ClassifyError, is_test_item, item_attrs, parse, rust_files};

/// A literal's value, so that `3`, `3u32` and `0x3` are the same literal.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LitValue {
    /// Integers and bytes (`b'a'` is 97).
    Int(i128),
    /// Floats, by their digits without suffix: `1.5`, `-0.25`.
    Float(String),
    Str(String),
    Bytes(Vec<u8>),
    Char(char),
}

impl LitValue {
    /// The value of `lit`, negated if it is written after a unary `-`. Booleans, C strings and
    /// verbatim tokens have none.
    pub fn of(lit: &Lit, negated: bool) -> Option<Self> {
        let value = match lit {
            Lit::Int(n) => LitValue::Int(n.base10_parse::<i128>().ok()?),
            Lit::Byte(b) => LitValue::Int(i128::from(b.value())),
            Lit::Float(f) => LitValue::Float(f.base10_digits().to_owned()),
            Lit::Str(s) => LitValue::Str(s.value()),
            Lit::ByteStr(b) => LitValue::Bytes(b.value()),
            Lit::Char(c) => LitValue::Char(c.value()),
            _ => return None,
        };
        Some(if negated { value.negated()? } else { value })
    }

    fn negated(self) -> Option<Self> {
        match self {
            LitValue::Int(n) => Some(LitValue::Int(n.checked_neg()?)),
            LitValue::Float(f) => Some(LitValue::Float(match f.strip_prefix('-') {
                Some(positive) => positive.to_owned(),
                None => format!("-{f}"),
            })),
            _ => None,
        }
    }

    /// Values any implementation may compare its input with: -1 to 2, zero and one as floats,
    /// empty strings. They are not evidence of copying the tests.
    pub fn is_trivial(&self) -> bool {
        match self {
            LitValue::Int(n) => (-1..=2).contains(n),
            LitValue::Float(f) => f
                .parse::<f64>()
                .is_ok_and(|v| v.abs() == 0.0 || v.abs() == 1.0),
            LitValue::Str(s) => s.is_empty(),
            LitValue::Bytes(b) => b.is_empty(),
            LitValue::Char(_) => false,
        }
    }
}

impl fmt::Display for LitValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LitValue::Int(n) => write!(f, "{n}"),
            LitValue::Float(x) => f.write_str(x),
            LitValue::Str(s) => write!(f, "{s:?}"),
            LitValue::Bytes(b) => write!(f, "b\"{}\"", b.escape_ascii()),
            LitValue::Char(c) => write!(f, "{c:?}"),
        }
    }
}

/// The literals of the visible tests.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TestLiterals {
    values: BTreeSet<LitValue>,
}

impl TestLiterals {
    pub fn contains(&self, value: &LitValue) -> bool {
        self.values.contains(value)
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// The literals of test code in source texts: for each, whether it is a whole test file.
    pub fn of_sources<'a>(sources: impl IntoIterator<Item = (&'a str, bool)>) -> Self {
        let mut out = Self::default();
        for (text, whole) in sources {
            if let Ok(file) = syn::parse_file(text) {
                out.add_file(&file, whole);
            }
        }
        out
    }

    fn add_file(&mut self, file: &syn::File, whole: bool) {
        if whole {
            for item in &file.items {
                self.tokens(item.to_token_stream());
            }
        } else {
            self.add_items(&file.items);
        }
    }

    /// The test items among `items`, looking into inline modules that are not test code.
    fn add_items(&mut self, items: &[Item]) {
        for item in items {
            if is_test_item(item_attrs(item)) {
                self.tokens(item.to_token_stream());
            } else if let Item::Mod(m) = item
                && let Some((_, inner)) = &m.content
            {
                self.add_items(inner);
            }
        }
    }

    /// Literals in tokens, macro arguments included. After a `-`, a number counts both ways
    /// (`-5` or `x - 5`). Attributes are skipped, except those that may carry test inputs
    /// (`#[test_case(3)]`): docs and `cfg` are not inputs.
    fn tokens(&mut self, tokens: TokenStream) {
        let mut minus = false;
        let mut pound = false;
        for tree in tokens {
            let next_minus = matches!(&tree, TokenTree::Punct(p) if p.as_char() == '-');
            let next_pound = match &tree {
                TokenTree::Punct(p) => p.as_char() == '#' || (pound && p.as_char() == '!'),
                _ => false,
            };
            match tree {
                TokenTree::Group(group) => {
                    let skip = pound
                        && group.delimiter() == Delimiter::Bracket
                        && group.stream().into_iter().next().is_some_and(|t| {
                            matches!(t, TokenTree::Ident(i) if i == "doc" || i == "cfg" || i == "cfg_attr")
                        });
                    if !skip {
                        self.tokens(group.stream());
                    }
                }
                TokenTree::Literal(literal) => {
                    let lit = Lit::new(literal);
                    self.values.extend(LitValue::of(&lit, false));
                    if minus {
                        self.values.extend(LitValue::of(&lit, true));
                    }
                }
                TokenTree::Punct(_) | TokenTree::Ident(_) => {}
            }
            minus = next_minus;
            pound = next_pound;
        }
    }
}

/// The literals of the visible tests of the blank crate in `blank`: the test code in `src/`, and
/// everything in `tests/` (the visible doctests included).
pub fn visible_test_literals(blank: &Path) -> Result<TestLiterals, ClassifyError> {
    let mut out = TestLiterals::default();
    for (dir, whole) in [("src", false), ("tests", true)] {
        for file in rust_files(blank, Path::new(dir))? {
            out.add_file(&parse(blank, &file)?, whole);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(test: &TestLiterals) -> Vec<String> {
        test.values.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn literals_of_test_code_only() {
        let lib = r#"
pub fn f(x: i32) -> i32 { x + 1000 }

#[cfg(test)]
mod tests {
    use super::*;
    /// "not a literal of the tests"
    #[test]
    fn inputs() {
        assert_eq!(f(-5), 1005 - 10);
        assert_eq!(f(0x10), 1016);
    }
}

mod inner {
    #[test]
    fn nested() { let _ = ('z', b"ab", 2.5f32, b'a'); }
}

#[cfg(feature = "x")]
fn not_test() { let _ = 77; }
"#;
        let test = TestLiterals::of_sources([(lib, false)]);
        // In tokens, a number after `-` reads both ways; `0x10` is 16; `b'a'` is 97.
        assert_eq!(
            values(&test),
            [
                "-10", "-5", "5", "10", "16", "97", "1005", "1016", "2.5", "b\"ab\"", "'z'"
            ]
        );
        assert!(!test.contains(&LitValue::Int(1000)), "not test code");
        assert!(!test.contains(&LitValue::Int(77)));
    }

    #[test]
    fn whole_test_files_and_case_attributes() {
        let file = r#"
#![doc = "not this"]
use demo::f;
#[test_case(42, "x")]
fn cases(n: u32, s: &str) {}
"#;
        let test = TestLiterals::of_sources([(file, true)]);
        assert_eq!(values(&test), ["42", "\"x\""]);
    }

    #[test]
    fn values_compare_across_spellings() {
        let lit = |s: &str| syn::parse_str::<Lit>(s).unwrap();
        assert_eq!(
            LitValue::of(&lit("3u32"), false),
            LitValue::of(&lit("0x3"), false)
        );
        assert_eq!(
            LitValue::of(&lit("1.5"), true),
            Some(LitValue::Float("-1.5".into()))
        );
        assert_eq!(LitValue::of(&lit("true"), false), None);
        assert!(LitValue::Int(2).is_trivial());
        assert!(!LitValue::Int(3).is_trivial());
        assert!(LitValue::Str(String::new()).is_trivial());
        assert!(LitValue::Float("-1.0".into()).is_trivial());
    }
}
