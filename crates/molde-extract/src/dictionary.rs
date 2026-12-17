//! The crate's own literals, for the harness's generators (SPEC.md §5.4.1, OPEN_QUESTIONS Q3).
//!
//! Random strings almost never spell what a parser accepts (`"1h30m"`), so a function that
//! rejects most of its inputs is compared mostly on its errors. The literals of the crate (its
//! code, its tests and its doctests) say what its inputs look like: the harness builds some of
//! its strings and integers from them.
//!
//! Literals inside macro invocations (`assert_eq!(parse("5m"), Ok(300))`) count: their tokens
//! are read as they are. Doc comments do not, apart from the doctests they hold.

use std::collections::BTreeSet;
use std::path::Path;

use proc_macro2::{TokenStream, TokenTree};
use syn::visit::{self, Visit};
use syn::{Expr, ExprLit, ExprUnary, Lit, UnOp};

use crate::ExtractError;
use crate::output::{doctests_as_tests, parse, rust_files};

/// At most this many strings, and as many integers, the shortest kept.
pub const DICTIONARY_LIMIT: usize = 256;

/// Strings longer than this (in bytes) are left out.
const LONGEST: usize = 256;

/// Literals of a crate.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Dictionary {
    /// String, character and UTF-8 byte-string literals, shortest first.
    pub strings: Vec<String>,
    /// Integer literals, negated where they are written negated, smallest magnitude first.
    pub ints: Vec<i128>,
}

/// The literals of the crate in `root`: in `src/`, `tests/` and the doctests.
pub fn dictionary(root: &Path) -> Result<Dictionary, ExtractError> {
    let mut found = Literals::default();
    for dir in ["src", "tests"] {
        for file in rust_files(root, Path::new(dir))? {
            found.visit_file(&parse(root, &file)?);
        }
    }
    let (doctests, _) = doctests_as_tests(root)?;
    // Converted from the crate's own docs: it parses unless a doctest did not.
    if let Ok(file) = syn::parse_file(&doctests) {
        found.visit_file(&file);
    }
    Ok(found.finish())
}

/// The literals in source texts, for tests.
pub fn dictionary_of<'a>(texts: impl IntoIterator<Item = &'a str>) -> Dictionary {
    let mut found = Literals::default();
    for text in texts {
        if let Ok(file) = syn::parse_file(text) {
            found.visit_file(&file);
        }
    }
    found.finish()
}

#[derive(Default)]
struct Literals {
    strings: BTreeSet<String>,
    ints: BTreeSet<i128>,
}

impl Literals {
    fn add(&mut self, lit: &Lit, negated: bool) {
        match lit {
            Lit::Str(s) => self.string(s.value()),
            Lit::Char(c) => self.string(c.value().to_string()),
            Lit::ByteStr(b) => {
                if let Ok(s) = String::from_utf8(b.value()) {
                    self.string(s);
                }
            }
            Lit::Int(n) => {
                if let Ok(value) = n.base10_parse::<i128>() {
                    self.ints.insert(if negated { -value } else { value });
                }
            }
            _ => {}
        }
    }

    fn string(&mut self, s: String) {
        if s.len() <= LONGEST {
            self.strings.insert(s);
        }
    }

    /// Tokens are not parsed: after a `-`, a number is taken both ways (`-5` or `x - 5`).
    fn tokens(&mut self, tokens: TokenStream) {
        let mut minus = false;
        for tree in tokens {
            let next = matches!(&tree, TokenTree::Punct(p) if p.as_char() == '-');
            match tree {
                TokenTree::Group(group) => self.tokens(group.stream()),
                TokenTree::Literal(literal) => {
                    let lit = Lit::new(literal);
                    self.add(&lit, false);
                    if minus {
                        self.add(&lit, true);
                    }
                }
                TokenTree::Punct(_) | TokenTree::Ident(_) => {}
            }
            minus = next;
        }
    }

    fn finish(self) -> Dictionary {
        let mut strings: Vec<String> = self.strings.into_iter().collect();
        strings.sort_by(|a, b| (a.len(), a).cmp(&(b.len(), b)));
        strings.truncate(DICTIONARY_LIMIT);
        let mut ints: Vec<i128> = self.ints.into_iter().collect();
        ints.sort_by_key(|n| (n.unsigned_abs(), *n));
        ints.truncate(DICTIONARY_LIMIT);
        Dictionary { strings, ints }
    }
}

impl<'ast> Visit<'ast> for Literals {
    fn visit_expr(&mut self, expr: &'ast Expr) {
        if let Expr::Unary(ExprUnary {
            op: UnOp::Neg(_),
            expr: inner,
            ..
        }) = expr
            && let Expr::Lit(ExprLit { lit, .. }) = &**inner
        {
            self.add(lit, true);
            return;
        }
        visit::visit_expr(self, expr);
    }

    fn visit_lit(&mut self, lit: &'ast Lit) {
        self.add(lit, false);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        self.tokens(mac.tokens.clone());
    }

    // Docs are attributes; so are `#[cfg(feature = "x")]` and the like.
    fn visit_attribute(&mut self, _: &'ast syn::Attribute) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literals_in_code_tests_and_macros() {
        let lib = r#"
//! Docs: "not this".
#[cfg(feature = "nor-this")]
pub fn parse(s: &str) -> Result<u64, ()> {
    match s.strip_suffix('s') { Some(n) => n.parse().map_err(|_| ()), None => Err(()) }
}

#[test]
fn seconds() {
    assert_eq!(parse("90s"), Ok(90));
    assert_eq!(parse(b"5m".escape_ascii().to_string().as_str()), Err(()));
    let low = -40i8;
    assert!(low < 3 - 7);
}
"#;
        let found = dictionary_of([lib]);
        assert_eq!(found.strings, ["s", "5m", "90s"]);
        // `3 - 7` is read both ways; `-40i8` as written.
        assert_eq!(found.ints, [3, -7, 7, -40, 90]);
    }

    #[test]
    fn the_shortest_are_kept() {
        let word = |i: usize| "a".repeat(i % 7 + 1) + &i.to_string();
        let many: String = (0..300)
            .map(|i| format!("const X{i}: &str = {:?}; const N{i}: i32 = {i};\n", word(i)))
            .collect();
        let found = dictionary_of([many.as_str()]);
        let mut all: Vec<String> = (0..300).map(word).collect();
        all.sort_by(|a, b| (a.len(), a).cmp(&(b.len(), b)));
        all.truncate(DICTIONARY_LIMIT);
        assert_eq!(found.strings, all);
        assert_eq!(found.ints, (0..256).collect::<Vec<i128>>());
    }
}
