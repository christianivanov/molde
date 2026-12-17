//! An index of the crate's items: the user types and type aliases that eligibility needs, and the
//! public path of every item reachable from outside the crate.
//!
//! The harness calls targets and names user types from outside the crate, so what matters is
//! whether an item has a *public path*: a chain of public modules and `pub use` re-exports from the
//! crate root. Name resolution is deliberately simpler than rustc's: `pub use` paths are followed
//! through the crate's own modules and re-exports, while private `use` imports and macros are
//! ignored, and paths into other crates are never ours.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use syn::{Generics, Item, ItemEnum, ItemStruct, ItemType, UseTree, Visibility};

use crate::attrs::is_test_only;
use crate::source::CrateSource;

/// Something a name can refer to.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Ref {
    Module(usize),
    /// An item declared in a module, by name.
    Item(usize, String),
}

/// A struct or enum defined in the crate.
pub(crate) struct TypeDef<'a> {
    pub module: usize,
    pub name: String,
    pub kind: TypeDefKind<'a>,
}

pub(crate) enum TypeDefKind<'a> {
    Struct(&'a ItemStruct),
    Enum(&'a ItemEnum),
}

impl TypeDef<'_> {
    pub fn attrs(&self) -> &[syn::Attribute] {
        match self.kind {
            TypeDefKind::Struct(s) => &s.attrs,
            TypeDefKind::Enum(e) => &e.attrs,
        }
    }

    pub fn generics(&self) -> &Generics {
        match self.kind {
            TypeDefKind::Struct(s) => &s.generics,
            TypeDefKind::Enum(e) => &e.generics,
        }
    }
}

/// A `pub use` entry, flattened.
enum Export {
    /// `pub use a::b;` or `pub use a::b as c;`: `path` is exported as `name`.
    Name { path: Vec<String>, name: String },
    /// `pub use a::*;`
    Glob { path: Vec<String> },
}

pub(crate) struct Index<'a> {
    source: &'a CrateSource,
    type_defs: Vec<TypeDef<'a>>,
    types_by_name: BTreeMap<String, Vec<usize>>,
    aliases_by_name: BTreeMap<String, Vec<&'a ItemType>>,
    item_public: BTreeMap<(usize, String), String>,
}

impl<'a> Index<'a> {
    pub fn new(source: &'a CrateSource) -> Self {
        let modules = source.modules();
        let mut type_defs = Vec::new();
        let mut aliases_by_name: BTreeMap<String, Vec<&ItemType>> = BTreeMap::new();
        // Child modules of each module, by name, whatever their visibility.
        let mut children: Vec<BTreeMap<String, usize>> = vec![BTreeMap::new(); modules.len()];
        // What each module makes visible from outside: public items, public child modules and
        // re-exports.
        let mut exports: Vec<BTreeMap<String, BTreeSet<Ref>>> =
            vec![BTreeMap::new(); modules.len()];
        let mut pub_uses: Vec<Vec<Export>> = (0..modules.len()).map(|_| Vec::new()).collect();

        for (m, module) in modules.iter().enumerate() {
            if module.cfg_test {
                continue;
            }
            if let (Some(parent), Some(name)) = (module.parent, module.path.last()) {
                children[parent].insert(name.clone(), m);
                if module.is_pub {
                    exports[parent]
                        .entry(name.clone())
                        .or_default()
                        .insert(Ref::Module(m));
                }
            }
            for item in &module.items {
                let declared = match item {
                    Item::Fn(f) if !is_test_only(&f.attrs) => {
                        Some((&f.vis, f.sig.ident.to_string()))
                    }
                    Item::Struct(s) if !is_test_only(&s.attrs) => {
                        type_defs.push(TypeDef {
                            module: m,
                            name: s.ident.to_string(),
                            kind: TypeDefKind::Struct(s),
                        });
                        Some((&s.vis, s.ident.to_string()))
                    }
                    Item::Enum(e) if !is_test_only(&e.attrs) => {
                        type_defs.push(TypeDef {
                            module: m,
                            name: e.ident.to_string(),
                            kind: TypeDefKind::Enum(e),
                        });
                        Some((&e.vis, e.ident.to_string()))
                    }
                    Item::Type(t) if !is_test_only(&t.attrs) => {
                        aliases_by_name
                            .entry(t.ident.to_string())
                            .or_default()
                            .push(t);
                        Some((&t.vis, t.ident.to_string()))
                    }
                    Item::Use(u)
                        if is_pub(&u.vis)
                            && u.leading_colon.is_none()
                            && !is_test_only(&u.attrs) =>
                    {
                        flatten_use(&u.tree, &mut Vec::new(), &mut pub_uses[m]);
                        None
                    }
                    _ => None,
                };
                if let Some((vis, name)) = declared
                    && is_pub(vis)
                {
                    exports[m]
                        .entry(name.clone())
                        .or_default()
                        .insert(Ref::Item(m, name));
                }
            }
        }

        let resolver = Resolver {
            source,
            children: &children,
        };
        resolver.apply_reexports(&pub_uses, &mut exports);
        let item_public = public_paths(modules.len(), &exports);

        let mut types_by_name: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (i, def) in type_defs.iter().enumerate() {
            types_by_name.entry(def.name.clone()).or_default().push(i);
        }
        Self {
            source,
            type_defs,
            types_by_name,
            aliases_by_name,
            item_public,
        }
    }

