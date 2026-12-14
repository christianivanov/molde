//! Obfuscation (SPEC §5.1.6, §8): new names for the crate, its modules and the identifiers it
//! defines, so that an agent cannot recognize a crate it may have memorized.
//!
//! Renaming goes by name, not by resolution: an identifier the crate defines is renamed wherever
//! its name appears, in the library, the tests and the doctests, macro bodies included. Shadowing
//! and macros then stay consistent without resolving anything. What makes this safe is the set of
//! names that are never renamed, because some of their uses may refer to something the crate does
//! not define:
//!
//! - every name the standard library defines (`std_names.txt`): `x.len()` may call `Vec::len`;
//! - the names of dependencies, and the names after a path that starts outside the crate
//!   (`serde::Serialize`, `T::default`, `<T as Trait>::f`);
//! - the items of `impl Trait for Type` when the trait is not the crate's own;
//! - the words of string literals other than docs: `Debug` output, serde field names and inline
//!   format arguments (`"{x}"`) turn names into text, and renaming them would change behavior;
//! - keywords, macro fragment specifiers and `cfg` names.
//!
//! The crate name is renamed only where it is a path's first segment or follows `extern crate` or
//! `use`.
//! Docs are rewritten word by word with the same map.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use proc_macro2::{Delimiter, Group, Ident, Literal, Spacing, TokenStream, TokenTree};
use quote::ToTokens;
use serde::{Deserialize, Serialize};
use syn::ext::IdentExt;
use syn::visit::{self, Visit};
use syn::visit_mut::{self, VisitMut};

use crate::source::CrateSource;

/// The library's name in an obfuscated blank crate.
pub const NEW_CRATE_NAME: &str = "target_crate";

/// How names and files changed. Kept in the run directory, never in `blank/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenameMap {
    /// The library's name in Rust paths before obfuscation.
    pub crate_name: String,
    /// Its name after: [`NEW_CRATE_NAME`].
    pub new_crate_name: String,
    /// Identifiers renamed wherever they appear, by original name.
    pub idents: BTreeMap<String, String>,
    /// Rust files whose path changed, relative to the crate root. Other files keep their path.
    pub files: BTreeMap<PathBuf, PathBuf>,
}

impl RenameMap {
    /// The new name of an identifier.
    pub fn ident<'a>(&'a self, name: &'a str) -> &'a str {
        self.idents.get(name).map_or(name, String::as_str)
    }

    /// A path such as `crate::parse::Version::new` or `semver::Version`, renamed.
    pub fn path(&self, path: &str) -> String {
        path.split("::")
            .enumerate()
            .map(|(i, segment)| {
                if i == 0 && segment == self.crate_name {
                    self.new_crate_name.as_str()
                } else {
                    self.ident(segment)
                }
            })
            .collect::<Vec<_>>()
            .join("::")
    }

    /// Where a file of the original crate is in the blank crate.
    pub fn file(&self, path: &Path) -> PathBuf {
        self.files
            .get(path)
            .cloned()
            .unwrap_or_else(|| path.to_path_buf())
    }

    /// Doc or README text with every whole word that is a renamed name replaced.
    pub(crate) fn text(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut word = String::new();
        for c in text.chars().chain(std::iter::once('\0')) {
            if c.is_ascii_alphanumeric() || c == '_' {
                word.push(c);
                continue;
            }
            if word == self.crate_name {
                out.push_str(&self.new_crate_name);
            } else {
                out.push_str(self.ident(&word));
            }
            word.clear();
            if c != '\0' {
                out.push(c);
            }
        }
        out
    }
}

/// The names of the standard library, from `scripts/std-names.sh`.
static STD_NAMES: LazyLock<BTreeSet<&'static str>> =
    LazyLock::new(|| include_str!("std_names.txt").lines().collect());

