//! Mutants for the sensitivity calibration (SPEC.md §5.4, T3.5): small changes to a target's
//! body that its tests should notice, to check that the harness's generator can tell them from
//! the original.
//!
//! All the mutants of a crate live in one copy of it, compiled once (mutant schemata): each
//! mutated expression `e` becomes `if crate::__molde_mutants::is(N) { e' } else { e }`, and the
//! harness turns mutant `N` on at run time. So every mutation must compile wherever it appears.
//! Most operators keep the type of what they change whatever it is:
//!
//! - a comparison flips its strictness (`<` and `<=`, `>` and `>=`) or its sense (`==`, `!=`);
//! - `&&` and `||` swap;
//! - the condition of an `if` is negated (not an `if let`);
//! - an integer literal moves by one, toward zero (`0` becomes `1`), so it stays in its type;
//! - `true` and `false` swap.
//!
//! The others usually do, but not always, since the types are not known here: `+` and `-`, `*`
//! and `/` swap (and their `=` forms), a range gains or loses its `=`, a `!` or a `-` goes away,
//! and some methods swap with their mirror (`max` and `min`, `checked_add` and `checked_sub`…).
//! The mutants that do not compile are found from the compiler's errors ([`mutant_at`]) and
//! dropped (`drop`), and the crate is built again.
//!
//! Only expressions run at run time are mutated: not patterns, types, array lengths, generic
//! arguments, nested items, macro arguments or `const fn` bodies, where a call to `is` cannot be.
//! Each target gets at most `per_fn` mutants, chosen by the seed among all the places it has.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use syn::visit::{self, Visit};
use syn::visit_mut::{self, VisitMut};
use syn::{BinOp, Expr, ExprLit, Lit, UnOp};

use crate::output::print;

/// The module the mutant crate gets, with the switch.
pub const MUTANTS_MODULE: &str = "__molde_mutants";

/// Appended to the library root of the mutant crate.
const MODULE_TEXT: &str = "
/// The mutant switch of molde's sensitivity calibration.
#[doc(hidden)]
#[allow(dead_code, missing_docs)]
pub mod __molde_mutants {
    static ACTIVE: ::core::sync::atomic::AtomicU32 = ::core::sync::atomic::AtomicU32::new(0);

    /// Turns mutant `id` on, and every other off (`0`: none).
    pub fn set(id: u32) {
        ACTIVE.store(id, ::core::sync::atomic::Ordering::SeqCst);
    }

    /// Whether mutant `id` is on.
    #[inline(never)]
    pub fn is(id: u32) -> bool {
        ACTIVE.load(::core::sync::atomic::Ordering::SeqCst) == id
    }
}
";

/// A function to mutate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutationTarget {
    /// Its path where it is declared, such as `crate::stats::median`.
    pub path: String,
    /// The file it is declared in, relative to the crate root.
    pub file: PathBuf,
    /// The line of its name.
    pub line: usize,
}

/// How a mutant changes the code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operator {
    /// `<` and `<=`, `>` and `>=`.
    Boundary,
    /// `==` and `!=`.
    Equality,
    /// `&&` and `||`.
    Logical,
    /// `if c` becomes `if !(c)`.
    Condition,
    /// An integer literal moves by one.
    Literal,
    /// `true` and `false`.
    Bool,
    /// `+` and `-`, `*` and `/`, and their `=` forms.
    Arithmetic,
    /// A range's end is in or out: `..` and `..=`.
    Range,
    /// A `!` or a `-` goes away.
    Negation,
    /// A method and its mirror: `max` and `min`, `checked_add` and `checked_sub`…
    Method,
}