    /// How many structs and enums the crate defines.
    pub fn type_count(&self) -> usize {
        self.type_defs.len()
    }

    pub fn type_def(&self, index: usize) -> &TypeDef<'a> {
        &self.type_defs[index]
    }

    /// Indices of the structs and enums with this name, anywhere in the crate.
    pub fn types_named(&self, name: &str) -> &[usize] {
        self.types_by_name.get(name).map_or(&[], Vec::as_slice)
    }

    /// The type aliases with this name, anywhere in the crate.
    pub fn aliases_named(&self, name: &str) -> &[&'a ItemType] {
        self.aliases_by_name.get(name).map_or(&[], Vec::as_slice)
    }

    /// The type an `impl Name` block in `module` refers to: the one in that module if there is
    /// one, otherwise the only one with that name.
    pub fn resolve_type(&self, module: usize, name: &str) -> Option<usize> {
        let candidates = self.types_named(name);
        candidates
            .iter()
            .copied()
            .find(|&i| self.type_defs[i].module == module)
            .or(match candidates {
                [only] => Some(*only),
                _ => None,
            })
    }

    /// The path the type is declared at, such as `crate::error::ParseError`.
    pub fn declared_type_path(&self, index: usize) -> String {
        let def = &self.type_defs[index];
        format!(
            "{}::{}",
            self.source.modules()[def.module].path_string(),
            def.name
        )
    }

    /// The public path of a type, if it is reachable from outside the crate.
    pub fn type_public_path(&self, index: usize) -> Option<&str> {
        let def = &self.type_defs[index];
        self.item_public_path(def.module, &def.name)
    }

    /// The public path of the item named `name` declared in `module`, if it is reachable from
    /// outside the crate.
    pub fn item_public_path(&self, module: usize, name: &str) -> Option<&str> {
        self.item_public
            .get(&(module, name.to_owned()))
            .map(String::as_str)
    }
}

/// Exactly `pub`: `pub(crate)` and narrower are not visible to the harness.
pub(crate) fn is_pub(vis: &Visibility) -> bool {
    matches!(vis, Visibility::Public(_))
}

fn flatten_use(tree: &UseTree, prefix: &mut Vec<String>, out: &mut Vec<Export>) {
    match tree {
        UseTree::Path(p) => {
            prefix.push(p.ident.to_string());
            flatten_use(&p.tree, prefix, out);
            prefix.pop();
        }
        UseTree::Name(n) => {
            let name = n.ident.to_string();
            if name == "self" {
                if let Some(last) = prefix.last() {
                    out.push(Export::Name {
                        path: prefix.clone(),
                        name: last.clone(),
                    });
                }
            } else {
                let mut path = prefix.clone();
                path.push(name.clone());
                out.push(Export::Name { path, name });
            }
        }
        UseTree::Rename(r) => {
            let mut path = prefix.clone();
            if r.ident != "self" {
                path.push(r.ident.to_string());
            }
            out.push(Export::Name {
                path,
                name: r.rename.to_string(),
            });
        }
        UseTree::Glob(_) => out.push(Export::Glob {
            path: prefix.clone(),
        }),
        UseTree::Group(g) => {
            for tree in &g.items {
                flatten_use(tree, prefix, out);
            }
        }
    }
}

struct Resolver<'s> {
    source: &'s CrateSource,
    children: &'s [BTreeMap<String, usize>],
}