/// Names that are not items but must keep their spelling.
const RESERVED: &[&str] = &[
    // Keywords, strict and reserved.
    "as",
    "async",
    "await",
    "break",
    "const",
    "continue",
    "crate",
    "dyn",
    "else",
    "enum",
    "extern",
    "false",
    "fn",
    "for",
    "gen",
    "if",
    "impl",
    "in",
    "let",
    "loop",
    "match",
    "mod",
    "move",
    "mut",
    "pub",
    "ref",
    "return",
    "self",
    "Self",
    "static",
    "struct",
    "super",
    "trait",
    "true",
    "type",
    "unsafe",
    "use",
    "where",
    "while",
    "abstract",
    "become",
    "box",
    "do",
    "final",
    "macro",
    "override",
    "priv",
    "try",
    "typeof",
    "unsized",
    "virtual",
    "yield",
    "union",
    "macro_rules",
    "raw",
    "safe",
    "_",
    // Macro fragment specifiers.
    "block",
    "expr",
    "expr_2021",
    "ident",
    "item",
    "lifetime",
    "literal",
    "meta",
    "pat",
    "pat_param",
    "path",
    "stmt",
    "tt",
    "ty",
    "vis",
    // `cfg` names and the like.
    "all",
    "any",
    "not",
    "test",
    "unix",
    "windows",
    "feature",
    "target_os",
    "target_arch",
    "target_family",
    "target_env",
    "target_endian",
    "target_pointer_width",
    "target_vendor",
    "target_has_atomic",
    "debug_assertions",
    "doc",
    "doctest",
    "docsrs",
    "miri",
    "panic",
    "proc_macro",
    "main",
    // Crates every crate can name.
    "std",
    "core",
    "alloc",
];

/// The kind of item a name was first defined as, which picks its new name's prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Type,
    Trait,
    Variant,
    Const,
    Macro,
    Function,
    Field,
    Module,
}

impl Kind {
    fn prefix(self) -> &'static str {
        match self {
            Kind::Type => "Type",
            Kind::Trait => "Trait",
            Kind::Variant => "Variant",
            Kind::Const => "CONST_",
            Kind::Macro => "macro_",
            Kind::Function => "fn_",
            Kind::Field => "field_",
            Kind::Module => "mod_",
        }
    }
}

/// Decides the new names. `files` is all the code: the library files, the test files and the
/// converted doctests, in a fixed order, which numbers the new names. `externs` are the names the
/// crate's dependencies are known by.
pub(crate) fn plan_idents(
    crate_name: &str,
    externs: &BTreeSet<String>,
    files: &[&syn::File],
) -> BTreeMap<String, String> {
    let mut defs = Defs::default();
    for file in files {
        defs.visit_file(file);
    }
    let defined: BTreeSet<&str> = defs.order.iter().map(|(n, _)| n.as_str()).collect();
    let trait_names: BTreeSet<&str> = defs
        .order
        .iter()
        .filter(|(_, k)| *k == Kind::Trait)
        .map(|(n, _)| n.as_str())
        .collect();

    let mut keep: BTreeSet<String> = externs.clone();
    keep.extend(RESERVED.iter().map(|s| (*s).to_owned()));
    let mut scan = Scan {
        crate_name,
        defined: &defined,
        externs,
        keep: &mut keep,
        seen: BTreeSet::new(),
    };
    for file in files {
        scan.tokens(file.to_token_stream(), false);
    }
    let seen = std::mem::take(&mut scan.seen);
    for (trait_path, items) in &defs.trait_impls {
        let local = trait_path
            .last()
            .is_some_and(|t| trait_names.contains(t.as_str()))
            && (trait_path.len() == 1
                || ["crate", "self", "super"].contains(&trait_path[0].as_str())
                || defined.contains(trait_path[0].as_str()));
        if !local {
            keep.extend(items.iter().cloned());
        }
    }

    // A name's kind is the first in `Kind` order among its definitions.
    let mut kinds: BTreeMap<&str, Kind> = BTreeMap::new();
    for (name, kind) in &defs.order {
        let entry = kinds.entry(name).or_insert(*kind);
        *entry = (*entry).min(*kind);
    }
    let mut counters: BTreeMap<Kind, usize> = BTreeMap::new();
    let mut idents = BTreeMap::new();
    let mut done = BTreeSet::new();
    for (name, _) in &defs.order {
        if !done.insert(name.as_str())
            || keep.contains(name)
            || STD_NAMES.contains(name.as_str())
            || name == crate_name
        {
            continue;
        }
        let kind = kinds[name.as_str()];
        let counter = counters.entry(kind).or_insert(0);
        let new = loop {
            *counter += 1;
            let candidate = format!("{}{counter}", kind.prefix());
            if !seen.contains(&candidate) && !STD_NAMES.contains(candidate.as_str()) {
                break candidate;
            }
        };
        idents.insert(name.clone(), new);
    }
    idents
}

