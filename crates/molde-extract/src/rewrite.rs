//! Applying a [`Plan`] to one source file, and stripping docs by blindness level (SPEC §5.1.3–4,
//! §7).
//!
//! Files are parsed, changed as syntax trees and printed again with `prettyplease`. Plain comments
//! are not part of a `syn` tree, so printing drops them at every level. Doc comments are
//! `#[doc = "..."]` attributes: L0 drops them all, L1 and L2 keep those on public items: items
//! declared `pub` (whatever their module, since a re-export can make them public API), the fields
//! and variants of public types, the items of public traits and of trait impls, and the inner docs
//! of public modules. Test code never counts as public. A `doc`
//! attribute that is not a string literal (`#[doc = include_str!("../README.md")]`) is dropped at
//! every level, since the file it reads may not be in the blank crate. Kept docs lose their
//! doctests, which reach the agent as ordinary tests instead (see [`crate::doctest`]).
//!
//! Hidden tests (SPEC §5.1.5) are removed here too.

use std::collections::BTreeSet;
use std::path::Path;

use molde_core::config::Blindness;
use syn::visit_mut::{self, VisitMut};
use syn::{
    Attribute, Block, Expr, ExprLit, Field, File, ImplItem, Item, Lit, Meta, TraitItem, UseTree,
    Variant,
};

use crate::attrs::item_is_test_only;
use crate::blank::{FnAction, FnKey, Plan, fn_key};
use crate::doctest::{cfg_attr_doc, is_cfg_attr_doc, strip_doctests};
use crate::index::is_pub;
use crate::split::item_key;

/// How a file relates to the crate.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FileRole {
    /// The library root: crate-level lint attributes are removed from it.
    pub lib_root: bool,
    /// The file's module is declared `pub` (the crate root counts as public). Decides its inner
    /// docs (`//!`).
    pub public: bool,
    /// The whole file is test code: a `#[cfg(test)]` module or an integration test.
    pub test: bool,
}

/// Applies `plan` (if any) to `file`, removes the tests in `removed` and strips its docs for
/// `level`.
pub(crate) fn rewrite_file(
    file: &mut File,
    path: &Path,
    role: FileRole,
    plan: Option<&Plan>,
    removed: &BTreeSet<FnKey>,
    level: Blindness,
) {
    if role.lib_root {
        file.attrs.retain(|attr| !is_lint_attr(attr));
    }
    let keep_docs = docs_visible(level, role.public && !role.test);
    strip_docs(&mut file.attrs, keep_docs);
    let mut rewriter = Rewriter {
        path,
        plan,
        removed,
        level,
        stack: vec![Ctx {
            public: !role.test,
            test: role.test,
            fields_inherit: false,
            trait_impl: false,
        }],
    };
    rewriter.retain_items(&mut file.items);
    for item in &mut file.items {
        rewriter.visit_item_mut(item);
    }
}

fn docs_visible(level: Blindness, public: bool) -> bool {
    public && level != Blindness::L0
}

/// Removes `doc` attributes, or if `keep` is set, only the non-literal ones and the doctests.
/// Docs behind `cfg_attr` count as docs.
fn strip_docs(attrs: &mut Vec<Attribute>, keep: bool) {
    if keep {
        strip_doctests(attrs);
    }
    attrs.retain(|attr| match &attr.meta {
        _ if is_cfg_attr_doc(attr) => keep && cfg_attr_doc(attr).is_some(),
        Meta::NameValue(nv) if nv.path.is_ident("doc") => {
            keep && matches!(
                &nv.value,
                Expr::Lit(ExprLit {
                    lit: Lit::Str(_),
                    ..
                })
            )
        }
        _ => true,
    });
}

/// `#![deny(...)]`, `#![forbid(...)]`, `#![warn(...)]`, also behind `cfg_attr`. Blank bodies leave
/// unused arguments and imports, and stripped docs would trip `missing_docs`.
fn is_lint_attr(attr: &Attribute) -> bool {
    let lint = |path: &syn::Path| ["deny", "forbid", "warn"].iter().any(|l| path.is_ident(l));
    match &attr.meta {
        Meta::List(list) if list.path.is_ident("cfg_attr") => list
            .tokens
            .clone()
            .into_iter()
            .any(|t| matches!(t, proc_macro2::TokenTree::Ident(i) if i == "deny" || i == "forbid" || i == "warn")),
        meta => matches!(attr.style, syn::AttrStyle::Inner(_)) && lint(meta.path()),
    }
}