impl Resolver<'_> {
    /// Adds every `pub use` to the exports of its module, until nothing changes: a re-export can
    /// name another re-export.
    fn apply_reexports(
        &self,
        pub_uses: &[Vec<Export>],
        exports: &mut [BTreeMap<String, BTreeSet<Ref>>],
    ) {
        loop {
            let mut changed = false;
            for (m, entries) in pub_uses.iter().enumerate() {
                for entry in entries {
                    let added: Vec<(String, Ref)> = match entry {
                        Export::Name { path, name } => self
                            .resolve(m, path, exports)
                            .into_iter()
                            .map(|r| (name.clone(), r))
                            .collect(),
                        Export::Glob { path } => self
                            .resolve_module(m, path, exports)
                            .map(|target| {
                                exports[target]
                                    .iter()
                                    .flat_map(|(n, refs)| {
                                        refs.iter().map(|r| (n.clone(), r.clone()))
                                    })
                                    .collect()
                            })
                            .unwrap_or_default(),
                    };
                    for (name, r) in added {
                        changed |= exports[m].entry(name).or_default().insert(r);
                    }
                }
            }
            if !changed {
                break;
            }
        }
    }

    /// What `path`, written in module `from`, refers to. Its last segment must be exported by
    /// its module: rustc rejects re-exporting anything less visible.
    fn resolve(
        &self,
        from: usize,
        path: &[String],
        exports: &[BTreeMap<String, BTreeSet<Ref>>],
    ) -> BTreeSet<Ref> {
        let Some((last, init)) = path.split_last() else {
            return BTreeSet::new();
        };
        if matches!(last.as_str(), "crate" | "self" | "super") {
            return self
                .resolve_module(from, path, exports)
                .map(Ref::Module)
                .into_iter()
                .collect();
        }
        match self.resolve_module(from, init, exports) {
            Some(module) => exports[module].get(last).cloned().unwrap_or_default(),
            None => BTreeSet::new(),
        }
    }

    /// The module a path of module names leads to, starting from `from`. An empty path is
    /// `from` itself.
    fn resolve_module(
        &self,
        from: usize,
        path: &[String],
        exports: &[BTreeMap<String, BTreeSet<Ref>>],
    ) -> Option<usize> {
        let mut current = from;
        for (i, segment) in path.iter().enumerate() {
            current = match segment.as_str() {
                "crate" if i == 0 => 0,
                "self" if i == 0 => from,
                "super" => self.source.modules()[current].parent?,
                name => self.children[current].get(name).copied().or_else(|| {
                    exports[current].get(name)?.iter().find_map(|r| match r {
                        Ref::Module(m) => Some(*m),
                        Ref::Item(..) => None,
                    })
                })?,
            };
        }
        Some(current)
    }
}

/// The public path of each reachable item, keyed by (declaring module, name). Walks the exports
/// breadth first from the crate root, so each item gets its shortest public path (ties broken by
/// name).
fn public_paths(
    module_count: usize,
    exports: &[BTreeMap<String, BTreeSet<Ref>>],
) -> BTreeMap<(usize, String), String> {
    let mut module_public: Vec<Option<String>> = vec![None; module_count];
    let mut item_public = BTreeMap::new();
    if module_count == 0 {
        return item_public;
    }
    module_public[0] = Some("crate".to_owned());
    let mut queue = VecDeque::from([(0, "crate".to_owned())]);
    while let Some((m, base)) = queue.pop_front() {
        for (name, refs) in &exports[m] {
            let path = format!("{base}::{name}");
            for r in refs {
                match r {
                    Ref::Module(child) => {
                        if module_public[*child].is_none() {
                            module_public[*child] = Some(path.clone());
                            queue.push_back((*child, path.clone()));
                        }
                    }
                    Ref::Item(module, item) => {
                        item_public
                            .entry((*module, item.clone()))
                            .or_insert_with(|| path.clone());
                    }
                }
            }
        }
    }
    item_public
}

#[cfg(test)]
mod tests {
    use super::*;

    fn module_index(source: &CrateSource, path: &str) -> usize {
        source
            .modules()
            .iter()
            .position(|m| m.path_string() == path)
            .unwrap()
    }

    /// The public path of `name`, declared in module `module`.
    fn public(source: &CrateSource, module: &str, name: &str) -> Option<String> {
        let index = Index::new(source);
        index
            .item_public_path(module_index(source, module), name)
            .map(str::to_owned)
    }