/// The names the crate defines, in order, and the item names of its trait impls.
#[derive(Default)]
struct Defs {
    order: Vec<(String, Kind)>,
    /// For each `impl Trait for Type`: the trait's path and the names of the items.
    trait_impls: Vec<(Vec<String>, Vec<String>)>,
}

impl Defs {
    fn add(&mut self, ident: &Ident, kind: Kind) {
        self.order.push((ident.unraw().to_string(), kind));
    }

    fn fields(&mut self, fields: &syn::Fields) {
        for field in fields {
            if let Some(ident) = &field.ident {
                self.add(ident, Kind::Field);
            }
        }
    }
}

impl<'ast> Visit<'ast> for Defs {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        match item {
            syn::Item::Fn(i) => self.add(&i.sig.ident, Kind::Function),
            syn::Item::Struct(i) => {
                self.add(&i.ident, Kind::Type);
                self.fields(&i.fields);
            }
            syn::Item::Enum(i) => {
                self.add(&i.ident, Kind::Type);
                for variant in &i.variants {
                    self.add(&variant.ident, Kind::Variant);
                    self.fields(&variant.fields);
                }
            }
            syn::Item::Union(i) => {
                self.add(&i.ident, Kind::Type);
                for field in &i.fields.named {
                    if let Some(ident) = &field.ident {
                        self.add(ident, Kind::Field);
                    }
                }
            }
            syn::Item::Trait(i) => self.add(&i.ident, Kind::Trait),
            syn::Item::TraitAlias(i) => self.add(&i.ident, Kind::Trait),
            syn::Item::Type(i) => self.add(&i.ident, Kind::Type),
            syn::Item::Const(i) => self.add(&i.ident, Kind::Const),
            syn::Item::Static(i) => self.add(&i.ident, Kind::Const),
            syn::Item::Mod(i) => self.add(&i.ident, Kind::Module),
            syn::Item::Macro(i) => {
                if let Some(ident) = &i.ident {
                    self.add(ident, Kind::Macro);
                }
            }
            syn::Item::Impl(i) => {
                if let Some((path, _)) = &i.trait_ {
                    let names = i
                        .items
                        .iter()
                        .filter_map(|item| match item {
                            syn::ImplItem::Fn(f) => Some(f.sig.ident.unraw().to_string()),
                            syn::ImplItem::Const(c) => Some(c.ident.unraw().to_string()),
                            syn::ImplItem::Type(t) => Some(t.ident.unraw().to_string()),
                            _ => None,
                        })
                        .collect();
                    let path = path
                        .segments
                        .iter()
                        .map(|s| s.ident.unraw().to_string())
                        .collect();
                    self.trait_impls.push((path, names));
                }
            }
            _ => {}
        }
        visit::visit_item(self, item);
    }

    fn visit_impl_item(&mut self, item: &'ast syn::ImplItem) {
        match item {
            syn::ImplItem::Fn(f) => self.add(&f.sig.ident, Kind::Function),
            syn::ImplItem::Const(c) => self.add(&c.ident, Kind::Const),
            syn::ImplItem::Type(t) => self.add(&t.ident, Kind::Type),
            _ => {}
        }
        visit::visit_impl_item(self, item);
    }

    fn visit_trait_item(&mut self, item: &'ast syn::TraitItem) {
        match item {
            syn::TraitItem::Fn(f) => self.add(&f.sig.ident, Kind::Function),
            syn::TraitItem::Const(c) => self.add(&c.ident, Kind::Const),
            syn::TraitItem::Type(t) => self.add(&t.ident, Kind::Type),
            _ => {}
        }
        visit::visit_trait_item(self, item);
    }
}

/// Finds the names that must keep their spelling in a token stream, and every name used.
struct Scan<'a> {
    crate_name: &'a str,
    defined: &'a BTreeSet<&'a str>,
    externs: &'a BTreeSet<String>,
    keep: &'a mut BTreeSet<String>,
    seen: BTreeSet<String>,
}