#[derive(Debug, Clone, Copy)]
struct Ctx {
    /// Docs here are on the public API.
    public: bool,
    test: bool,
    /// Fields are public without `pub` (enum variants).
    fields_inherit: bool,
    /// Inside `impl Trait for Type`: items have no visibility of their own.
    trait_impl: bool,
}

struct Rewriter<'a> {
    path: &'a Path,
    plan: Option<&'a Plan>,
    removed: &'a BTreeSet<FnKey>,
    level: Blindness,
    stack: Vec<Ctx>,
}

impl Rewriter<'_> {
    fn top(&self) -> Ctx {
        self.stack.last().copied().unwrap_or(Ctx {
            public: false,
            test: false,
            fields_inherit: false,
            trait_impl: false,
        })
    }

    fn action(&self, sig: &syn::Signature) -> Option<FnAction> {
        if self.top().test {
            return None;
        }
        self.plan?.action(&fn_key(self.path, sig))
    }

    fn blanked(&self, sig: &syn::Signature) -> bool {
        matches!(self.action(sig), Some(FnAction::Blanked(_)))
    }

    fn deleted(&self, sig: &syn::Signature) -> bool {
        self.action(sig) == Some(FnAction::Deleted)
    }

    /// Drops deleted functions, imports of them, and removed tests.
    fn retain_items(&self, items: &mut Vec<Item>) {
        items.retain(|item| {
            item_key(self.path, item).is_none_or(|key| !self.removed.contains(&key))
        });
        if let Some(plan) = self.plan {
            for item in items.iter_mut() {
                if let Item::Use(u) = item
                    && prune_use(&mut u.tree, None, plan)
                {
                    // Marked for removal below.
                    u.tree = UseTree::Group(syn::UseGroup {
                        brace_token: Default::default(),
                        items: Default::default(),
                    });
                }
            }
        }
        items.retain(|item| match item {
            Item::Fn(f) => !self.deleted(&f.sig),
            Item::Use(u) => !matches!(&u.tree, UseTree::Group(g) if g.items.is_empty()),
            _ => true,
        });
    }

    fn with<F: FnOnce(&mut Self)>(&mut self, ctx: Ctx, f: F) {
        self.stack.push(ctx);
        f(self);
        self.stack.pop();
    }
}

/// Removes, from a `use` tree, the names of deleted helpers imported through the crate's own
/// paths. Returns whether the whole tree should go.
fn prune_use(tree: &mut UseTree, first: Option<&str>, plan: &Plan) -> bool {
    let local = |first: &str| {
        matches!(first, "crate" | "self" | "super") || plan.module_names.contains(first)
    };
    match tree {
        UseTree::Path(p) => {
            let segment = p.ident.to_string();
            let first = first.unwrap_or(&segment).to_owned();
            prune_use(&mut p.tree, Some(&first), plan)
        }
        UseTree::Name(n) => {
            first.is_some_and(local) && plan.deleted_names.contains(&n.ident.to_string())
        }
        UseTree::Rename(r) => {
            first.is_some_and(local) && plan.deleted_names.contains(&r.ident.to_string())
        }
        UseTree::Glob(_) => false,
        UseTree::Group(g) => {
            let items = std::mem::take(&mut g.items);
            for mut item in items {
                if !prune_use(&mut item, first, plan) {
                    g.items.push(item);
                }
            }
            g.items.is_empty()
        }
    }
}

fn todo_block() -> Block {
    syn::parse_quote!({ todo!() })
}