    #[test]
    fn public_items_in_public_modules() {
        let source = CrateSource::from_files([(
            "src/lib.rs",
            "pub fn a() {} fn b() {} pub(crate) fn c() {}
             pub mod m { pub fn d() {} pub mod n { pub struct E; } }
             mod hidden { pub fn f() {} }",
        )])
        .unwrap();
        assert_eq!(public(&source, "crate", "a").as_deref(), Some("crate::a"));
        assert_eq!(public(&source, "crate", "b"), None);
        assert_eq!(public(&source, "crate", "c"), None);
        assert_eq!(
            public(&source, "crate::m", "d").as_deref(),
            Some("crate::m::d")
        );
        assert_eq!(
            public(&source, "crate::m::n", "E").as_deref(),
            Some("crate::m::n::E")
        );
        assert_eq!(public(&source, "crate::hidden", "f"), None);
    }

    #[test]
    fn reexports_from_private_modules() {
        let source = CrateSource::from_files([
            (
                "src/lib.rs",
                "mod error; mod parse;
                 pub use error::ParseError;
                 pub use self::parse::{parse as parse_str, Token};
                 pub use crate::parse::nested::*;",
            ),
            ("src/error.rs", "pub enum ParseError { Empty }"),
            (
                "src/parse.rs",
                "pub fn parse() {} pub struct Token; fn private() {}
                 pub mod nested { pub fn deep() {} pub use super::helper::Helper; }
                 mod helper { pub struct Helper; }",
            ),
        ])
        .unwrap();
        assert_eq!(
            public(&source, "crate::error", "ParseError").as_deref(),
            Some("crate::ParseError")
        );
        assert_eq!(
            public(&source, "crate::parse", "parse").as_deref(),
            Some("crate::parse_str")
        );
        assert_eq!(
            public(&source, "crate::parse", "Token").as_deref(),
            Some("crate::Token")
        );
        assert_eq!(public(&source, "crate::parse", "private"), None);
        // Through a glob of a module that is itself private.
        assert_eq!(
            public(&source, "crate::parse::nested", "deep").as_deref(),
            Some("crate::deep")
        );
        // A re-export of a re-export.
        assert_eq!(
            public(&source, "crate::parse::helper", "Helper").as_deref(),
            Some("crate::Helper")
        );
    }

    #[test]
    fn reexported_modules_make_their_contents_public() {
        let source = CrateSource::from_files([(
            "src/lib.rs",
            "mod inner { pub mod api { pub fn call() {} } }
             pub use inner::api;
             pub use inner::api::{self as alias};",
        )])
        .unwrap();
        // Both `crate::alias` and `crate::api` reach the module; the walk keeps the first by name.
        assert_eq!(
            public(&source, "crate::inner::api", "call").as_deref(),
            Some("crate::alias::call")
        );
    }

    #[test]
    fn prefers_the_shortest_public_path() {
        let source = CrateSource::from_files([(
            "src/lib.rs",
            "pub mod a { pub mod b { pub fn f() {} } } pub use a::b::f;",
        )])
        .unwrap();
        assert_eq!(
            public(&source, "crate::a::b", "f").as_deref(),
            Some("crate::f")
        );
    }

    #[test]
    fn test_only_code_is_not_indexed() {
        let source = CrateSource::from_files([(
            "src/lib.rs",
            "#[cfg(test)] pub mod tests { pub struct Fixture; }
             #[cfg(test)] pub struct Mock;
             pub struct Real;",
        )])
        .unwrap();
        let index = Index::new(&source);
        assert!(index.types_named("Fixture").is_empty());
        assert!(index.types_named("Mock").is_empty());
        assert_eq!(index.types_named("Real").len(), 1);
    }

    #[test]
    fn unresolvable_reexports_are_ignored() {
        let source = CrateSource::from_files([(
            "src/lib.rs",
            "pub use serde::Serialize; pub use ::std::fmt; pub use missing::Thing;
             pub use super::nothing; pub fn ok() {}",
        )])
        .unwrap();
        assert_eq!(public(&source, "crate", "ok").as_deref(), Some("crate::ok"));
    }

    #[test]
    fn resolves_impl_types() {
        let source = CrateSource::from_files([(
            "src/lib.rs",
            "pub struct Point; mod a { pub struct Point; } mod b { pub struct Only; }",
        )])
        .unwrap();
        let index = Index::new(&source);
        let root = module_index(&source, "crate");
        let a = module_index(&source, "crate::a");
        let found = index.resolve_type(a, "Point").unwrap();
        assert_eq!(index.declared_type_path(found), "crate::a::Point");
        let found = index.resolve_type(root, "Only").unwrap();
        assert_eq!(index.declared_type_path(found), "crate::b::Only");
        assert_eq!(
            index.resolve_type(module_index(&source, "crate::b"), "Point"),
            None
        );
    }
}