impl Scan<'_> {
    /// Whether a path starting with `name` may lead outside the crate.
    fn external_root(&self, name: &str) -> bool {
        if ["crate", "self", "super", "Self", self.crate_name].contains(&name) {
            return false;
        }
        self.externs.contains(name) || !self.defined.contains(name)
    }

    /// `external` is set for the inside of `{ ... }` after `path::` that leads outside the crate:
    /// what it imports is outside too.
    fn tokens(&mut self, tokens: TokenStream, external: bool) {
        let trees: Vec<TokenTree> = tokens.into_iter().collect();
        // Whether the path being read may lead outside the crate.
        let mut path_external = false;
        for (i, tree) in trees.iter().enumerate() {
            let after_colons = i >= 2 && is_colons(&trees[i - 2], &trees[i - 1]);
            match tree {
                TokenTree::Group(group) => {
                    let inherited =
                        group.delimiter() == Delimiter::Brace && after_colons && path_external;
                    self.tokens(group.stream(), inherited);
                    path_external = false;
                }
                TokenTree::Ident(ident) => {
                    let name = ident.unraw().to_string();
                    let lifetime = i >= 1
                        && matches!(&trees[i - 1], TokenTree::Punct(p) if p.as_char() == '\'');
                    self.seen.insert(name.clone());
                    if lifetime {
                        continue;
                    }
                    if after_colons {
                        let qualified = i >= 3
                            && matches!(&trees[i - 3], TokenTree::Punct(p) if p.as_char() == '>');
                        let leading = i < 3 || !matches!(&trees[i - 3], TokenTree::Ident(_));
                        if leading && !qualified {
                            // `::std::...`: this is the root.
                            path_external = self.external_root(&name);
                        } else if path_external || qualified {
                            path_external = true;
                            self.keep.insert(name);
                        }
                    } else if external {
                        self.keep.insert(name);
                        path_external = true;
                    } else {
                        path_external = self.external_root(&name);
                    }
                }
                TokenTree::Literal(literal) => {
                    let is_doc = i >= 2
                        && matches!(&trees[i - 1], TokenTree::Punct(p) if p.as_char() == '=')
                        && matches!(&trees[i - 2], TokenTree::Ident(d) if d == "doc");
                    if !is_doc && let Some(text) = string_value(literal) {
                        for word in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
                            if !word.is_empty() {
                                self.keep.insert(word.to_owned());
                            }
                        }
                    }
                }
                TokenTree::Punct(p) => {
                    // `,` in `use a::{b, c}` and the second `:` keep the path going; anything else
                    // ends it, except `<`/`>` of generic arguments, handled above as qualified.
                    if p.as_char() != ':' {
                        path_external = path_external && external;
                    }
                }
            }
        }
    }
}

fn is_colons(a: &TokenTree, b: &TokenTree) -> bool {
    matches!(a, TokenTree::Punct(p) if p.as_char() == ':' && p.spacing() == Spacing::Joint)
        && matches!(b, TokenTree::Punct(p) if p.as_char() == ':')
}

/// The value of a string literal token, if it is one.
fn string_value(literal: &Literal) -> Option<String> {
    let text = literal.to_string();
    if !(text.starts_with('"') || text.starts_with("r\"") || text.starts_with("r#")) {
        return None;
    }
    syn::parse_str::<syn::LitStr>(&text).ok().map(|s| s.value())
}

/// Where a file being renamed was and is, for the paths of `include_str!` and friends.
pub(crate) struct FileMove<'a> {
    pub from: &'a Path,
    pub to: &'a Path,
}

/// Renames a file's identifiers and docs. `#[path]` attributes on modules go, since module files
/// move to the standard layout, and so does a crate-level `#![doc(...)]`; `include!`, `include_str!` and `include_bytes!` of a literal path
/// are pointed at the same file from the new place.
pub(crate) fn rename_file(
    file: &mut syn::File,
    map: &RenameMap,
    moved: &FileMove<'_>,
) -> Result<(), syn::Error> {
    DropPathAttrs.visit_file_mut(file);
    let tokens = rename_tokens(file.to_token_stream(), map, moved);
    *file = syn::parse2(tokens)?;
    Ok(())
}

/// Renames the items of a hidden test's source.
pub(crate) fn rename_source(source: &str, map: &RenameMap, moved: &FileMove<'_>) -> String {
    match syn::parse_file(source) {
        Ok(mut file) => match rename_file(&mut file, map, moved) {
            Ok(()) => crate::output::print(file),
            Err(_) => source.to_owned(),
        },
        Err(_) => source.to_owned(),
    }
}

struct DropPathAttrs;

impl VisitMut for DropPathAttrs {
    /// Crate-level `#![doc(...)]` only configures rustdoc, and `html_root_url` names the crate.
    fn visit_file_mut(&mut self, file: &mut syn::File) {
        file.attrs
            .retain(|a| !(a.path().is_ident("doc") && matches!(a.meta, syn::Meta::List(_))));
        visit_mut::visit_file_mut(self, file);
    }