fn item_attrs_and_public(item: &mut Item) -> Option<(&mut Vec<Attribute>, bool)> {
    Some(match item {
        Item::Const(i) => (&mut i.attrs, is_pub(&i.vis)),
        Item::Enum(i) => (&mut i.attrs, is_pub(&i.vis)),
        Item::ExternCrate(i) => (&mut i.attrs, is_pub(&i.vis)),
        Item::Fn(i) => (&mut i.attrs, is_pub(&i.vis)),
        Item::ForeignMod(i) => (&mut i.attrs, true),
        Item::Impl(i) => (&mut i.attrs, true),
        Item::Macro(i) => {
            let exported = i.attrs.iter().any(|a| a.path().is_ident("macro_export"));
            (&mut i.attrs, exported)
        }
        Item::Mod(i) => (&mut i.attrs, is_pub(&i.vis)),
        Item::Static(i) => (&mut i.attrs, is_pub(&i.vis)),
        Item::Struct(i) => (&mut i.attrs, is_pub(&i.vis)),
        Item::Trait(i) => (&mut i.attrs, is_pub(&i.vis)),
        Item::TraitAlias(i) => (&mut i.attrs, is_pub(&i.vis)),
        Item::Type(i) => (&mut i.attrs, is_pub(&i.vis)),
        Item::Union(i) => (&mut i.attrs, is_pub(&i.vis)),
        Item::Use(i) => (&mut i.attrs, is_pub(&i.vis)),
        _ => return None,
    })
}

