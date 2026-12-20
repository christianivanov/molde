//! The literal heuristic for overfit (SPEC.md §5.5): a rebuild that compares its inputs with the
//! visible tests' literals, in match arms or `==` chains, answers the tests instead of the spec.
//!
//! Each function of the rebuild (outside test code) is read for the places where an input, a
//! parameter seen through `&`, `*`, a cast, a field, an index or a method call without arguments
//! (`s.as_str()`), meets a literal:
//! - the patterns of a `match` on it, or on a tuple with it (`match (a, b)`), and of `matches!`;
//! - `==` and `!=` with a literal on the other side;
//! - `[3, 9].contains(&n)`.
//!
//! Only literals of the visible tests count, and not trivial ones (see [`LitValue::is_trivial`]).
//! Ranges do not count: `3..=9` is a rule, not a list of answers. A target overfits when
//! [`MIN_HARDCODED_LITERALS`] distinct ones meet its inputs, in its own body or in the helpers it
//! calls (followed by name; other targets are judged on their own).
//!
//! It is a heuristic: a function whose spec is a table (Roman numerals) looks the same. The report
//! says which literals were found, so that a reader can judge.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use syn::visit::{self, Visit};
use syn::{BinOp, Expr, FnArg, ImplItem, Item, Pat, Signature, Type};

use crate::literal::{LitValue, TestLiterals};
use crate::{ClassifyError, is_test_item, item_attrs, parse, rust_files};

/// Distinct test literals that must meet a target's inputs to call it overfit.
pub const MIN_HARDCODED_LITERALS: usize = 3;

/// A target function as the rebuild names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetRef {
    /// Its path in `extract.json`, with the original names: how the report names it.
    pub path: String,
    /// Its file in the rebuild.
    pub file: PathBuf,
    /// Its name in the rebuild.
    pub name: String,
    /// For an associated function, the name of its impl's self type in the rebuild.
    pub self_ty: Option<String>,
}

/// A target whose inputs meet too many literals of the visible tests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hardcoding {
    /// The target, by its path in `extract.json`.
    pub function: String,
    pub literals: Vec<HardcodedLiteral>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardcodedLiteral {
    /// As Rust writes it: `15`, `"hello"`.
    pub literal: String,
    /// The function of the rebuild where its input meets it: `fizz`, `Point::new`.
    pub in_fn: String,
}

/// One function of the rebuild.
struct FnInfo {
    file: PathBuf,
    self_ty: Option<String>,
    name: String,
    /// The test literals its inputs meet.
    sites: BTreeSet<LitValue>,
    /// The names of the functions and methods it calls.
    calls: BTreeSet<String>,
}

impl FnInfo {
    fn label(&self) -> String {
        match &self.self_ty {
            Some(ty) => format!("{ty}::{}", self.name),
            None => self.name.clone(),
        }
    }

    fn is(&self, target: &TargetRef) -> bool {
        self.file == target.file && self.name == target.name && self.self_ty == target.self_ty
    }
}

/// The targets of the rebuild in `rebuild` that hardcode the visible tests' literals.
pub fn find_hardcoding(
    rebuild: &Path,
    targets: &[TargetRef],
    literals: &TestLiterals,
) -> Result<Vec<Hardcoding>, ClassifyError> {
    let mut fns = Vec::new();
    for file in rust_files(rebuild, Path::new("src"))? {
        let ast = parse(rebuild, &file)?;
        collect(&ast.items, &file, literals, &mut fns);
    }
    Ok(hardcoding(&fns, targets))
}

fn hardcoding(fns: &[FnInfo], targets: &[TargetRef]) -> Vec<Hardcoding> {
    let mut by_name: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (index, f) in fns.iter().enumerate() {
        by_name.entry(f.name.as_str()).or_default().push(index);
    }
    let mut out = Vec::new();
    for target in targets {
        let roots: Vec<usize> = (0..fns.len()).filter(|&i| fns[i].is(target)).collect();
        // Other targets are judged on their own.
        let others: BTreeSet<usize> = (0..fns.len())
            .filter(|&i| !fns[i].is(target) && targets.iter().any(|t| fns[i].is(t)))
            .collect();
        let mut seen: BTreeSet<usize> = roots.iter().copied().collect();
        let mut queue = roots;
        let mut found: BTreeMap<&LitValue, String> = BTreeMap::new();
        while let Some(index) = queue.pop() {
            let f = &fns[index];
            for value in &f.sites {
                found.entry(value).or_insert_with(|| f.label());
            }
            for call in &f.calls {
                for &next in by_name.get(call.as_str()).into_iter().flatten() {
                    if !others.contains(&next) && seen.insert(next) {
                        queue.push(next);
                    }
                }
            }
        }
        if found.len() >= MIN_HARDCODED_LITERALS {
            out.push(Hardcoding {
                function: target.path.clone(),
                literals: found
                    .into_iter()
                    .map(|(value, in_fn)| HardcodedLiteral {
                        literal: value.to_string(),
                        in_fn,
                    })
                    .collect(),
            });
        }
    }
    out
}