    fn visit_item_mod_mut(&mut self, item: &mut syn::ItemMod) {
        item.attrs.retain(|a| !a.path().is_ident("path"));
        visit_mut::visit_item_mod_mut(self, item);
    }
}

fn rename_tokens(tokens: TokenStream, map: &RenameMap, moved: &FileMove<'_>) -> TokenStream {
    let trees: Vec<TokenTree> = tokens.into_iter().collect();
    let mut out: Vec<TokenTree> = Vec::with_capacity(trees.len());
    for (i, tree) in trees.iter().enumerate() {
        let prev = |n: usize| i.checked_sub(n).map(|j| &trees[j]);
        let renamed = match tree {
            TokenTree::Group(group) => {
                let stream = if is_include(prev(2), prev(1)) {
                    include_path(group.stream(), moved)
                } else {
                    rename_tokens(group.stream(), map, moved)
                };
                let mut new = Group::new(group.delimiter(), stream);
                new.set_span(group.span());
                TokenTree::Group(new)
            }
            TokenTree::Ident(ident) => {
                let name = ident.unraw().to_string();
                let lifetime = matches!(prev(1), Some(TokenTree::Punct(p)) if p.as_char() == '\'');
                let after_colons =
                    matches!((prev(2), prev(1)), (Some(a), Some(b)) if is_colons(a, b));
                let before_colons = matches!(
                    (trees.get(i + 1), trees.get(i + 2)),
                    (Some(a), Some(b)) if is_colons(a, b)
                );
                let after_dot = matches!(prev(1), Some(TokenTree::Punct(p)) if p.as_char() == '.');
                let after_extern_crate = matches!(prev(1), Some(TokenTree::Ident(c)) if c == "crate")
                    && matches!(prev(2), Some(TokenTree::Ident(e)) if e == "extern");
                let after_use = matches!(prev(1), Some(TokenTree::Ident(u)) if u == "use");
                let new = if lifetime {
                    None
                } else if name == map.crate_name
                    && ((before_colons && !after_colons && !after_dot)
                        || after_extern_crate
                        || after_use)
                {
                    Some(map.new_crate_name.as_str())
                } else {
                    map.idents.get(&name).map(String::as_str)
                };
                match new {
                    Some(new) => TokenTree::Ident(Ident::new(new, ident.span())),
                    None => tree.clone(),
                }
            }
            TokenTree::Literal(literal) => {
                let is_doc = matches!(prev(1), Some(TokenTree::Punct(p)) if p.as_char() == '=')
                    && matches!(prev(2), Some(TokenTree::Ident(d)) if d == "doc");
                match string_value(literal).filter(|_| is_doc) {
                    Some(text) => {
                        let mut new = Literal::string(&map.text(&text));
                        new.set_span(literal.span());
                        TokenTree::Literal(new)
                    }
                    None => tree.clone(),
                }
            }
            TokenTree::Punct(_) => tree.clone(),
        };
        out.push(renamed);
    }
    out.into_iter().collect()
}

/// `include!`, `include_str!` or `include_bytes!` right before a group.
fn is_include(name: Option<&TokenTree>, bang: Option<&TokenTree>) -> bool {
    matches!(bang, Some(TokenTree::Punct(p)) if p.as_char() == '!')
        && matches!(name, Some(TokenTree::Ident(i))
            if i == "include" || i == "include_str" || i == "include_bytes")
}

/// The argument of an include macro, pointed at the same file from the file's new place. Only a
/// lone string literal is changed.
fn include_path(stream: TokenStream, moved: &FileMove<'_>) -> TokenStream {
    let trees: Vec<TokenTree> = stream.clone().into_iter().collect();
    let [TokenTree::Literal(literal)] = trees.as_slice() else {
        return stream;
    };
    let Some(relative) = string_value(literal) else {
        return stream;
    };
    let from_dir = moved.from.parent().unwrap_or(Path::new(""));
    let to_dir = moved.to.parent().unwrap_or(Path::new(""));
    if from_dir == to_dir || Path::new(&relative).is_absolute() {
        return stream;
    }
    let target = normalize(&from_dir.join(&relative));
    let new = relative_path(to_dir, &target);
    let mut literal = Literal::string(&new.to_string_lossy().replace('\\', "/"));
    literal.set_span(trees[0].span());
    TokenStream::from(TokenTree::Literal(literal))
}

