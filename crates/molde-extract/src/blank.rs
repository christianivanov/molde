//! Deciding what happens to each function of the crate (SPEC §5.1.3).
//!
//! - Target functions, trait impl methods and trait default methods get `todo!()` bodies.
//! - Private helpers (any function that is not `pub`) are deleted when only blanked code used
//!   them, so the agent must reinvent the internal structure. A helper that tests use keeps its
//!   signature with a `todo!()` body, because unit tests may call it directly (OPEN_QUESTIONS Q10).
//!   A helper that code we keep uses is kept as it is.
//! - Everything else is kept: `pub` functions the globs exclude, methods that take `self` (not
//!   targets in v0.1), types, consts, statics, macros and tests.
//!
//! "Uses" is decided by name: a helper counts as used if its name appears anywhere in the code
//! that is kept, macro bodies and attribute strings (`#[serde(default = "name")]`) included. This
//! keeps a helper too often rather than too rarely, so the blank crate still compiles.
//!
//! Two kinds of function keep their body, because `todo!()` would not compile there:
//! - a function whose return type contains `impl Trait`: `todo!()` has type `!`, which does not
//!   implement most traits (`impl Iterator` would not compile);
//! - a `const fn` that compile-time code uses (consts, statics, enum discriminants, array lengths),
//!   since evaluating `todo!()` at compile time is an error.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use proc_macro2::{TokenStream, TokenTree};
use quote::ToTokens;
use syn::visit::{self, Visit};
use syn::{ImplItem, Item, ReturnType, Signature, TraitItem};

use crate::attrs::{is_test_only, item_is_test_only};
use crate::eligibility::tokens_to_string;
use crate::index::is_pub;
use crate::select::{Target, type_name};
use crate::source::CrateSource;

/// Identifies a function by where its name is: file, line, column (from 1).
pub(crate) type FnKey = (PathBuf, usize, usize);

pub(crate) fn fn_key(file: &std::path::Path, sig: &Signature) -> FnKey {
    let start = sig.ident.span().start();
    (file.to_path_buf(), start.line, start.column + 1)
}

/// What blanking did to a function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FnChange {
    /// Where it is declared, such as `crate::stats::sorted_copy` or
    /// `crate::error::<ParseError as fmt::Display>::fmt`.
    pub path: String,
    pub file: PathBuf,
    pub line: usize,
    pub action: FnAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FnAction {
    /// The body became `todo!()`.
    Blanked(BlankReason),
    /// Removed: a private helper only blanked code used.
    Deleted,
    /// The body was kept because its return type contains `impl Trait`, so `todo!()` might not
    /// compile.
    KeptImplTrait,
    /// The body was kept because it is a `const fn` that compile-time code calls.
    KeptConstEval,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlankReason {
    Target,
    TraitImpl,
    TraitDefault,
    /// A private helper that tests use, kept as a signature (OPEN_QUESTIONS Q10).
    UsedByTests,
}

/// The decisions for a whole crate.
pub(crate) struct Plan {
    pub actions: BTreeMap<FnKey, FnAction>,
    pub changes: Vec<FnChange>,
    /// Names of deleted helpers that no surviving function shares, so imports of them can go.
    pub deleted_names: BTreeSet<String>,
    /// For each target that uses code whose body the blank crate keeps, the paths of that code
    /// ([`leaked_helpers`]).
    pub leaked: BTreeMap<FnKey, Vec<String>>,
    /// Names of the crate's modules, to tell the crate's own paths from other crates'.
    pub module_names: BTreeSet<String>,
}

impl Plan {
    pub fn action(&self, key: &FnKey) -> Option<FnAction> {
        self.actions.get(key).copied()
    }
}

/// What a function is, before helpers are resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Blank(BlankReason),
    KeptImplTrait,
    KeptConstEval,
    /// `pub`, not a target: kept as it is.
    Kept,
    /// Not `pub`: deleted, blanked or kept depending on who uses it.
    Helper,
}