impl VisitMut for Rewriter<'_> {
    fn visit_item_mut(&mut self, item: &mut Item) {
        let outer = self.top();
        let test = outer.test || item_is_test_only(item);
        let mut public = false;
        if let Some((attrs, own_public)) = item_attrs_and_public(item) {
            public = outer.public && !test && own_public;
            strip_docs(attrs, docs_visible(self.level, public));
        }
        // A module's visibility decides its own docs, not its items'.
        let inner_public = match item {
            Item::Mod(_) => outer.public && !test,
            _ => public,
        };
        let ctx = Ctx {
            public: inner_public,
            test,
            fields_inherit: matches!(item, Item::Enum(_)),
            trait_impl: matches!(item, Item::Impl(i) if i.trait_.is_some()),
        };
        self.with(ctx, |this| {
            match item {
                Item::Fn(f) if this.blanked(&f.sig) => *f.block = todo_block(),
                Item::Mod(m) => {
                    if let Some((_, items)) = &mut m.content {
                        this.retain_items(items);
                    }
                }
                Item::Impl(imp) => imp.items.retain(|ii| match ii {
                    ImplItem::Fn(f) => !this.deleted(&f.sig),
                    _ => true,
                }),
                _ => {}
            }
            visit_mut::visit_item_mut(this, item);
        });
    }

    fn visit_impl_item_mut(&mut self, impl_item: &mut ImplItem) {
        let outer = self.top();
        let (attrs, public) = match impl_item {
            ImplItem::Const(i) => (&mut i.attrs, outer.trait_impl || is_pub(&i.vis)),
            ImplItem::Fn(i) => (&mut i.attrs, outer.trait_impl || is_pub(&i.vis)),
            ImplItem::Type(i) => (&mut i.attrs, outer.trait_impl || is_pub(&i.vis)),
            ImplItem::Macro(i) => (&mut i.attrs, false),
            _ => {
                visit_mut::visit_impl_item_mut(self, impl_item);
                return;
            }
        };
        let public = outer.public && public;
        strip_docs(attrs, docs_visible(self.level, public));
        if let ImplItem::Fn(f) = impl_item
            && self.blanked(&f.sig)
        {
            f.block = todo_block();
        }
        self.with(Ctx { public, ..outer }, |this| {
            visit_mut::visit_impl_item_mut(this, impl_item);
        });
    }

    fn visit_trait_item_mut(&mut self, trait_item: &mut TraitItem) {
        let outer = self.top();
        let attrs = match trait_item {
            TraitItem::Const(i) => &mut i.attrs,
            TraitItem::Fn(i) => &mut i.attrs,
            TraitItem::Type(i) => &mut i.attrs,
            TraitItem::Macro(i) => &mut i.attrs,
            _ => {
                visit_mut::visit_trait_item_mut(self, trait_item);
                return;
            }
        };
        strip_docs(attrs, docs_visible(self.level, outer.public));
        if let TraitItem::Fn(f) = trait_item
            && f.default.is_some()
            && self.blanked(&f.sig)
        {
            f.default = Some(todo_block());
        }
        visit_mut::visit_trait_item_mut(self, trait_item);
    }

    fn visit_variant_mut(&mut self, variant: &mut Variant) {
        let outer = self.top();
        strip_docs(&mut variant.attrs, docs_visible(self.level, outer.public));
        visit_mut::visit_variant_mut(self, variant);
    }

    fn visit_field_mut(&mut self, field: &mut Field) {
        let outer = self.top();
        let public = outer.public && (outer.fields_inherit || is_pub(&field.vis));
        strip_docs(&mut field.attrs, docs_visible(self.level, public));
        visit_mut::visit_field_mut(self, field);
    }

    fn visit_foreign_item_mut(&mut self, foreign: &mut syn::ForeignItem) {
        let outer = self.top();
        let (attrs, public) = match foreign {
            syn::ForeignItem::Fn(i) => (&mut i.attrs, is_pub(&i.vis)),
            syn::ForeignItem::Static(i) => (&mut i.attrs, is_pub(&i.vis)),
            syn::ForeignItem::Type(i) => (&mut i.attrs, is_pub(&i.vis)),
            syn::ForeignItem::Macro(i) => (&mut i.attrs, false),
            _ => {
                visit_mut::visit_foreign_item_mut(self, foreign);
                return;
            }
        };
        strip_docs(attrs, docs_visible(self.level, outer.public && public));
        visit_mut::visit_foreign_item_mut(self, foreign);
    }

    /// Items inside function bodies are never public API.
    fn visit_block_mut(&mut self, block: &mut Block) {
        let outer = self.top();
        self.with(
            Ctx {
                public: false,
                ..outer
            },
            |this| {
                visit_mut::visit_block_mut(this, block);
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blank::plan;
    use crate::glob::FnFilter;
    use crate::select::select;
    use crate::source::CrateSource;

    const LIB: &str = r#"//! Crate docs.
#![deny(missing_docs, warnings)]
#![forbid(unsafe_code)]
#![cfg_attr(docsrs, deny(rustdoc::all))]
#![doc = include_str!("../README.md")]
#![cfg_attr(feature = "std", doc = "Std docs.")]
#![cfg_attr(docsrs, doc(cfg(feature = "std")))]

// A plain comment.
use crate::helpers::{fold, other};
use self::helpers::fold as folded;
use std::fmt;

/// Public docs.
pub fn slug(s: &str) -> String {
    // inside
    fold(s)
}

/// Private docs.
fn private_doc() {}

/// A public struct.
pub struct Point {
    /// Public field.
    pub x: i32,
    /// Private field.
    y: i32,
}

/// An enum.
pub enum Shape {
    /// A variant.
    Circle {
        /// Its field.
        r: f64,
    },
}

/// Error.
pub struct E;

impl fmt::Display for E {
    /// Trait impl docs.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("e")
    }
}

mod helpers {
    //! Private module docs.
    pub(crate) fn fold(s: &str) -> String { s.to_lowercase() }
    pub(crate) fn other() {}
    /// Re-exported docs.
    pub struct Shown;
}

pub use helpers::Shown;

#[cfg(test)]
mod tests {
    /// Test docs.
    #[test]
    fn t() { assert_eq!(super::slug("A"), "a"); }
}
"#;

    fn rewritten(level: Blindness) -> String {
        let source = CrateSource::from_files([("src/lib.rs", LIB)]).unwrap();
        let targets = select(&source, &FnFilter::all());
        let plan = plan(&source, &targets, &[]);
        let mut file = syn::parse_file(LIB).unwrap();
        let role = FileRole {
            lib_root: true,
            public: true,
            test: false,
        };
        rewrite_file(
            &mut file,
            Path::new("src/lib.rs"),
            role,
            Some(&plan),
            &BTreeSet::new(),
            level,
        );
        prettyplease::unparse(&file)
    }

    #[test]
    fn blanks_bodies_and_drops_comments() {
        let out = rewritten(Blindness::L0);
        assert!(
            out.contains("pub fn slug(s: &str) -> String {\n    todo!()\n}"),
            "{out}"
        );
        assert!(
            out.contains(
                "fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {\n        todo!()"
            ),
            "{out}"
        );
        assert!(!out.contains("comment") && !out.contains("inside"), "{out}");
        // Test code is untouched.
        assert!(
            out.contains(r#"assert_eq!(super::slug("A"), "a");"#),
            "{out}"
        );
    }

    #[test]
    fn deletes_helpers_and_their_imports() {
        let out = rewritten(Blindness::L0);
        assert!(!out.contains("fold"), "{out}");
        // `other` was never used, so it is gone too, and the `use` lines with it.
        assert!(!out.contains("other"), "{out}");
        assert!(out.contains("use std::fmt;"), "{out}");
        assert!(
            out.contains("mod helpers {\n    pub struct Shown;\n}"),
            "{out}"
        );
    }

    #[test]
    fn removes_crate_lint_attributes() {
        let out = rewritten(Blindness::L0);
        assert!(!out.contains("deny") && !out.contains("forbid"), "{out}");
    }

    #[test]
    fn l0_has_no_docs() {
        let out = rewritten(Blindness::L0);
        assert!(
            !out.contains("///") && !out.contains("//!") && !out.contains("doc"),
            "{out}"
        );
    }

    #[test]
    fn l1_keeps_docs_on_public_items_only() {
        let out = rewritten(Blindness::L1);
        assert!(!out.contains("docsrs"), "{out}");
        for kept in [
            "cfg_attr(feature = \"std\", doc = \"Std docs.\")",
            "//! Crate docs.",
            "/// Public docs.",
            "/// A public struct.",
            "/// Public field.",
            "/// An enum.",
            "/// A variant.",
            "/// Its field.",
            "/// Trait impl docs.",
            "/// Re-exported docs.",
        ] {
            assert!(out.contains(kept), "{kept}: {out}");
        }
        for dropped in [
            "Private docs",
            "Private field",
            "Test docs",
            "include_str",
            "Private module docs",
        ] {
            assert!(!out.contains(dropped), "{dropped}: {out}");
        }
    }

    #[test]
    fn prune_keeps_other_crates_imports() {
        let source =
            CrateSource::from_files([("src/lib.rs", "pub fn t() {} fn fold() {}")]).unwrap();
        let plan = plan(&source, &select(&source, &FnFilter::all()), &[]);
        let mut tree: UseTree = syn::parse_str("itertools::fold").unwrap();
        assert!(!prune_use(&mut tree, None, &plan));
        let mut tree: UseTree = syn::parse_str("crate::fold").unwrap();
        assert!(prune_use(&mut tree, None, &plan));
        let mut tree: UseTree = syn::parse_str("super::{fold, Kept}").unwrap();
        assert!(!prune_use(&mut tree, None, &plan));
        let printed = crate::eligibility::tokens_to_string(&tree);
        assert!(
            printed.contains("Kept") && !printed.contains("fold"),
            "{printed}"
        );
    }

    #[test]
    fn deleted_associated_helpers_disappear() {
        let lib = "pub struct P; impl P { pub fn new() -> P { P::make() } fn make() -> P { P } }";
        let source = CrateSource::from_files([("src/lib.rs", lib)]).unwrap();
        let plan = plan(&source, &select(&source, &FnFilter::all()), &[]);
        let mut file = syn::parse_file(lib).unwrap();
        let role = FileRole {
            lib_root: true,
            public: true,
            test: false,
        };
        rewrite_file(
            &mut file,
            Path::new("src/lib.rs"),
            role,
            Some(&plan),
            &BTreeSet::new(),
            Blindness::L0,
        );
        let out = prettyplease::unparse(&file);
        assert!(!out.contains("make"), "{out}");
        assert!(
            out.contains("pub fn new() -> P {\n        todo!()"),
            "{out}"
        );
    }

    #[test]
    fn test_files_lose_comments_and_docs() {
        let text = "//! Integration tests.\n// why\n/// doc\n#[test]\nfn t() { assert!(true); } // trailing\n";
        let mut file = syn::parse_file(text).unwrap();
        let role = FileRole {
            lib_root: false,
            public: false,
            test: true,
        };
        rewrite_file(
            &mut file,
            Path::new("tests/t.rs"),
            role,
            None,
            &BTreeSet::new(),
            Blindness::L2,
        );
        assert_eq!(
            prettyplease::unparse(&file),
            "#[test]\nfn t() {\n    assert!(true);\n}\n"
        );
    }
}