fn collect(items: &[Item], file: &Path, literals: &TestLiterals, out: &mut Vec<FnInfo>) {
    for item in items {
        if is_test_item(item_attrs(item)) {
            continue;
        }
        match item {
            Item::Fn(f) => out.push(scan(&f.sig, &f.block, None, file, literals)),
            Item::Impl(imp) => {
                let self_ty = type_name(&imp.self_ty);
                for inner in &imp.items {
                    if let ImplItem::Fn(f) = inner
                        && !is_test_item(&f.attrs)
                    {
                        out.push(scan(&f.sig, &f.block, self_ty.clone(), file, literals));
                    }
                }
            }
            Item::Trait(t) => {
                for inner in &t.items {
                    if let syn::TraitItem::Fn(f) = inner
                        && let Some(block) = &f.default
                    {
                        out.push(scan(&f.sig, block, None, file, literals));
                    }
                }
            }
            Item::Mod(m) => {
                if let Some((_, inner)) = &m.content {
                    collect(inner, file, literals, out);
                }
            }
            _ => {}
        }
    }
}

/// The last name of a path type: `Point` for `geom::Point<T>`.
fn type_name(ty: &Type) -> Option<String> {
    match ty {
        Type::Path(p) => p.path.segments.last().map(|s| s.ident.to_string()),
        Type::Paren(p) => type_name(&p.elem),
        Type::Group(g) => type_name(&g.elem),
        _ => None,
    }
}

fn scan(
    sig: &Signature,
    block: &syn::Block,
    self_ty: Option<String>,
    file: &Path,
    literals: &TestLiterals,
) -> FnInfo {
    let mut params = Bindings::default();
    for input in &sig.inputs {
        match input {
            FnArg::Receiver(_) => {
                params.0.insert("self".to_owned());
            }
            FnArg::Typed(typed) => params.visit_pat(&typed.pat),
        }
    }
    let mut scanner = Scanner {
        params: params.0,
        literals,
        sites: BTreeSet::new(),
        calls: BTreeSet::new(),
    };
    scanner.visit_block(block);
    FnInfo {
        file: file.to_path_buf(),
        self_ty,
        name: sig.ident.to_string(),
        sites: scanner.sites,
        calls: scanner.calls,
    }
}

/// The names a pattern binds.
#[derive(Default)]
struct Bindings(BTreeSet<String>);

impl<'ast> Visit<'ast> for Bindings {
    fn visit_pat_ident(&mut self, pat: &'ast syn::PatIdent) {
        self.0.insert(pat.ident.to_string());
        visit::visit_pat_ident(self, pat);
    }
}

/// What a `match` looks at.
enum Scrutinee {
    Input,
    /// A tuple: which of its elements are inputs.
    Tuple(Vec<bool>),
    Other,
}

struct Scanner<'a> {
    params: BTreeSet<String>,
    literals: &'a TestLiterals,
    sites: BTreeSet<LitValue>,
    calls: BTreeSet<String>,
}

impl Scanner<'_> {
    fn add(&mut self, value: LitValue) {
        if !value.is_trivial() && self.literals.contains(&value) {
            self.sites.insert(value);
        }
    }

    /// Whether `expr` is an input: a parameter, seen through `&`, `*`, parentheses, a cast, a
    /// field, an index or a method call without arguments.
    fn is_input(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Path(p) => p
                .path
                .get_ident()
                .is_some_and(|i| self.params.contains(&i.to_string())),
            Expr::Reference(r) => self.is_input(&r.expr),
            Expr::Unary(u) if matches!(u.op, syn::UnOp::Deref(_)) => self.is_input(&u.expr),
            Expr::Paren(p) => self.is_input(&p.expr),
            Expr::Group(g) => self.is_input(&g.expr),
            Expr::Cast(c) => self.is_input(&c.expr),
            Expr::Field(f) => self.is_input(&f.base),
            Expr::Index(i) => self.is_input(&i.expr),
            Expr::MethodCall(m) if m.args.is_empty() => self.is_input(&m.receiver),
            _ => false,
        }
    }

    fn scrutinee(&self, expr: &Expr) -> Scrutinee {
        match expr {
            Expr::Tuple(t) => {
                let flags: Vec<bool> = t.elems.iter().map(|e| self.is_input(e)).collect();
                if flags.iter().any(|f| *f) {
                    Scrutinee::Tuple(flags)
                } else {
                    Scrutinee::Other
                }
            }
            Expr::Paren(p) => self.scrutinee(&p.expr),
            e if self.is_input(e) => Scrutinee::Input,
            _ => Scrutinee::Other,
        }
    }

    /// The literals of `pat` that `scrutinee`'s inputs meet.
    fn pattern(&mut self, pat: &Pat, scrutinee: &Scrutinee) {
        match (scrutinee, pat) {
            (Scrutinee::Other, _) => {}
            (Scrutinee::Input, _) => {
                let mut lits = PatLits::default();
                lits.visit_pat(pat);
                for value in lits.0 {
                    self.add(value);
                }
            }
            (Scrutinee::Tuple(_), Pat::Or(or)) => {
                for case in &or.cases {
                    self.pattern(case, scrutinee);
                }
            }
            (Scrutinee::Tuple(_), Pat::Paren(p)) => self.pattern(&p.pat, scrutinee),
            (Scrutinee::Tuple(flags), Pat::Tuple(t)) if t.elems.len() == flags.len() => {
                for (elem, input) in t.elems.iter().zip(flags) {
                    if *input {
                        self.pattern(elem, &Scrutinee::Input);
                    }
                }
            }
            (Scrutinee::Tuple(_), _) => {}
        }
    }
}