struct FnInfo {
    key: FnKey,
    path: String,
    name: String,
    /// The type of its inherent impl, if it is in one.
    owner: Option<String>,
    role: Role,
    /// Whether it is a private helper, whatever its role ended up being.
    helper: bool,
    /// The whole item, for helpers that end up kept.
    tokens: TokenStream,
    returns_impl_trait: bool,
    is_const: bool,
    /// Names used where its body runs code at compile time (a `const` item inside it, say).
    const_uses: BTreeSet<String>,
}

/// Plans what happens to each function of `source`. `tests` is the test code outside the library
/// (integration tests, converted doctests): it can use helpers' names and evaluate `const fn`s.
pub(crate) fn plan(source: &CrateSource, targets: &[Target], tests: &[&syn::File]) -> Plan {
    let target_keys: BTreeMap<FnKey, String> = targets
        .iter()
        .map(|t| ((t.file.clone(), t.line, t.column), t.path.clone()))
        .collect();
    let mut collector = Collector {
        target_keys: &target_keys,
        functions: Vec::new(),
        kept_names: BTreeSet::new(),
        const_names: BTreeSet::new(),
        test_names: BTreeSet::new(),
    };
    for module in source.modules() {
        let base = module.path_string();
        for item in &module.items {
            collector.item(&base, &module.file, item, module.cfg_test);
        }
    }
    for file in tests {
        for item in &file.items {
            collector.item("", std::path::Path::new(""), item, true);
        }
    }
    let Collector {
        mut functions,
        mut kept_names,
        mut const_names,
        test_names,
        ..
    } = collector;

    // A helper used by kept code is kept, and then what it uses is kept too. A `const fn` that
    // compile-time code uses keeps its body, and then what that body uses is kept too.
    let mut kept_helpers = BTreeSet::new();
    loop {
        let mut changed = false;
        for (i, f) in functions.iter_mut().enumerate() {
            let used_by_tests_but_unblankable =
                f.returns_impl_trait && test_names.contains(&f.name);
            if f.role == Role::Helper
                && !kept_helpers.contains(&i)
                && (kept_names.contains(&f.name) || used_by_tests_but_unblankable)
            {
                kept_helpers.insert(i);
                idents(f.tokens.clone(), &mut kept_names);
                const_names.extend(f.const_uses.iter().cloned());
                if f.is_const && const_names.contains(&f.name) {
                    idents(f.tokens.clone(), &mut const_names);
                }
                changed = true;
            }
            let evaluated = f.is_const
                && const_names.contains(&f.name)
                && matches!(f.role, Role::Blank(_) | Role::Helper)
                && !kept_helpers.contains(&i);
            if evaluated {
                f.role = Role::KeptConstEval;
                idents(f.tokens.clone(), &mut kept_names);
                idents(f.tokens.clone(), &mut const_names);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    for (i, f) in functions.iter_mut().enumerate() {
        if f.role == Role::Helper && kept_helpers.contains(&i) {
            f.role = if f.returns_impl_trait && !kept_names.contains(&f.name) {
                Role::KeptImplTrait
            } else {
                Role::Kept
            };
        }
    }

    let leaked = leaked_helpers(&functions, &target_keys);
    let mut actions = BTreeMap::new();
    let mut changes = Vec::new();
    let mut deleted = BTreeSet::new();
    let mut surviving = BTreeSet::new();
    for f in functions {
        let action = match f.role {
            Role::Blank(reason) => FnAction::Blanked(reason),
            Role::KeptImplTrait => FnAction::KeptImplTrait,
            Role::KeptConstEval => FnAction::KeptConstEval,
            Role::Kept => {
                surviving.insert(f.name);
                continue;
            }
            Role::Helper if test_names.contains(&f.name) => {
                FnAction::Blanked(BlankReason::UsedByTests)
            }
            Role::Helper => FnAction::Deleted,
        };
        if action == FnAction::Deleted {
            deleted.insert(f.name.clone());
        } else {
            surviving.insert(f.name.clone());
        }
        actions.insert(f.key.clone(), action);
        changes.push(FnChange {
            path: f.path,
            file: f.key.0,
            line: f.key.1,
            action,
        });
    }
    Plan {
        actions,
        changes,
        deleted_names: deleted.difference(&surviving).cloned().collect(),
        leaked,
        module_names: source
            .modules()
            .iter()
            .filter_map(|m| m.path.last().cloned())
            .collect(),
    }
}

/// For each target, the functions of the crate that its original body uses, directly or through
/// private helpers, and whose bodies the blank crate keeps: the agent can read that part of the
/// answer (OPEN_QUESTIONS Q16).
///
/// By name, like the rest of this module. A function in an impl counts only if its type is
/// named too, or if the caller is in an impl of the same type: many types have a `new`.
fn leaked_helpers(
    functions: &[FnInfo],
    targets: &BTreeMap<FnKey, String>,
) -> BTreeMap<FnKey, Vec<String>> {
    let kept = |f: &FnInfo| {
        matches!(
            f.role,
            Role::Kept | Role::KeptImplTrait | Role::KeptConstEval
        )
    };
    let mut leaked = BTreeMap::new();
    for (start, target) in functions.iter().enumerate() {
        if !targets.contains_key(&target.key) || kept(target) {
            continue;
        }
        let mut seen = BTreeSet::from([start]);
        let mut pending = vec![start];
        let mut found = BTreeSet::new();
        while let Some(caller) = pending.pop().map(|i| &functions[i]) {
            let mut names = BTreeSet::new();
            idents(caller.tokens.clone(), &mut names);
            for (i, f) in functions.iter().enumerate() {
                let in_reach = match &f.owner {
                    None => true,
                    Some(ty) => f.owner == caller.owner || names.contains(ty),
                };
                if !names.contains(&f.name) || !in_reach || !seen.insert(i) {
                    continue;
                }
                if kept(f) {
                    found.insert(i);
                } else if f.helper {
                    pending.push(i);
                }
            }
        }
        if !found.is_empty() {
            let paths = found.iter().map(|&i| functions[i].path.clone()).collect();
            leaked.insert(target.key.clone(), paths);
        }
    }
    leaked
}

struct Collector<'t> {
    /// Target functions, with their paths.
    target_keys: &'t BTreeMap<FnKey, String>,
    functions: Vec<FnInfo>,
    /// Names that appear in code that survives blanking.
    kept_names: BTreeSet<String>,
    /// Names that appear where code runs at compile time: consts, statics, types (array lengths)
    /// and enums (discriminants). Over-approximated by whole items.
    const_names: BTreeSet<String>,
    /// Names that appear in tests.
    test_names: BTreeSet<String>,
}

impl Collector<'_> {
    fn item(&mut self, base: &str, file: &std::path::Path, item: &Item, in_test: bool) {
        if in_test || item_is_test_only(item) {
            idents(item.to_token_stream(), &mut self.test_names);
            // Tests can evaluate the crate's `const fn`s at compile time too.
            ConstUses(&mut self.const_names).visit_item(item);
            return;
        }
        match item {
            // Inline modules are visited as modules of their own; imports are not uses.
            Item::Mod(_) | Item::Use(_) => {}
            Item::Fn(f) => {
                let role = if self.target_keys.contains_key(&fn_key(file, &f.sig)) {
                    Role::Blank(BlankReason::Target)
                } else if is_pub(&f.vis) {
                    Role::Kept
                } else {
                    Role::Helper
                };
                let path = format!("{base}::{}", f.sig.ident);
                let mut const_uses = BTreeSet::new();
                ConstUses(&mut const_uses).visit_item_fn(f);
                self.function(
                    file,
                    &f.sig,
                    path,
                    None,
                    role,
                    item.to_token_stream(),
                    &f.attrs,
                    const_uses,
                );
            }
            Item::Impl(imp) => {
                // The header: generics, trait and self type.
                idents(imp.generics.to_token_stream(), &mut self.kept_names);
                idents(imp.self_ty.to_token_stream(), &mut self.kept_names);
                let owner = match &imp.trait_ {
                    Some((trait_path, _)) => {
                        idents(trait_path.to_token_stream(), &mut self.kept_names);
                        let self_ty = tokens_to_string(&imp.self_ty);
                        format!("{base}::<{self_ty} as {}>", tokens_to_string(trait_path))
                    }
                    None => {
                        let name = type_name(&imp.self_ty)
                            .unwrap_or_else(|| tokens_to_string(&imp.self_ty));
                        format!("{base}::{name}")
                    }
                };
                for impl_item in &imp.items {
                    let ImplItem::Fn(f) = impl_item else {
                        self.kept_and_const(impl_item.to_token_stream());
                        continue;
                    };
                    if is_test_only(&f.attrs) {
                        idents(impl_item.to_token_stream(), &mut self.test_names);
                        continue;
                    }
                    let role = if imp.trait_.is_some() {
                        Role::Blank(BlankReason::TraitImpl)
                    } else if self.target_keys.contains_key(&fn_key(file, &f.sig)) {
                        Role::Blank(BlankReason::Target)
                    } else if is_pub(&f.vis) {
                        Role::Kept
                    } else {
                        Role::Helper
                    };
                    let path = format!("{owner}::{}", f.sig.ident);
                    let mut const_uses = BTreeSet::new();
                    ConstUses(&mut const_uses).visit_impl_item_fn(f);
                    self.function(
                        file,
                        &f.sig,
                        path,
                        imp.trait_
                            .is_none()
                            .then(|| type_name(&imp.self_ty))
                            .flatten(),
                        role,
                        impl_item.to_token_stream(),
                        &f.attrs,
                        const_uses,
                    );
                }
            }
            Item::Trait(t) => {
                idents(t.generics.to_token_stream(), &mut self.kept_names);
                idents(t.supertraits.to_token_stream(), &mut self.kept_names);
                for trait_item in &t.items {
                    match trait_item {
                        TraitItem::Fn(f) if f.default.is_some() => {
                            let path = format!("{base}::{}::{}", t.ident, f.sig.ident);
                            let mut const_uses = BTreeSet::new();
                            ConstUses(&mut const_uses).visit_trait_item_fn(f);
                            self.function(
                                file,
                                &f.sig,
                                path,
                                None,
                                Role::Blank(BlankReason::TraitDefault),
                                trait_item.to_token_stream(),
                                &f.attrs,
                                const_uses,
                            );
                        }
                        _ => self.kept_and_const(trait_item.to_token_stream()),
                    }
                }
            }
            _ => self.kept_and_const(item.to_token_stream()),
        }
    }

    /// Code that is kept and may run at compile time.
    fn kept_and_const(&mut self, tokens: TokenStream) {
        idents(tokens.clone(), &mut self.kept_names);
        idents(tokens, &mut self.const_names);
    }

    #[allow(clippy::too_many_arguments)]
    fn function(
        &mut self,
        file: &std::path::Path,
        sig: &Signature,
        path: String,
        owner: Option<String>,
        role: Role,
        tokens: TokenStream,
        attrs: &[syn::Attribute],
        const_uses: BTreeSet<String>,
    ) {
        // A target is reported under the path selection gave it.
        let path = self
            .target_keys
            .get(&fn_key(file, sig))
            .cloned()
            .unwrap_or(path);
        let returns_impl_trait = returns_impl_trait(sig);
        let role = match role {
            Role::Blank(_) if returns_impl_trait => Role::KeptImplTrait,
            other => other,
        };
        match role {
            Role::Kept | Role::KeptImplTrait | Role::KeptConstEval => {
                idents(tokens.clone(), &mut self.kept_names);
                self.const_names.extend(const_uses.iter().cloned());
            }
            // The signature and attributes stay; the body goes.
            Role::Blank(_) => {
                idents(sig.to_token_stream(), &mut self.kept_names);
                for attr in attrs {
                    idents(attr.to_token_stream(), &mut self.kept_names);
                }
            }
            Role::Helper => {}
        }
        self.functions.push(FnInfo {
            key: fn_key(file, sig),
            path,
            name: sig.ident.to_string(),
            owner,
            role,
            helper: role == Role::Helper,
            tokens,
            returns_impl_trait,
            is_const: sig.constness.is_some(),
            const_uses,
        });
    }
}

/// Collects the names used where code runs at compile time: `const` and `static` items, `const`
/// blocks, array lengths, enum discriminants and const generic arguments.
struct ConstUses<'s>(&'s mut BTreeSet<String>);