/// Methods that swap with their mirror, the same in both directions.
const MIRRORS: &[(&str, &str)] = &[
    ("max", "min"),
    ("max_by", "min_by"),
    ("max_by_key", "min_by_key"),
    ("checked_add", "checked_sub"),
    ("saturating_add", "saturating_sub"),
    ("wrapping_add", "wrapping_sub"),
    ("overflowing_add", "overflowing_sub"),
    ("starts_with", "ends_with"),
    ("strip_prefix", "strip_suffix"),
    ("trim_start", "trim_end"),
    ("first", "last"),
    ("find", "rfind"),
    ("split_first", "split_last"),
];

fn mirror(name: &str) -> Option<&'static str> {
    MIRRORS.iter().find_map(|&(a, b)| {
        if name == a {
            Some(b)
        } else if name == b {
            Some(a)
        } else {
            None
        }
    })
}

/// One mutant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mutant {
    /// Its number in the mutant crate, from 1.
    pub id: u32,
    /// The function it changes, by the path where it is declared.
    pub target: String,
    pub operator: Operator,
    /// The line of the expression it changes.
    pub line: usize,
    /// What it does, such as "`<` to `<=`".
    pub change: String,
}

/// The mutant crate's changed files and its mutants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutantPlan {
    /// New contents of files, relative to the crate root.
    pub files: BTreeMap<PathBuf, String>,
    pub mutants: Vec<Mutant>,
}

/// Mutates `targets` in the crate whose sources `files` holds (relative paths, the library root
/// `lib_root` and every target's file at least). Each target gets at most `per_fn` mutants,
/// chosen by `seed`. A target that cannot be found, or is a `const fn`, gets none. The mutants
/// in `drop` (by id) are left out; the others keep their ids, so that a plan made again without
/// the mutants that did not compile still matches a harness made for the first one.
pub fn mutants(
    files: &BTreeMap<PathBuf, String>,
    lib_root: &Path,
    targets: &[MutationTarget],
    per_fn: usize,
    seed: u64,
    drop: &BTreeSet<u32>,
) -> Result<MutantPlan, String> {
    let mut parsed: BTreeMap<PathBuf, syn::File> = BTreeMap::new();
    let mut mutants = Vec::new();
    let mut next = 1u32;
    for target in targets {
        if !parsed.contains_key(&target.file) {
            let text = files
                .get(&target.file)
                .ok_or_else(|| format!("no source for {}", target.file.display()))?;
            let file =
                syn::parse_file(text).map_err(|e| format!("{}: {e}", target.file.display()))?;
            parsed.insert(target.file.clone(), file);
        }
        let Some(file) = parsed.get_mut(&target.file) else {
            continue;
        };
        let name = target.path.rsplit("::").next().unwrap_or(&target.path);
        let Some(block) = find_fn(&mut file.items, name, target.line) else {
            continue;
        };
        // First the places, then the chosen ones, in the same order.
        let mut counter = Mutator::counting();
        counter.visit_block_mut(&mut block.clone());
        let chosen = choose(counter.found.len(), per_fn, seed, &target.path);
        let ids: BTreeMap<usize, u32> = chosen
            .iter()
            .map(|&site| {
                let id = next;
                next += 1;
                (site, id)
            })
            .filter(|(_, id)| !drop.contains(id))
            .collect();
        let mut apply = Mutator::applying(ids.clone());
        apply.visit_block_mut(block);
        for (site, id) in ids {
            let (operator, line, change) = counter.found[site].clone();
            mutants.push(Mutant {
                id,
                target: target.path.clone(),
                operator,
                line,
                change,
            });
        }
    }
    let mut out = BTreeMap::new();
    for (path, file) in parsed {
        out.insert(path, print(file));
    }
    let root = match out.remove(lib_root) {
        Some(text) => text,
        None => files
            .get(lib_root)
            .cloned()
            .ok_or_else(|| format!("no source for {}", lib_root.display()))?,
    };
    out.insert(lib_root.to_owned(), root + MODULE_TEXT);
    mutants.sort_by_key(|m| m.id);
    Ok(MutantPlan {
        files: out,
        mutants,
    })
}