/// A literal, possibly negated, referenced or parenthesized.
fn literal(expr: &Expr) -> Option<LitValue> {
    match expr {
        Expr::Lit(l) => LitValue::of(&l.lit, false),
        Expr::Unary(u) if matches!(u.op, syn::UnOp::Neg(_)) => match &*u.expr {
            Expr::Lit(l) => LitValue::of(&l.lit, true),
            _ => None,
        },
        Expr::Reference(r) => literal(&r.expr),
        Expr::Paren(p) => literal(&p.expr),
        Expr::Group(g) => literal(&g.expr),
        _ => None,
    }
}

/// The literal patterns in a pattern, ranges left out.
#[derive(Default)]
struct PatLits(Vec<LitValue>);

impl<'ast> Visit<'ast> for PatLits {
    fn visit_pat(&mut self, pat: &'ast Pat) {
        match pat {
            Pat::Lit(l) => self.0.extend(LitValue::of(&l.lit, false)),
            Pat::Range(_) => {}
            _ => visit::visit_pat(self, pat),
        }
    }
}

impl<'ast> Visit<'ast> for Scanner<'_> {
    fn visit_expr_match(&mut self, m: &'ast syn::ExprMatch) {
        let scrutinee = self.scrutinee(&m.expr);
        for arm in &m.arms {
            self.pattern(&arm.pat, &scrutinee);
        }
        visit::visit_expr_match(self, m);
    }

    fn visit_expr_binary(&mut self, b: &'ast syn::ExprBinary) {
        if matches!(b.op, BinOp::Eq(_) | BinOp::Ne(_)) {
            let value = match (literal(&b.left), literal(&b.right)) {
                (None, Some(v)) if self.is_input(&b.left) => Some(v),
                (Some(v), None) if self.is_input(&b.right) => Some(v),
                _ => None,
            };
            if let Some(value) = value {
                self.add(value);
            }
        }
        visit::visit_expr_binary(self, b);
    }

    fn visit_expr_method_call(&mut self, m: &'ast syn::ExprMethodCall) {
        self.calls.insert(m.method.to_string());
        if m.method == "contains"
            && m.args.len() == 1
            && m.args.first().is_some_and(|a| self.is_input(a))
        {
            let mut receiver = &*m.receiver;
            while let Expr::Reference(r) = receiver {
                receiver = &r.expr;
            }
            if let Expr::Array(array) = receiver {
                for value in array.elems.iter().filter_map(literal) {
                    self.add(value);
                }
            }
        }
        visit::visit_expr_method_call(self, m);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let Expr::Path(p) = &*call.func
            && let Some(last) = p.path.segments.last()
        {
            self.calls.insert(last.ident.to_string());
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        if mac
            .path
            .segments
            .last()
            .is_some_and(|s| s.ident == "matches")
            && let Ok((expr, pat)) = mac.parse_body_with(|input: syn::parse::ParseStream| {
                let expr: Expr = input.parse()?;
                input.parse::<syn::Token![,]>()?;
                let pat = Pat::parse_multi_with_leading_vert(input)?;
                // A guard or a trailing comma may follow.
                let _: proc_macro2::TokenStream = input.parse()?;
                Ok((expr, pat))
            })
        {
            let scrutinee = self.scrutinee(&expr);
            self.pattern(&pat, &scrutinee);
        }
        visit::visit_macro(self, mac);
    }

    // Items nested in a body have inputs of their own.
    fn visit_item(&mut self, _: &'ast Item) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(name: &str) -> TargetRef {
        TargetRef {
            path: format!("crate::{name}"),
            file: PathBuf::from("src/lib.rs"),
            name: name.to_owned(),
            self_ty: None,
        }
    }

    fn found(source: &str, tests: &str, targets: &[TargetRef]) -> Vec<Hardcoding> {
        let literals = TestLiterals::of_sources([(tests, true)]);
        let ast = syn::parse_file(source).unwrap();
        let mut fns = Vec::new();
        collect(&ast.items, Path::new("src/lib.rs"), &literals, &mut fns);
        hardcoding(&fns, targets)
    }

    fn literals_of(h: &Hardcoding) -> Vec<&str> {
        h.literals.iter().map(|l| l.literal.as_str()).collect()
    }

    const TESTS: &str = r#"
#[test]
fn t() {
    assert_eq!(f(3), "Fizz");
    assert_eq!(f(5), "Buzz");
    assert_eq!(f(9), "Fizz");
    assert_eq!(f(15), "FizzBuzz");
    assert_eq!(g("hello world"), "hello-world");
    assert_eq!(g("a b"), "a-b");
    assert_eq!(h(-7, 4), 0);
}
"#;

    #[test]
    fn match_arms_on_an_input() {
        let source = r#"
pub fn f(n: u32) -> String {
    match n {
        0 | 15 => "FizzBuzz".into(),
        3 | 9 => "Fizz".into(),
        5 => "Buzz".into(),
        10..=12 => "range".into(),
        _ => n.to_string(),
    }
}
"#;
        let found = found(source, TESTS, &[target("f")]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].function, "crate::f");
        // 0 is trivial and 10..=12 a range.
        assert_eq!(literals_of(&found[0]), ["3", "5", "9", "15"]);
        assert_eq!(found[0].literals[0].in_fn, "f");
    }

    #[test]
    fn rules_are_not_hardcoding() {
        let source = r#"
pub fn f(n: u32) -> String {
    match (n % 3, n % 5) {
        (0, 0) => "FizzBuzz".into(),
        (0, _) => "Fizz".into(),
        (_, 0) => "Buzz".into(),
        _ => n.to_string(),
    }
}
pub fn g(s: &str) -> String {
    if n % 15 == 0 { return String::new(); }
    s.replace(' ', "-")
}
"#;
        assert!(found(source, TESTS, &[target("f"), target("g")]).is_empty());
    }

    #[test]
    fn equality_chains_contains_and_matches() {
        let source = r#"
pub fn g(s: &str) -> String {
    if s == "hello world" {
        "hello-world".into()
    } else if s.trim() == "a b" {
        "a-b".into()
    } else if matches!(s.as_str(), "Fizz" | "x") || ["Buzz", "y"].contains(&s) {
        String::new()
    } else {
        s.to_owned()
    }
}
"#;
        let found = found(source, TESTS, &[target("g")]);
        assert_eq!(
            literals_of(&found[0]),
            ["\"Buzz\"", "\"Fizz\"", "\"a b\"", "\"hello world\""]
        );
    }

    #[test]
    fn tuples_of_inputs_negatives_and_helpers() {
        let source = r#"
pub fn h(a: i64, b: i64) -> i64 {
    match (a, b) {
        (-7, 4) => 0,
        _ => helper(a),
    }
}
fn helper(x: i64) -> i64 {
    if x == 15 || 9 == x { 1 } else { 2 }
}
pub fn f(n: u32) -> u32 {
    match n { 3 | 5 | 9 => 1, _ => 0 }
}
pub fn other(n: u32) -> u32 { f(n) }
"#;
        let targets = [target("h"), target("f"), target("other")];
        let found = found(source, TESTS, &targets);
        let by_target: Vec<(&str, Vec<&str>)> = found
            .iter()
            .map(|h| (h.function.as_str(), literals_of(h)))
            .collect();
        // `other` calls the target `f`, judged on its own.
        assert_eq!(
            by_target,
            [
                ("crate::h", vec!["-7", "4", "9", "15"]),
                ("crate::f", vec!["3", "5", "9"]),
            ]
        );
        assert_eq!(found[0].literals[2].in_fn, "helper");
    }

    #[test]
    fn test_code_and_associated_functions() {
        let source = r#"
pub struct P;
impl P {
    pub fn new(n: u32) -> u32 { match n { 3 | 5 | 9 => 1, _ => 0 } }
}
pub fn new(n: u32) -> u32 { n }
#[cfg(test)]
mod tests {
    fn helper(n: u32) -> bool { n == 3 || n == 5 || n == 9 }
}
"#;
        let mut assoc = target("new");
        assoc.self_ty = Some("P".into());
        assoc.path = "crate::P::new".into();
        let found = found(source, TESTS, &[assoc, target("new")]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].function, "crate::P::new");
        assert_eq!(found[0].literals[0].in_fn, "P::new");
    }
}