impl<'ast> Visit<'ast> for ConstUses<'_> {
    fn visit_item_const(&mut self, node: &'ast syn::ItemConst) {
        idents(node.to_token_stream(), self.0);
    }

    fn visit_item_static(&mut self, node: &'ast syn::ItemStatic) {
        idents(node.to_token_stream(), self.0);
    }

    fn visit_impl_item_const(&mut self, node: &'ast syn::ImplItemConst) {
        idents(node.to_token_stream(), self.0);
    }

    fn visit_trait_item_const(&mut self, node: &'ast syn::TraitItemConst) {
        idents(node.to_token_stream(), self.0);
    }

    fn visit_expr_const(&mut self, node: &'ast syn::ExprConst) {
        idents(node.to_token_stream(), self.0);
    }

    fn visit_type_array(&mut self, node: &'ast syn::TypeArray) {
        idents(node.len.to_token_stream(), self.0);
        visit::visit_type_array(self, node);
    }

    fn visit_expr_repeat(&mut self, node: &'ast syn::ExprRepeat) {
        idents(node.len.to_token_stream(), self.0);
        visit::visit_expr_repeat(self, node);
    }

    fn visit_variant(&mut self, node: &'ast syn::Variant) {
        if let Some((_, discriminant)) = &node.discriminant {
            idents(discriminant.to_token_stream(), self.0);
        }
        visit::visit_variant(self, node);
    }

    fn visit_generic_argument(&mut self, node: &'ast syn::GenericArgument) {
        if let syn::GenericArgument::Const(expr) = node {
            idents(expr.to_token_stream(), self.0);
        }
        visit::visit_generic_argument(self, node);
    }
}