/// The body of the non-`const` function `name` whose name is on `line`, in `items` or in the
/// modules and inherent impls inside them.
fn find_fn<'a>(items: &'a mut [syn::Item], name: &str, line: usize) -> Option<&'a mut syn::Block> {
    for item in items {
        let found = match item {
            syn::Item::Fn(f) if is(&f.sig, name, line) => Some(&mut *f.block),
            syn::Item::Mod(m) => m
                .content
                .as_mut()
                .and_then(|(_, items)| find_fn(items, name, line)),
            syn::Item::Impl(i) if i.trait_.is_none() => {
                i.items.iter_mut().find_map(|it| match it {
                    syn::ImplItem::Fn(f) if is(&f.sig, name, line) => Some(&mut f.block),
                    _ => None,
                })
            }
            _ => None,
        };
        if found.is_some() {
            return found;
        }
    }
    None
}

fn is(sig: &syn::Signature, name: &str, line: usize) -> bool {
    sig.ident == name && sig.ident.span().start().line == line && sig.constness.is_none()
}

/// Which of `count` places get a mutant: all if at most `per_fn`, otherwise `per_fn` of them,
/// by a hash of the seed, the function and the place.
fn choose(count: usize, per_fn: usize, seed: u64, path: &str) -> Vec<usize> {
    let mut places: Vec<usize> = (0..count).collect();
    if count > per_fn {
        let key = |i: &usize| {
            let mut hash: u64 = 0xcbf2_9ce4_8422_2325 ^ seed;
            for byte in path.bytes().chain(i.to_le_bytes()) {
                hash ^= u64::from(byte);
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
            hash
        };
        places.sort_by_key(key);
        places.truncate(per_fn);
        places.sort_unstable();
    }
    places
}

/// Walks a body in a fixed order: counting the places, or mutating the chosen ones.
struct Mutator {
    /// Places seen so far, in order: operator, line, change.
    found: Vec<(Operator, usize, String)>,
    /// When applying: the place number of each mutant.
    apply: Option<BTreeMap<usize, u32>>,
}

impl Mutator {
    fn counting() -> Self {
        Self {
            found: Vec::new(),
            apply: None,
        }
    }

    fn applying(ids: BTreeMap<usize, u32>) -> Self {
        Self {
            found: Vec::new(),
            apply: Some(ids),
        }
    }

    /// Records a place; returns the mutant id when it is to be applied.
    fn place(&mut self, operator: Operator, line: usize, change: String) -> Option<u32> {
        let index = self.found.len();
        self.found.push((operator, line, change));
        self.apply.as_ref()?.get(&index).copied()
    }
}

/// `(if crate::__molde_mutants::is(id) { mutated } else { original })`, in parentheses so
/// that it means the same wherever it stands (an `if` that starts a statement would end it).
fn switch(id: u32, mutated: Expr, original: Expr) -> Expr {
    let module = syn::Ident::new(MUTANTS_MODULE, proc_macro2::Span::call_site());
    let id = syn::LitInt::new(&id.to_string(), proc_macro2::Span::call_site());
    syn::parse_quote!((if crate::#module::is(#id) { #mutated } else { #original }))
}

fn line_of(expr: &Expr) -> usize {
    syn::spanned::Spanned::span(expr).start().line
}

/// The literal one step toward zero (`0` goes to `1`), with the same suffix.
fn shifted(lit: &syn::LitInt) -> Option<syn::LitInt> {
    let value: u128 = lit.base10_parse().ok()?;
    let new = if value == 0 { 1 } else { value - 1 };
    Some(syn::LitInt::new(
        &format!("{new}{}", lit.suffix()),
        lit.span(),
    ))
}

impl VisitMut for Mutator {
    fn visit_expr_mut(&mut self, expr: &mut Expr) {
        // `-128i8`: the literal only fits negated, so the negation is the place.
        if let Expr::Unary(unary) = expr
            && matches!(unary.op, UnOp::Neg(_))
            && let Expr::Lit(ExprLit {
                lit: Lit::Int(lit), ..
            }) = &*unary.expr
        {
            if let Some(new) = shifted(lit) {
                let change = format!("-{} to -{}", lit.base10_digits(), new.base10_digits());
                if let Some(id) = self.place(Operator::Literal, line_of(expr), change) {
                    let mutated: Expr = syn::parse_quote!(-#new);
                    *expr = switch(id, mutated, expr.clone());
                }
            }
            return;
        }
        // Inner places first, so that a mutated expression holds the switches inside it.
        visit_mut::visit_expr_mut(self, expr);
        let line = line_of(expr);
        let mutated = match expr {
            Expr::Binary(binary) => {
                let (operator, new, change): (Operator, BinOp, &str) = match binary.op {
                    BinOp::Lt(_) => (Operator::Boundary, syn::parse_quote!(<=), "`<` to `<=`"),
                    BinOp::Le(_) => (Operator::Boundary, syn::parse_quote!(<), "`<=` to `<`"),
                    BinOp::Gt(_) => (Operator::Boundary, syn::parse_quote!(>=), "`>` to `>=`"),
                    BinOp::Ge(_) => (Operator::Boundary, syn::parse_quote!(>), "`>=` to `>`"),
                    BinOp::Eq(_) => (Operator::Equality, syn::parse_quote!(!=), "`==` to `!=`"),
                    BinOp::Ne(_) => (Operator::Equality, syn::parse_quote!(==), "`!=` to `==`"),
                    BinOp::And(_) => (Operator::Logical, syn::parse_quote!(||), "`&&` to `||`"),
                    BinOp::Or(_) => (Operator::Logical, syn::parse_quote!(&&), "`||` to `&&`"),
                    BinOp::Add(_) => (Operator::Arithmetic, syn::parse_quote!(-), "`+` to `-`"),
                    BinOp::Sub(_) => (Operator::Arithmetic, syn::parse_quote!(+), "`-` to `+`"),
                    BinOp::Mul(_) => (Operator::Arithmetic, syn::parse_quote!(/), "`*` to `/`"),
                    BinOp::Div(_) => (Operator::Arithmetic, syn::parse_quote!(*), "`/` to `*`"),
                    BinOp::AddAssign(_) => {
                        (Operator::Arithmetic, syn::parse_quote!(-=), "`+=` to `-=`")
                    }
                    BinOp::SubAssign(_) => {
                        (Operator::Arithmetic, syn::parse_quote!(+=), "`-=` to `+=`")
                    }
                    BinOp::MulAssign(_) => {
                        (Operator::Arithmetic, syn::parse_quote!(/=), "`*=` to `/=`")
                    }
                    BinOp::DivAssign(_) => {
                        (Operator::Arithmetic, syn::parse_quote!(*=), "`/=` to `*=`")
                    }
                    _ => return,
                };
                self.place(operator, line, change.to_owned()).map(|id| {
                    let mut changed = binary.clone();
                    changed.op = new;
                    (id, Expr::Binary(changed))
                })
            }
            Expr::Lit(ExprLit {
                lit: Lit::Int(lit), ..
            }) => {
                let Some(new) = shifted(lit) else { return };
                let change = format!("{} to {}", lit.base10_digits(), new.base10_digits());
                self.place(Operator::Literal, line, change)
                    .map(|id| (id, syn::parse_quote!(#new)))
            }
            Expr::Lit(ExprLit {
                lit: Lit::Bool(b), ..
            }) => {
                let change = format!("`{}` to `{}`", b.value, !b.value);
                let flipped = syn::LitBool::new(!b.value, b.span);
                self.place(Operator::Bool, line, change)
                    .map(|id| (id, syn::parse_quote!(#flipped)))
            }
            Expr::Range(range) if range.end.is_some() => {
                let (limits, change): (syn::RangeLimits, &str) = match range.limits {
                    syn::RangeLimits::HalfOpen(_) => (syn::parse_quote!(..=), "`..` to `..=`"),
                    syn::RangeLimits::Closed(_) => (syn::parse_quote!(..), "`..=` to `..`"),
                };
                self.place(Operator::Range, line, change.to_owned())
                    .map(|id| {
                        let mut changed = range.clone();
                        changed.limits = limits;
                        (id, Expr::Range(changed))
                    })
            }
            Expr::Unary(unary) if matches!(unary.op, UnOp::Not(_) | UnOp::Neg(_)) => {
                let change = match unary.op {
                    UnOp::Not(_) => "`!` removed",
                    _ => "`-` removed",
                };
                self.place(Operator::Negation, line, change.to_owned())
                    .map(|id| (id, (*unary.expr).clone()))
            }
            Expr::MethodCall(call) => {
                let Some(other) = mirror(&call.method.to_string()) else {
                    return;
                };
                let change = format!("`{}` to `{other}`", call.method);
                self.place(Operator::Method, line, change).map(|id| {
                    let mut changed = call.clone();
                    changed.method = syn::Ident::new(other, call.method.span());
                    (id, Expr::MethodCall(changed))
                })
            }
            Expr::If(e) if !has_let(&e.cond) => {
                let cond_line = line_of(&e.cond);
                if let Some(id) =
                    self.place(Operator::Condition, cond_line, "`if c` to `if !(c)`".into())
                {
                    let cond = (*e.cond).clone();
                    *e.cond = switch(id, syn::parse_quote!(!(#cond)), cond);
                }
                None
            }
            _ => None,
        };
        if let Some((id, new)) = mutated {
            *expr = switch(id, new, expr.clone());
        }
    }

    // Where a call to `is` cannot be, or the code does not run as such.
    fn visit_pat_mut(&mut self, _: &mut syn::Pat) {}
    fn visit_type_mut(&mut self, _: &mut syn::Type) {}
    fn visit_item_mut(&mut self, _: &mut syn::Item) {}
    fn visit_generic_argument_mut(&mut self, _: &mut syn::GenericArgument) {}
    fn visit_attribute_mut(&mut self, _: &mut syn::Attribute) {}
    fn visit_macro_mut(&mut self, _: &mut syn::Macro) {}
    fn visit_expr_const_mut(&mut self, _: &mut syn::ExprConst) {}

    fn visit_expr_repeat_mut(&mut self, repeat: &mut syn::ExprRepeat) {
        // `[x; N]`: the length is a constant.
        self.visit_expr_mut(&mut repeat.expr);
    }
}

/// The mutant whose switch holds `line` and `column` (both from 1, as rustc gives them) in a
/// file of the mutant crate: the innermost one. A compiler error there is that mutant's doing.
pub fn mutant_at(text: &str, line: usize, column: usize) -> Option<u32> {
    let file = syn::parse_file(text).ok()?;
    let mut finder = SwitchFinder {
        at: (line, column.saturating_sub(1)),
        found: None,
    };
    finder.visit_file(&file);
    finder.found
}

struct SwitchFinder {
    /// Line from 1, column from 0, as proc-macro2 counts.
    at: (usize, usize),
    /// The innermost switch around `at` so far.
    found: Option<u32>,
}

impl<'ast> Visit<'ast> for SwitchFinder {
    fn visit_expr_if(&mut self, e: &'ast syn::ExprIf) {
        if let Some(id) = switch_id(&e.cond) {
            let span = syn::spanned::Spanned::span(e);
            let (start, end) = (span.start(), span.end());
            if (start.line, start.column) <= self.at && self.at < (end.line, end.column) {
                // Visited from the outside in: a later one is inside an earlier one.
                self.found = Some(id);
            }
        }
        visit::visit_expr_if(self, e);
    }
}

/// `N` when `cond` is `crate::__molde_mutants::is(N)`.
fn switch_id(cond: &Expr) -> Option<u32> {
    let Expr::Call(call) = cond else { return None };
    let Expr::Path(path) = &*call.func else {
        return None;
    };
    let names: Vec<String> = path
        .path
        .segments
        .iter()
        .map(|s| s.ident.to_string())
        .collect();
    if names != ["crate", MUTANTS_MODULE, "is"] {
        return None;
    }
    match call.args.first()? {
        Expr::Lit(ExprLit {
            lit: Lit::Int(id), ..
        }) => id.base10_parse().ok(),
        _ => None,
    }
}

/// Whether a condition holds `let` (`if let`, let chains).
fn has_let(expr: &Expr) -> bool {
    match expr {
        Expr::Let(_) => true,
        Expr::Binary(b) => has_let(&b.left) || has_let(&b.right),
        Expr::Paren(p) => has_let(&p.expr),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIB: &str = "
pub fn clamp(x: i64, lo: i64, hi: i64) -> i64 {
    if x < lo { lo } else if x > hi && hi != 0 { hi } else { x + 1 }
}

pub const fn fixed() -> u8 { if true { 1 } else { 2 } }

pub fn table() -> [u8; 4] {
    let v = [0u8; 4];
    match v[0] { 1..=3 => v, _ => [-128i8 as u8; 4] }
}

pub struct P;
impl P {
    pub fn new(flag: bool) -> Option<u8> {
        if let Some(x) = Some(3u8) { if flag { return Some(x) } }
        assert!(flag == true);
        None
    }
}
";

    fn plan(per_fn: usize, targets: &[(&str, usize)]) -> MutantPlan {
        let files = BTreeMap::from([(PathBuf::from("src/lib.rs"), LIB.to_owned())]);
        let targets: Vec<MutationTarget> = targets
            .iter()
            .map(|(path, line)| MutationTarget {
                path: (*path).to_owned(),
                file: PathBuf::from("src/lib.rs"),
                line: *line,
            })
            .collect();
        mutants(
            &files,
            Path::new("src/lib.rs"),
            &targets,
            per_fn,
            7,
            &BTreeSet::new(),
        )
        .unwrap()
    }

    #[test]
    fn every_place_gets_a_switch() {
        let plan = plan(
            100,
            &[
                ("crate::clamp", 2),
                ("crate::table", 8),
                ("crate::P::new", 15),
            ],
        );
        let changes: Vec<(&str, Operator, &str)> = plan
            .mutants
            .iter()
            .map(|m| (m.target.as_str(), m.operator, m.change.as_str()))
            .collect();
        assert_eq!(
            changes,
            [
                ("crate::clamp", Operator::Boundary, "`<` to `<=`"),
                ("crate::clamp", Operator::Boundary, "`>` to `>=`"),
                ("crate::clamp", Operator::Literal, "0 to 1"),
                ("crate::clamp", Operator::Equality, "`!=` to `==`"),
                ("crate::clamp", Operator::Logical, "`&&` to `||`"),
                ("crate::clamp", Operator::Literal, "1 to 0"),
                ("crate::clamp", Operator::Arithmetic, "`+` to `-`"),
                ("crate::clamp", Operator::Condition, "`if c` to `if !(c)`"),
                ("crate::clamp", Operator::Condition, "`if c` to `if !(c)`"),
                // Not the array lengths, nor the pattern's range: the element, the index and
                // the negated literal.
                ("crate::table", Operator::Literal, "0 to 1"),
                ("crate::table", Operator::Literal, "0 to 1"),
                ("crate::table", Operator::Literal, "-128 to -127"),
                // Not the `if let`, nor what `assert!` holds.
                ("crate::P::new", Operator::Literal, "3 to 2"),
                ("crate::P::new", Operator::Condition, "`if c` to `if !(c)`"),
            ]
        );
        let ids: Vec<u32> = plan.mutants.iter().map(|m| m.id).collect();
        assert_eq!(ids, (1..=14).collect::<Vec<_>>());
        let text = &plan.files[Path::new("src/lib.rs")];
        assert!(text.contains("crate::__molde_mutants::is(1)"), "{text}");
        assert!(text.contains("pub mod __molde_mutants"), "{text}");
        assert!(text.contains("; 4]"), "{text}");
        assert!(text.contains("1..=3 =>"), "{text}");
        // The const fn is left alone.
        let fixed = &text[text.find("fn fixed").unwrap()..text.find("fn table").unwrap()];
        assert!(!fixed.contains("molde"), "{fixed}");
        assert!(syn::parse_file(text).is_ok());
    }

    const LOOSE: &str = "
pub fn span(v: &[i64], s: &str) -> i64 {
    let top = v.iter().copied().max().unwrap_or(-v.len() as i64);
    let mut n = top;
    n -= v[0..v.len()].len() as i64;
    if !s.starts_with('x') { n } else { -n }
}
";

    fn loose(drop: &[u32]) -> MutantPlan {
        let files = BTreeMap::from([(PathBuf::from("src/lib.rs"), LOOSE.to_owned())]);
        let target = MutationTarget {
            path: "crate::span".to_owned(),
            file: PathBuf::from("src/lib.rs"),
            line: 2,
        };
        let drop = drop.iter().copied().collect();
        mutants(&files, Path::new("src/lib.rs"), &[target], 100, 7, &drop).unwrap()
    }

    #[test]
    fn operators_that_may_not_compile() {
        let plan = loose(&[]);
        let changes: Vec<(u32, Operator, &str)> = plan
            .mutants
            .iter()
            .map(|m| (m.id, m.operator, m.change.as_str()))
            .collect();
        assert_eq!(
            changes,
            [
                (1, Operator::Method, "`max` to `min`"),
                (2, Operator::Negation, "`-` removed"),
                // Inner places first: the literal, then the range around it.
                (3, Operator::Literal, "0 to 1"),
                (4, Operator::Range, "`..` to `..=`"),
                (5, Operator::Arithmetic, "`-=` to `+=`"),
                (6, Operator::Method, "`starts_with` to `ends_with`"),
                (7, Operator::Negation, "`!` removed"),
                (8, Operator::Negation, "`-` removed"),
                (9, Operator::Condition, "`if c` to `if !(c)`"),
            ]
        );

        // A compiler error inside a switch is that switch's mutant: the innermost one.
        let text = &plan.files[Path::new("src/lib.rs")];
        let at = |needle: &str| {
            let offset = text.find(needle).unwrap();
            let line = text[..offset].matches('\n').count() + 1;
            let column = offset - text[..offset].rfind('\n').map_or(0, |n| n + 1) + 1;
            mutant_at(text, line, column)
        };
        assert_eq!(at(".min()"), Some(1));
        assert_eq!(at("..="), Some(4));
        assert_eq!(at("is(3)"), Some(3));
        assert_eq!(at("+="), Some(5));
        assert_eq!(at("pub fn span"), None);

        // Dropped mutants are gone; the others keep their ids.
        let fewer = loose(&[1, 5]);
        let ids: Vec<u32> = fewer.mutants.iter().map(|m| m.id).collect();
        assert_eq!(ids, [2, 3, 4, 6, 7, 8, 9]);
        let text = &fewer.files[Path::new("src/lib.rs")];
        assert!(!text.contains(".min()") && !text.contains("+="), "{text}");
        assert!(text.contains("is(9)"), "{text}");
    }

    #[test]
    fn the_seed_picks_at_most_per_fn() {
        let a = plan(3, &[("crate::clamp", 2)]);
        assert_eq!(a.mutants.len(), 3);
        assert_eq!(a, plan(3, &[("crate::clamp", 2)]));
        // A target that is not there, or is a const fn, has no mutants.
        assert!(
            plan(3, &[("crate::fixed", 6), ("crate::gone", 2)])
                .mutants
                .is_empty()
        );
    }
}