/// `a/b/../c` as `a/c`.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// `target` as seen from `dir`, both relative to the same root.
fn relative_path(dir: &Path, target: &Path) -> PathBuf {
    let dir: Vec<Component> = dir.components().collect();
    let target: Vec<Component> = target.components().collect();
    let common = dir.iter().zip(&target).take_while(|(a, b)| a == b).count();
    let mut out = PathBuf::new();
    for _ in common..dir.len() {
        out.push("..");
    }
    for component in &target[common..] {
        out.push(component);
    }
    out
}

/// The new paths of the library's module files: the standard layout with the new module names.
/// A file named `mod.rs` stays one; the root file becomes `lib.rs` in its directory.
pub(crate) fn module_files(
    source: &CrateSource,
    idents: &BTreeMap<String, String>,
) -> BTreeMap<PathBuf, PathBuf> {
    let modules = source.modules();
    let mut files = BTreeMap::new();
    // For each module: its new file and the directory its file children go in.
    let mut new_file: Vec<PathBuf> = Vec::with_capacity(modules.len());
    let mut child_dir: Vec<PathBuf> = Vec::with_capacity(modules.len());
    for (i, module) in modules.iter().enumerate() {
        let (file, dir) = match module.parent {
            None => {
                let dir = module.file.parent().unwrap_or(Path::new("")).to_path_buf();
                (dir.join("lib.rs"), dir)
            }
            Some(p) => {
                let name = module.path.last().map_or("", String::as_str);
                let name = idents.get(name).map_or(name, String::as_str);
                let dir = child_dir[p].join(name);
                if module.file == modules[p].file {
                    (new_file[p].clone(), dir)
                } else if module.file.file_name().is_some_and(|f| f == "mod.rs") {
                    (dir.join("mod.rs"), dir)
                } else {
                    (child_dir[p].join(format!("{name}.rs")), dir)
                }
            }
        };
        if i == 0 || module.file != modules[module.parent.unwrap_or(0)].file {
            files
                .entry(module.file.clone())
                .or_insert_with(|| file.clone());
        }
        new_file.push(file);
        child_dir.push(dir);
    }
    files.retain(|from, to| from != to);
    files
}