pub(crate) fn returns_impl_trait(sig: &Signature) -> bool {
    match &sig.output {
        ReturnType::Default => false,
        ReturnType::Type(_, ty) => {
            let mut names = BTreeSet::new();
            idents(ty.to_token_stream(), &mut names);
            names.contains("impl")
        }
    }
}

/// Every identifier in `tokens`, and every identifier-like word inside string literals (which is
/// how attributes such as `#[serde(with = "module")]` name functions).
fn idents(tokens: TokenStream, out: &mut BTreeSet<String>) {
    for tree in tokens {
        match tree {
            TokenTree::Ident(ident) => {
                let name = ident.to_string();
                out.insert(name.strip_prefix("r#").map_or(name.clone(), str::to_owned));
            }
            TokenTree::Group(group) => idents(group.stream(), out),
            TokenTree::Literal(lit) => {
                let text = lit.to_string();
                if text.ends_with('"') {
                    for word in text.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
                        if !word.is_empty() {
                            out.insert(word.to_owned());
                        }
                    }
                }
            }
            TokenTree::Punct(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::glob::FnFilter;
    use crate::select::select;

    /// The action for each changed function, by path.
    fn changes(lib: &str) -> Vec<(String, FnAction)> {
        let source = CrateSource::from_files([("src/lib.rs", lib)]).unwrap();
        let targets = select(&source, &FnFilter::all());
        plan(&source, &targets, &[])
            .changes
            .into_iter()
            .map(|c| (c.path, c.action))
            .collect()
    }

    fn action(lib: &str, path: &str) -> Option<FnAction> {
        changes(lib)
            .into_iter()
            .find(|(p, _)| p == path)
            .map(|(_, a)| a)
    }

    const TARGET: FnAction = FnAction::Blanked(BlankReason::Target);

    #[test]
    fn targets_are_blanked_and_their_helpers_deleted() {
        let lib =
            "pub fn slug(s: &str) -> String { fold(s) } fn fold(s: &str) -> String { inner(s) }
                   fn inner(s: &str) -> String { s.into() }";
        assert_eq!(
            changes(lib),
            [
                ("crate::slug".to_owned(), TARGET),
                ("crate::fold".to_owned(), FnAction::Deleted),
                ("crate::inner".to_owned(), FnAction::Deleted),
            ]
        );
    }

    #[test]
    fn helpers_of_kept_code_are_kept() {
        let lib = "
            pub struct Stack(Vec<u8>);
            impl Stack {
                pub fn push(&mut self, x: u8) { self.0.push(clamp(x)) }
                pub fn new() -> Self { Stack(Vec::new()) }
            }
            fn clamp(x: u8) -> u8 { limit(x) }
            fn limit(x: u8) -> u8 { x.min(LIMIT) }
            const LIMIT: u8 = default_limit();
            const fn default_limit() -> u8 { 9 }
        ";
        assert_eq!(changes(lib), [("crate::Stack::new".to_owned(), TARGET)]);
    }

    #[test]
    fn helpers_used_by_tests_keep_a_blank_signature() {
        let lib = "
            pub fn parse(s: &str) -> u8 { digit(s) }
            fn digit(s: &str) -> u8 { s.len() as u8 }
            fn unused() {}
            #[cfg(test)]
            mod tests { use super::*; #[test] fn digits() { assert_eq!(digit(\"a\"), 1); } }
        ";
        assert_eq!(
            action(lib, "crate::digit"),
            Some(FnAction::Blanked(BlankReason::UsedByTests))
        );
        assert_eq!(action(lib, "crate::unused"), Some(FnAction::Deleted));
    }

    #[test]
    fn trait_impls_and_defaults_are_blanked() {
        let lib = "
            pub struct E;
            impl std::fmt::Display for E {
                fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write(f) }
            }
            fn write(f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { Ok(()) }
            pub trait Shape { fn area(&self) -> f64; fn double(&self) -> f64 { self.area() * 2.0 } }
        ";
        assert_eq!(
            changes(lib),
            [
                (
                    "crate::<E as std::fmt::Display>::fmt".to_owned(),
                    FnAction::Blanked(BlankReason::TraitImpl)
                ),
                ("crate::write".to_owned(), FnAction::Deleted),
                (
                    "crate::Shape::double".to_owned(),
                    FnAction::Blanked(BlankReason::TraitDefault)
                ),
            ]
        );
    }

    #[test]
    fn impl_trait_returns_keep_their_body_and_helpers() {
        let lib = "
            pub fn evens() -> impl Iterator<Item = u8> { (0..10).filter(is_even) }
            fn is_even(x: &u8) -> bool { x % 2 == 0 }
        ";
        assert_eq!(
            changes(lib),
            [("crate::evens".to_owned(), FnAction::KeptImplTrait)]
        );
    }

    #[test]
    fn const_fns_evaluated_at_compile_time_keep_their_body() {
        let lib = "
            pub const fn table() -> [u8; 4] { fill(1) }
            const fn fill(x: u8) -> [u8; 4] { [x; 4] }
            pub const TABLE: [u8; 4] = table();
            pub const fn unused_at_compile_time(x: u8) -> u8 { x }
            pub fn runtime() -> u8 { unused_at_compile_time(1) }
        ";
        assert_eq!(
            changes(lib),
            [
                ("crate::table".to_owned(), FnAction::KeptConstEval),
                ("crate::unused_at_compile_time".to_owned(), TARGET),
                ("crate::runtime".to_owned(), TARGET),
            ]
        );
    }

    #[test]
    fn compile_time_uses_in_tests_and_kept_bodies_count() {
        let lib = "
            pub const fn make(x: u8) -> u8 { x }
            pub const fn width() -> usize { 4 }
            pub const fn runtime_only(x: u8) -> u8 { x }
            pub struct S;
            impl S { pub fn buffer(&self) -> [u8; width()] { [0; width()] } }
            #[cfg(test)]
            mod tests {
                const M: u8 = super::make(1);
                #[test] fn t() { assert_eq!(super::runtime_only(M), 1); }
            }
        ";
        assert_eq!(action(lib, "crate::make"), Some(FnAction::KeptConstEval));
        assert_eq!(action(lib, "crate::width"), Some(FnAction::KeptConstEval));
        assert_eq!(action(lib, "crate::runtime_only"), Some(TARGET));
    }

    #[test]
    fn compile_time_uses_outside_the_library_count() {
        let lib = "
            pub const fn make(x: u8) -> u8 { x }
            pub const fn runtime_only(x: u8) -> u8 { x }
        ";
        let source = CrateSource::from_files([("src/lib.rs", lib)]).unwrap();
        let targets = select(&source, &FnFilter::all());
        let outside: syn::File = syn::parse_quote! {
            #[test]
            fn doctest() {
                const M: u8 = demo::make(1);
                assert_eq!(demo::runtime_only(M), 1);
            }
        };
        let plan = plan(&source, &targets, &[&outside]);
        let actions: Vec<(&str, FnAction)> = plan
            .changes
            .iter()
            .map(|c| (c.path.as_str(), c.action))
            .collect();
        assert_eq!(
            actions,
            [
                ("crate::make", FnAction::KeptConstEval),
                ("crate::runtime_only", TARGET)
            ]
        );
    }

    #[test]
    fn names_in_macros_and_attribute_strings_count_as_uses() {
        let lib = "
            macro_rules! call { () => { from_macro() } }
            fn from_macro() {}
            #[derive(Default)]
            pub struct Config { #[serde(default = \"default_name\")] pub name: String }
            fn default_name() -> String { String::new() }
            pub fn target() { from_target() }
            fn from_target() {}
        ";
        assert_eq!(
            changes(lib),
            [
                ("crate::target".to_owned(), TARGET),
                ("crate::from_target".to_owned(), FnAction::Deleted),
            ]
        );
    }

    #[test]
    fn excluded_pub_functions_are_kept_with_their_helpers() {
        let source = CrateSource::from_files([(
            "src/lib.rs",
            "pub fn a() { h() } pub fn b() { h() } fn h() {}",
        )])
        .unwrap();
        let filter = FnFilter::new(&["crate::**"], &["crate::b"]).unwrap();
        let targets = select(&source, &filter);
        let plan = plan(&source, &targets, &[]);
        let paths: Vec<&str> = plan.changes.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(paths, ["crate::a"]);
    }

    #[test]
    fn helpers_shared_with_kept_code_are_leaks() {
        let source = CrateSource::from_files([(
            "src/lib.rs",
            "
            pub struct P(u8);
            impl P {
                pub fn run(&self) -> u8 { shared() + self.0 }
                pub fn new() -> P { P(Self::zero()) }
                fn zero() -> u8 { 0 }
                pub fn reset(&mut self) { self.0 = Self::zero(); }
            }
            pub struct Q;
            impl Q { pub fn run(&self) {} }
            pub fn direct() -> u8 { shared() }
            pub fn indirect() -> u8 { through() }
            fn through() -> u8 { shared() }
            fn shared() -> u8 { 1 }
            pub fn wrapper() -> u8 { P::new().run() }
            pub fn calls_a_target() -> u8 { direct() }
            pub fn own() -> u8 { mine() }
            fn mine() -> u8 { 2 }
            ",
        )])
        .unwrap();
        let targets = select(&source, &FnFilter::all());
        let plan = plan(&source, &targets, &[]);
        let leaked: BTreeMap<&str, Vec<&str>> = targets
            .iter()
            .filter_map(|t| {
                let paths = plan.leaked.get(&(t.file.clone(), t.line, t.column))?;
                Some((t.path.as_str(), paths.iter().map(String::as_str).collect()))
            })
            .collect();
        assert_eq!(
            leaked,
            BTreeMap::from([
                ("crate::P::new", vec!["crate::P::zero"]),
                ("crate::direct", vec!["crate::shared"]),
                ("crate::indirect", vec!["crate::shared"]),
                // `Q::run` has the same name, but `wrapper` does not name `Q`.
                ("crate::wrapper", vec!["crate::P::run"]),
            ])
        );
    }

    #[test]
    fn deleted_names_exclude_names_that_survive() {
        let source = CrateSource::from_files([(
            "src/lib.rs",
            "pub fn t() {} fn gone() {} mod a { pub fn shared() {} } mod b { fn shared() {} }",
        )])
        .unwrap();
        let filter = FnFilter::new(&["crate::t"], &[] as &[&str]).unwrap();
        let plan = plan(&source, &select(&source, &filter), &[]);
        assert_eq!(plan.deleted_names, BTreeSet::from(["gone".to_owned()]));
    }
}