/// The new paths of the Rust files under `tests/`. Each test target is numbered
/// (`tests/test1.rs`, `tests/test2/main.rs`); other files keep their place inside their target's
/// directory, with renamed module names.
pub(crate) fn test_files(
    paths: &[PathBuf],
    idents: &BTreeMap<String, String>,
) -> BTreeMap<PathBuf, PathBuf> {
    let tests = Path::new("tests");
    let mut paths = paths.to_vec();
    paths.sort();
    let mut targets: BTreeMap<String, String> = BTreeMap::new();
    for path in &paths {
        let Ok(rest) = path.strip_prefix(tests) else {
            continue;
        };
        let parts: Vec<String> = rest
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        let target = match parts.as_slice() {
            [file] => file.strip_suffix(".rs").map(str::to_owned),
            [dir, main] if main == "main.rs" => Some(dir.clone()),
            _ => None,
        };
        if let Some(target) = target {
            let n = targets.len() + 1;
            targets.entry(target).or_insert_with(|| format!("test{n}"));
        }
    }
    let mut files = BTreeMap::new();
    for path in &paths {
        let Ok(rest) = path.strip_prefix(tests) else {
            continue;
        };
        let parts: Vec<String> = rest
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        let mut new = tests.to_path_buf();
        for (i, part) in parts.iter().enumerate() {
            let last = i + 1 == parts.len();
            let stem = if last {
                part.strip_suffix(".rs").unwrap_or(part)
            } else {
                part
            };
            let renamed = if i == 0 && targets.contains_key(stem) {
                targets[stem].clone()
            } else if stem == "mod" || stem == "main" {
                stem.to_owned()
            } else {
                idents.get(stem).cloned().unwrap_or_else(|| stem.to_owned())
            };
            new.push(if last && part.ends_with(".rs") {
                format!("{renamed}.rs")
            } else {
                renamed
            });
        }
        if &new != path {
            files.insert(path.clone(), new);
        }
    }
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(sources: &[&str]) -> BTreeMap<String, String> {
        let files: Vec<syn::File> = sources
            .iter()
            .map(|s| syn::parse_file(s).unwrap())
            .collect();
        let refs: Vec<&syn::File> = files.iter().collect();
        plan_idents("demo", &BTreeSet::from(["serde".to_owned()]), &refs)
    }

    fn map(idents: BTreeMap<String, String>) -> RenameMap {
        RenameMap {
            crate_name: "demo".to_owned(),
            new_crate_name: NEW_CRATE_NAME.to_owned(),
            idents,
            files: BTreeMap::new(),
        }
    }

    fn renamed(source: &str, map: &RenameMap) -> String {
        let mut file = syn::parse_file(source).unwrap();
        let here = Path::new("src/lib.rs");
        rename_file(
            &mut file,
            map,
            &FileMove {
                from: here,
                to: here,
            },
        )
        .unwrap();
        prettyplease::unparse(&file)
    }

    #[test]
    fn std_names_are_loaded() {
        for name in [
            "Vec",
            "len",
            "fmt",
            "Some",
            "u8",
            "vec",
            "checked_add",
            "Ordering",
        ] {
            assert!(STD_NAMES.contains(name), "{name}");
        }
        assert!(!STD_NAMES.contains("slugify"));
    }

    #[test]
    fn renames_what_the_crate_defines_by_kind() {
        let idents = plan(&[r#"
            pub mod shapes {
                pub struct Circle { pub radius: f64 }
                pub enum Shape { Round(Circle), Dot }
                pub trait Area { fn area_of(&self) -> f64; }
                pub const UNIT: f64 = 1.0;
                pub fn circumference(c: &Circle) -> f64 { c.radius }
            }
        "#]);
        let expected = [
            ("shapes", "mod_1"),
            ("Circle", "Type1"),
            ("radius", "field_1"),
            ("Shape", "Type2"),
            ("Round", "Variant1"),
            ("Dot", "Variant2"),
            ("Area", "Trait1"),
            ("area_of", "fn_1"),
            ("UNIT", "CONST_1"),
            ("circumference", "fn_2"),
        ];
        for (from, to) in expected {
            assert_eq!(idents.get(from).map(String::as_str), Some(to), "{from}");
        }
        assert_eq!(idents.len(), expected.len(), "{idents:?}");
    }

    #[test]
    fn keeps_names_that_may_be_outside_the_crate() {
        let idents = plan(&[r#"
            use serde::de::Visitor;
            use other::{Thing, nested::Deep};
            pub struct Visitor2;
            pub struct Thing;
            pub struct Deep;
            pub struct Seen;
            pub fn len() {}
            pub fn shown() {}
            pub fn generic<T: Default>() -> T { T::make() }
            pub fn make() {}
            pub fn qualified<T: Tr>() { <T as Tr>::assoc() }
            pub fn assoc() {}
            pub struct S;
            impl std::fmt::Display for S {
                fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    write!(f, "Seen {}", "shown")
                }
            }
            pub trait Local { fn local_method(&self); }
            impl Local for S { fn local_method(&self) {} }
            pub fn serde() {}
        "#]);
        for kept in [
            "Thing", "Deep", "Seen", "len", "shown", "make", "assoc", "serde",
        ] {
            assert!(!idents.contains_key(kept), "{kept} must keep its name");
        }
        for renamed in [
            "Visitor2",
            "S",
            "Local",
            "local_method",
            "generic",
            "qualified",
        ] {
            assert!(idents.contains_key(renamed), "{renamed} should be renamed");
        }
    }

    #[test]
    fn new_names_avoid_names_in_use() {
        let idents = plan(&["pub fn fn_1() {} pub fn frobnicate() {} const _: u8 = 0;"]);
        assert!(!idents.contains_key("_"));
        assert_eq!(idents.get("fn_1").map(String::as_str), Some("fn_2"));
        assert_eq!(idents.get("frobnicate").map(String::as_str), Some("fn_3"));
    }

    #[test]
    fn renaming_covers_macros_docs_and_the_crate_name() {
        let map = map(BTreeMap::from([
            ("Point".to_owned(), "Type1".to_owned()),
            ("x".to_owned(), "field_1".to_owned()),
            ("origin".to_owned(), "fn_1".to_owned()),
        ]));
        let out = renamed(
            r#"
            extern crate demo;
            use demo;
            const _: u8 = 0;
            /// The [`Point`] at the origin of demo.
            fn t<'x>(s: &'x str) {
                let p = demo::origin();
                assert_eq!(p.x, demo::Point { x: 0 }.x);
                println!("{}", "Point x");
                let demo = 1;
            }
            "#,
            &map,
        );
        assert!(out.contains("extern crate target_crate;"), "{out}");
        assert!(out.contains("use target_crate;"), "{out}");
        assert!(
            out.contains("/// The [`Type1`] at the fn_1 of target_crate."),
            "{out}"
        );
        assert!(out.contains("target_crate::fn_1()"), "{out}");
        assert!(
            out.contains("assert_eq!(p.field_1, target_crate::Type1 { field_1 : 0 } .field_1)"),
            "{out}"
        );
        assert!(out.contains("\"Point x\""), "string literals stay: {out}");
        assert!(out.contains("'x str"), "lifetimes stay: {out}");
        assert!(
            out.contains("let demo = 1"),
            "a local named like the crate stays: {out}"
        );
    }

    #[test]
    fn paths_and_files_are_renamed() {
        let mut map = map(BTreeMap::from([
            ("parse".to_owned(), "mod_1".to_owned()),
            ("Version".to_owned(), "Type1".to_owned()),
        ]));
        map.files
            .insert(PathBuf::from("src/parse.rs"), PathBuf::from("src/mod_1.rs"));
        assert_eq!(
            map.path("crate::parse::Version::new"),
            "crate::mod_1::Type1::new"
        );
        assert_eq!(map.path("demo::Version"), "target_crate::Type1");
        assert_eq!(
            map.file(Path::new("src/parse.rs")),
            Path::new("src/mod_1.rs")
        );
        assert_eq!(map.file(Path::new("src/lib.rs")), Path::new("src/lib.rs"));
    }

    #[test]
    fn module_files_follow_the_new_names() {
        let source = CrateSource::from_files([
            (
                "src/lib.rs",
                "mod parse; mod inline { mod deep; } #[path = \"odd/place.rs\"] mod placed;",
            ),
            ("src/parse/mod.rs", "mod number;"),
            ("src/parse/number.rs", ""),
            ("src/inline/deep.rs", ""),
            ("src/odd/place.rs", ""),
        ])
        .unwrap();
        let idents = BTreeMap::from([
            ("parse".to_owned(), "mod_1".to_owned()),
            ("number".to_owned(), "mod_2".to_owned()),
            ("inline".to_owned(), "mod_3".to_owned()),
            ("deep".to_owned(), "mod_4".to_owned()),
            ("placed".to_owned(), "mod_5".to_owned()),
        ]);
        let files = module_files(&source, &idents);
        let expected: BTreeMap<PathBuf, PathBuf> = [
            ("src/parse/mod.rs", "src/mod_1/mod.rs"),
            ("src/parse/number.rs", "src/mod_1/mod_2.rs"),
            ("src/inline/deep.rs", "src/mod_3/mod_4.rs"),
            ("src/odd/place.rs", "src/mod_5.rs"),
        ]
        .into_iter()
        .map(|(a, b)| (PathBuf::from(a), PathBuf::from(b)))
        .collect();
        assert_eq!(files, expected);
    }

    #[test]
    fn test_files_are_numbered() {
        let paths: Vec<PathBuf> = [
            "tests/api.rs",
            "tests/suite/main.rs",
            "tests/suite/helpers.rs",
            "tests/common/mod.rs",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect();
        let idents = BTreeMap::from([("helpers".to_owned(), "mod_1".to_owned())]);
        let files = test_files(&paths, &idents);
        assert_eq!(
            files[Path::new("tests/api.rs")],
            Path::new("tests/test1.rs")
        );
        assert_eq!(
            files[Path::new("tests/suite/main.rs")],
            Path::new("tests/test2/main.rs")
        );
        assert_eq!(
            files[Path::new("tests/suite/helpers.rs")],
            Path::new("tests/test2/mod_1.rs")
        );
        assert!(!files.contains_key(Path::new("tests/common/mod.rs")));
    }

    #[test]
    fn include_paths_follow_the_file() {
        let map = map(BTreeMap::new());
        let mut file = syn::parse_file(r#"static T: &str = include_str!("table.txt");"#).unwrap();
        let moved = FileMove {
            from: Path::new("src/parse/mod.rs"),
            to: Path::new("src/mod_1/mod.rs"),
        };
        rename_file(&mut file, &map, &moved).unwrap();
        let out = prettyplease::unparse(&file);
        assert!(
            out.contains(r#"include_str!("../parse/table.txt")"#),
            "{out}"
        );
    }
}
