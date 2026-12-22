//! Code for the crate's own types in the harness (SPEC.md §5.4, T3.3).
//!
//! Each type of the crate that a target uses gets a *mirror* in the harness: a local type of the
//! same shape (`struct U0(i32, Vec<U1>)`, `enum U1 { V0(), V1(String) }`), where the crate's
//! types inside are mirrors too. Strategies generate mirrors, and each side builds its own value
//! from the mirror with a generated structural conversion (`orig_u0`, `r00_u0`). So neither the
//! original's types nor a rebuild's need `Clone` or `Debug`, which proptest asks of the values it
//! generates; and the original and a rebuild get the same value, field by field.
//!
//! Results are compared as canonical text, so the crate's types get [`Observe`] on both sides,
//! written with the original names: an obfuscated rebuild renders its values as the original
//! does. Mirrors get `Observe` (also their `Debug`, for the input's text), `Json`, and `Replay`,
//! which saves an input to evaluate it again.
//!
//! [`Observe`]: ../../harness/support.rs
//!
//! Types that code outside the crate cannot build field by field (a private field,
//! `#[non_exhaustive]`) go through serde when they derive `Serialize` and `Deserialize` (the
//! fallback): the mirror is written as the JSON serde reads, with serde's names, each side
//! deserializes it, strategies keep only what the original accepts, and values are observed as
//! canonical JSON (`harness/serde_support.rs`). Not in obfuscated runs, where a rebuild's serde
//! names differ (see [`unsupported_type`]).
//!
//! A type can contain itself only through a collection (there is no `Box` in the model), so
//! recursion is bounded by a depth: a strategy at depth 0 generates empty collections of the
//! crate's types.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use molde_extract::{Fields, RenameMap, Shape, Ty, UserType, Variant};

use crate::codegen::{MUTANT, ORIG, Sizes, rust_path, tuple};

/// How deep the generated values of the crate's types may nest through collections.
pub const MAX_DEPTH: u32 = 3;

/// Proptest implements `Strategy` for tuples of up to 12 strategies.
const MAX_TUPLE: usize = 12;

/// The crate's types a harness uses, with an id each.
pub(crate) struct Types<'a> {
    defs: Vec<&'a UserType>,
    ids: BTreeMap<&'a str, usize>,
    renames: Option<&'a RenameMap>,
}

/// The paths of every crate type reachable from `roots` through fields, `roots` included.
fn reachable<'a>(
    roots: impl IntoIterator<Item = &'a Ty>,
    types: &'a [UserType],
) -> (BTreeSet<String>, Vec<String>) {
    let by_path: BTreeMap<&str, &UserType> = types.iter().map(|t| (t.path.as_str(), t)).collect();
    let mut todo: Vec<String> = roots.into_iter().flat_map(Ty::user_paths).collect();
    let mut seen = BTreeSet::new();
    let mut missing = Vec::new();
    while let Some(path) = todo.pop() {
        if !seen.insert(path.clone()) {
            continue;
        }
        match by_path.get(path.as_str()) {
            Some(def) => {
                if let Some(shape) = &def.shape {
                    todo.extend(shape.field_types().into_iter().flat_map(Ty::user_paths));
                }
            }
            None => missing.push(path),
        }
    }
    (seen, missing)
}

/// Why the crate's types that `tys` use are beyond the harness. `None` when it supports them.
/// `obfuscated`: the rebuilds have other names than the original.
pub(crate) fn unsupported_types<'a>(
    tys: impl IntoIterator<Item = &'a Ty>,
    types: &'a [UserType],
    obfuscated: bool,
) -> Option<String> {
    let (paths, missing) = reachable(tys, types);
    if let Some(path) = missing.first() {
        return Some(format!(
            "extract.json has no definition of `{path}` (extracted by a molde older than T3.3)"
        ));
    }
    types
        .iter()
        .filter(|t| paths.contains(&t.path))
        .find_map(|t| unsupported_type(t, obfuscated))
}

/// Why the harness cannot build and read values of `def`.
pub(crate) fn unsupported_type(def: &UserType, obfuscated: bool) -> Option<String> {
    let path = &def.path;
    let Some(shape) = &def.shape else {
        let error = def.shape_error.as_deref().unwrap_or("unknown reason");
        return Some(format!("the fields of `{path}` cannot be modeled: {error}"));
    };
    if !def.public && !def.serde {
        return Some(format!(
            "`{path}` has private fields or is non-exhaustive, and does not derive serde's \
             `Serialize` and `Deserialize`"
        ));
    }
    if !def.public && obfuscated {
        return Some(format!(
            "`{path}` is built through serde, and an obfuscated rebuild serializes other field \
             and variant names (not supported yet)"
        ));
    }
    if matches!(shape, Shape::Enum { variants } if variants.is_empty()) {
        return Some(format!("`{path}` has no variants, so it has no values"));
    }
    if shape
        .field_types()
        .iter()
        .any(|t| t.any(&|t| matches!(t, Ty::Ref { .. })))
    {
        return Some(format!("`{path}` has a field that is a reference"));
    }
    None
}

impl<'a> Types<'a> {
    /// No types: for signatures made only of standard types.
    pub fn none() -> Self {
        Self {
            defs: Vec::new(),
            ids: BTreeMap::new(),
            renames: None,
        }
    }

    /// The types of `all` that `tys` reach.
    pub fn new(
        tys: impl IntoIterator<Item = &'a Ty>,
        all: &'a [UserType],
        renames: Option<&'a RenameMap>,
    ) -> Self {
        let (paths, _) = reachable(tys, all);
        let defs: Vec<&UserType> = all.iter().filter(|t| paths.contains(&t.path)).collect();
        let ids = defs
            .iter()
            .enumerate()
            .map(|(i, t)| (t.path.as_str(), i))
            .collect();
        Self { defs, ids, renames }
    }

    /// Whether some of the types are built through serde (the fallback), which the harness
    /// then needs, with these features of the crate.
    pub fn serde_features(&self) -> Option<BTreeSet<String>> {
        if !self.defs.iter().any(|d| via_serde(d)) {
            return None;
        }
        Some(
            self.defs
                .iter()
                .filter_map(|d| d.serde_feature.clone())
                .collect(),
        )
    }

    fn id(&self, path: &str) -> Option<usize> {
        self.ids.get(path).copied()
    }

    fn has_user(ty: &Ty) -> bool {
        ty.any(&|t| matches!(t, Ty::User { .. }))
    }

    /// The type the harness generates for a value of type `ty`: references become owned values,
    /// the crate's types become mirrors, and maps and sets of them become vectors (mirrors are
    /// neither hashable nor ordered).
    pub fn mirror(&self, ty: &Ty) -> String {
        let user = Self::has_user(ty);
        match ty {
            Ty::Prim { name } => name.clone(),
            Ty::Unit => "()".into(),
            Ty::String | Ty::Str => "String".into(),
            Ty::Slice { of } | Ty::Vec { of } => format!("Vec<{}>", self.mirror(of)),
            Ty::Ref { to } => self.mirror(to),
            Ty::Option { of } => format!("Option<{}>", self.mirror(of)),
            Ty::Result { ok, err } => {
                format!("Result<{}, {}>", self.mirror(ok), self.mirror(err))
            }
            Ty::Tuple { items } => tuple(items.iter().map(|t| self.mirror(t)).collect()),
            Ty::Array { of, len } => format!("[{}; {len}]", self.mirror(of)),
            Ty::HashMap { key, value } | Ty::BTreeMap { key, value } if user => {
                format!("Vec<({}, {})>", self.mirror(key), self.mirror(value))
            }
            Ty::HashSet { of } | Ty::BTreeSet { of } if user => {
                format!("Vec<{}>", self.mirror(of))
            }
            Ty::HashMap { key, value } => format!(
                "std::collections::HashMap<{}, {}>",
                self.mirror(key),
                self.mirror(value)
            ),
            Ty::BTreeMap { key, value } => format!(
                "std::collections::BTreeMap<{}, {}>",
                self.mirror(key),
                self.mirror(value)
            ),
            Ty::HashSet { of } => format!("std::collections::HashSet<{}>", self.mirror(of)),
            Ty::BTreeSet { of } => format!("std::collections::BTreeSet<{}>", self.mirror(of)),
            Ty::User { path } => match self.id(path) {
                Some(id) => format!("U{id}"),
                None => format!("compile_error!(\"no definition of {path}\")"),
            },
        }
    }

    /// A proptest strategy for the mirror of `ty` (ADR-002). Where the crate's types are inside,
    /// the code reads the variable `depth`.
    pub fn strategy(&self, ty: &Ty, sizes: Sizes) -> String {
        let len = format!("0..={}", sizes.max_collection_len);
        // A collection of the crate's types: empty at depth 0, one level less deep inside.
        let nested = |collection: String| {
            if Self::has_user(ty) {
                format!(
                    "if depth == 0 {{ Just(Vec::new()).boxed() }} else {{ let depth = depth - 1; \
                     {collection}.boxed() }}"
                )
            } else {
                collection
            }
        };
        match ty {
            Ty::Prim { name } if name.starts_with(['i', 'u']) => format!("support::int_{name}()"),
            Ty::Prim { name } if name.starts_with('f') => format!("support::float_{name}()"),
            Ty::Prim { name } => format!("any::<{name}>()"),
            Ty::Unit => "Just(())".into(),
            Ty::String | Ty::Str => format!("support::string({})", sizes.max_string_len),
            Ty::Ref { to } => self.strategy(to, sizes),
            Ty::Slice { of } | Ty::Vec { of } => nested(format!(
                "proptest::collection::vec({}, {len})",
                self.strategy(of, sizes)
            )),
            Ty::Option { of } => format!("proptest::option::of({})", self.strategy(of, sizes)),
            Ty::Result { ok, err } => format!(
                "proptest::result::maybe_ok({}, {})",
                self.strategy(ok, sizes),
                self.strategy(err, sizes)
            ),
            Ty::Tuple { items } => tuple(items.iter().map(|t| self.strategy(t, sizes)).collect()),
            Ty::Array { of, len } => format!(
                "proptest::array::uniform::<_, {len}>({})",
                self.strategy(of, sizes)
            ),
            Ty::HashMap { key, value } | Ty::BTreeMap { key, value } if Self::has_user(ty) => {
                nested(format!(
                    "proptest::collection::vec(({}, {}), {len})",
                    self.strategy(key, sizes),
                    self.strategy(value, sizes)
                ))
            }
            Ty::HashSet { of } | Ty::BTreeSet { of } if Self::has_user(ty) => nested(format!(
                "proptest::collection::vec({}, {len})",
                self.strategy(of, sizes)
            )),
            Ty::HashMap { key, value } => format!(
                "proptest::collection::hash_map({}, {}, {len})",
                self.strategy(key, sizes),
                self.strategy(value, sizes)
            ),
            Ty::BTreeMap { key, value } => format!(
                "proptest::collection::btree_map({}, {}, {len})",
                self.strategy(key, sizes),
                self.strategy(value, sizes)
            ),
            Ty::HashSet { of } => format!(
                "proptest::collection::hash_set({}, {len})",
                self.strategy(of, sizes)
            ),
            Ty::BTreeSet { of } => format!(
                "proptest::collection::btree_set({}, {len})",
                self.strategy(of, sizes)
            ),
            Ty::User { path } => match self.id(path) {
                Some(id) => format!("s_u{id}(depth)"),
                None => format!("compile_error!(\"no strategy for {path}\")"),
            },
        }
    }

    /// An expression that turns `expr`, a mirror of type `ty`, into the value of side `dep`
    /// (`orig`, `r00`). `level` keeps closure variables apart.
    pub fn conv(&self, ty: &Ty, expr: &str, dep: &str, level: usize) -> String {
        if !Self::has_user(ty) {
            return expr.to_owned();
        }
        let v = format!("v{level}");
        let inner = |t: &Ty, e: &str| self.conv(t, e, dep, level + 1);
        let map = |of: &Ty| format!("|{v}| {}", inner(of, &v));
        match ty {
            Ty::User { path } => match self.id(path) {
                Some(id) => format!("{dep}_u{id}({expr})"),
                None => format!("compile_error!(\"no conversion for {path}\")"),
            },
            Ty::Ref { to } => self.conv(to, expr, dep, level),
            Ty::Slice { of } | Ty::Vec { of } => {
                format!("{expr}.into_iter().map({}).collect::<Vec<_>>()", map(of))
            }
            Ty::Option { of } | Ty::Array { of, .. } => format!("{expr}.map({})", map(of)),
            Ty::Result { ok, err } => {
                let e = format!("e{level}");
                format!("{expr}.map({}).map_err(|{e}| {})", map(ok), inner(err, &e))
            }
            Ty::Tuple { items } => {
                let names: Vec<String> =
                    (0..items.len()).map(|i| format!("t{level}_{i}")).collect();
                let converted = items.iter().zip(&names).map(|(t, n)| inner(t, n)).collect();
                format!(
                    "{{ let {} = {expr}; {} }}",
                    tuple(names.clone()),
                    tuple(converted)
                )
            }
            Ty::HashMap { key, value } | Ty::BTreeMap { key, value } => {
                let k = format!("k{level}");
                let kind = if matches!(ty, Ty::HashMap { .. }) {
                    "HashMap"
                } else {
                    "BTreeMap"
                };
                format!(
                    "{expr}.into_iter().map(|({k}, {v})| ({}, {})).collect::<std::collections::{kind}<_, _>>()",
                    inner(key, &k),
                    inner(value, &v)
                )
            }
            Ty::HashSet { of } | Ty::BTreeSet { of } => {
                let kind = if matches!(ty, Ty::HashSet { .. }) {
                    "HashSet"
                } else {
                    "BTreeSet"
                };
                format!(
                    "{expr}.into_iter().map({}).collect::<std::collections::{kind}<_>>()",
                    map(of)
                )
            }
            Ty::Prim { .. } | Ty::Unit | Ty::String | Ty::Str => expr.to_owned(),
        }
    }

    /// The path of a type as side `dep` names it.
    fn side_path(&self, def: &UserType, dep: &str) -> String {
        if dep == ORIG || dep == MUTANT {
            rust_path(dep, &def.path)
        } else {
            rust_path(dep, &self.renamed_path(&def.path))
        }
    }

    fn renamed_path(&self, path: &str) -> String {
        self.renames
            .map_or_else(|| path.to_owned(), |map| map.path(path))
    }

    /// A field or variant name as side `dep` spells it.
    fn side_ident(&self, name: &str, dep: &str) -> String {
        match self.renames {
            Some(map) if dep != ORIG && dep != MUTANT => map.ident(name).to_owned(),
            _ => name.to_owned(),
        }
    }

    /// Everything the harness needs for the crate's types, for the original and `rebuilds`.
    pub fn items(&self, rebuilds: &[&str], sizes: Sizes) -> String {
        let mut out = String::new();
        if self.defs.is_empty() {
            return out;
        }
        let _ = writeln!(
            out,
            "// The crate's types: mirrors, strategies, conversions and observers.\n\
             use support::{{Json, Observe, Replay, Style}};\n"
        );
        for (id, def) in self.defs.iter().enumerate() {
            let Some(shape) = &def.shape else { continue };
            out.push_str(&self.mirror_items(id, def, shape, sizes));
            for dep in std::iter::once(ORIG).chain(rebuilds.iter().copied()) {
                out.push_str(&self.side_items(id, def, shape, dep));
            }
        }
        out
    }

    /// The mirror of `def`, its `Debug`, `Observe`, `Json` and `Replay`, and its strategy.
    fn mirror_items(&self, id: usize, def: &UserType, shape: &Shape, sizes: Sizes) -> String {
        let name = format!("U{id}");
        let mut out = format!("// {}\n#[derive(Clone)]\n", def.path);
        let fields = |f: &Fields| {
            f.types()
                .iter()
                .map(|t| self.mirror(t))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let (observe_arms, json_arms, strategy) = match shape {
            Shape::Struct { fields: f } => {
                let _ = writeln!(out, "struct {name}({});", fields(f));
                let pattern = format!("{name}({})", binders(f).join(", "));
                (
                    format!(
                        "{pattern} => support::observe_fields({:?}, false, {}, &[{}]),",
                        display(&def.name),
                        style(f),
                        field_list(f, "Observe")
                    ),
                    format!("{pattern} => {},", json_call(None, f)),
                    self.fields_strategy(f, &name, sizes),
                )
            }
            Shape::Enum { variants } => {
                let defs: Vec<String> = variants
                    .iter()
                    .enumerate()
                    .map(|(i, v)| format!("V{i}({})", fields(&v.fields)))
                    .collect();
                let _ = writeln!(out, "enum {name} {{ {} }}", defs.join(", "));
                let mut o = String::new();
                let mut j = String::new();
                let mut s = Vec::new();
                for (i, v) in variants.iter().enumerate() {
                    let pattern = format!("{name}::V{i}({})", binders(&v.fields).join(", "));
                    let _ = write!(
                        o,
                        "\n            {pattern} => support::observe_fields({:?}, true, {}, &[{}]),",
                        display(&v.name),
                        style(&v.fields),
                        field_list(&v.fields, "Observe")
                    );
                    let _ = write!(
                        j,
                        "\n            {pattern} => {},",
                        json_call(Some(v), &v.fields)
                    );
                    s.push(format!(
                        "{}.boxed()",
                        self.fields_strategy(&v.fields, &format!("{name}::V{i}"), sizes)
                    ));
                }
                let strategy = format!(
                    "proptest::strategy::Union::new(vec![\n        {},\n    ])",
                    s.join(",\n        ")
                );
                (o, j, strategy)
            }
        };
        out.push_str(&replay_impl(&name, shape));
        // Through serde, only the values the original's `Deserialize` accepts.
        let strategy = if via_serde(def) {
            format!(
                "{strategy}.prop_filter(\"a value that `{}` deserializes\", |m| \
                 serde_support::accepts::<{}>(m))",
                def.path,
                self.side_path(def, ORIG)
            )
        } else {
            strategy
        };
        let _ = write!(
            out,
            "impl Observe for {name} {{\n    fn observe(&self) -> support::Ov {{\n        \
             match self {{ {observe_arms} }}\n    }}\n}}\n\
             impl Json for {name} {{\n    fn json(&self, out: &mut String) {{\n        \
             match self {{ {json_arms} }}\n    }}\n}}\n\
             impl std::fmt::Debug for {name} {{\n    \
             fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {{\n        \
             f.write_str(&support::observe(self))\n    }}\n}}\n\
             fn s_u{id}(depth: u32) -> BoxedStrategy<{name}> {{\n    {strategy}.boxed()\n}}\n\n"
        );
        out
    }

    /// A strategy for the fields `f`, mapped into `constructor(...)`.
    fn fields_strategy(&self, f: &Fields, constructor: &str, sizes: Sizes) -> String {
        let types = f.types();
        if types.is_empty() {
            return format!("Just({constructor}())");
        }
        let (strategy, pattern) =
            tuple_strategy(types.iter().map(|t| self.strategy(t, sizes)).collect());
        format!(
            "{strategy}.prop_map(|{pattern}| {constructor}({}))",
            binders(f).join(", ")
        )
    }

    /// For side `dep`: the conversion from the mirror, and `Observe` for its type.
    fn side_items(&self, id: usize, def: &UserType, shape: &Shape, dep: &str) -> String {
        let path = self.side_path(def, dep);
        if via_serde(def) {
            return format!(
                "fn {dep}_u{id}(m: U{id}) -> {path} {{\n    serde_support::build(&m, {:?})\n}}\n\
                 impl Observe for {path} {{\n    fn observe(&self) -> support::Ov {{\n        \
                 serde_support::observe(self)\n    }}\n}}\n\n",
                def.path
            );
        }
        let mut convert = String::new();
        let mut observe = String::new();
        match shape {
            Shape::Struct { fields } => {
                let mirror = format!("U{id}({})", binders(fields).join(", "));
                let _ = write!(
                    convert,
                    "{mirror} => {},",
                    self.construct(&path, fields, dep)
                );
                let _ = write!(
                    observe,
                    "{} => support::observe_fields({:?}, false, {}, &[{}]),",
                    self.destructure(&path, fields, dep),
                    display(&def.name),
                    style(fields),
                    field_list(fields, "Observe")
                );
            }
            Shape::Enum { variants } => {
                for (i, v) in variants.iter().enumerate() {
                    let variant = format!("{path}::{}", self.side_ident(&v.name, dep));
                    let mirror = format!("U{id}::V{i}({})", binders(&v.fields).join(", "));
                    let _ = write!(
                        convert,
                        "\n        {mirror} => {},",
                        self.construct(&variant, &v.fields, dep)
                    );
                    let _ = write!(
                        observe,
                        "\n            {} => support::observe_fields({:?}, true, {}, &[{}]),",
                        self.destructure(&variant, &v.fields, dep),
                        display(&v.name),
                        style(&v.fields),
                        field_list(&v.fields, "Observe")
                    );
                }
            }
        }
        format!(
            "fn {dep}_u{id}(m: U{id}) -> {path} {{\n    match m {{ {convert} }}\n}}\n\
             impl Observe for {path} {{\n    fn observe(&self) -> support::Ov {{\n        \
             match self {{ {observe} }}\n    }}\n}}\n\n"
        )
    }

    /// `path { a: conv(f0) }`, `path(conv(f0))` or `path`, for side `dep`.
    fn construct(&self, path: &str, fields: &Fields, dep: &str) -> String {
        match fields {
            Fields::Unit => path.to_owned(),
            Fields::Tuple { types } => {
                let items: Vec<String> = types
                    .iter()
                    .enumerate()
                    .map(|(i, t)| self.conv(t, &format!("f{i}"), dep, 0))
                    .collect();
                format!("{path}({})", items.join(", "))
            }
            Fields::Named { fields } => {
                let items: Vec<String> = fields
                    .iter()
                    .enumerate()
                    .map(|(i, f)| {
                        format!(
                            "{}: {}",
                            self.side_ident(&f.name, dep),
                            self.conv(&f.ty, &format!("f{i}"), dep, 0)
                        )
                    })
                    .collect();
                format!("{path} {{ {} }}", items.join(", "))
            }
        }
    }

    /// A pattern binding the fields of `path` to `f0`, `f1`...
    fn destructure(&self, path: &str, fields: &Fields, dep: &str) -> String {
        match fields {
            Fields::Unit => path.to_owned(),
            Fields::Tuple { .. } => format!("{path}({})", binders(fields).join(", ")),
            Fields::Named { fields } => {
                let items: Vec<String> = fields
                    .iter()
                    .enumerate()
                    .map(|(i, f)| format!("{}: f{i}", self.side_ident(&f.name, dep)))
                    .collect();
                format!("{path} {{ {} }}", items.join(", "))
            }
        }
    }
}

/// `Replay` for the mirror `name`: its fields in order, after the index of the variant.
fn replay_impl(name: &str, shape: &Shape) -> String {
    let save = |f: &Fields| -> String {
        binders(f)
            .iter()
            .map(|b| format!(" Replay::save({b}, out);"))
            .collect()
    };
    let load = |f: &Fields| vec!["Replay::load(words)?"; f.types().len()].join(", ");
    let (save, load) = match shape {
        Shape::Struct { fields } => (
            format!(
                "let {name}({}) = self;{}",
                binders(fields).join(", "),
                save(fields)
            ),
            format!("Some({name}({}))", load(fields)),
        ),
        Shape::Enum { variants } => {
            let mut saves = String::new();
            let mut loads = String::new();
            for (i, v) in variants.iter().enumerate() {
                let _ = write!(
                    saves,
                    "\n            {name}::V{i}({}) => {{ support::save_index({i}, out);{} }}",
                    binders(&v.fields).join(", "),
                    save(&v.fields)
                );
                let _ = write!(
                    loads,
                    "\n            {i} => Some({name}::V{i}({})),",
                    load(&v.fields)
                );
            }
            (
                format!("match self {{ {saves} }}"),
                format!("match support::load_index(words)? {{ {loads}\n            _ => None }}"),
            )
        }
    };
    format!(
        "impl Replay for {name} {{\n    fn save(&self, out: &mut String) {{\n        {save}\n    }}\n    \
         fn load(words: &mut support::Words<'_>) -> Option<Self> {{\n        {load}\n    }}\n}}\n"
    )
}

/// Whether the harness builds and reads values of `def` through serde: it cannot do it field by
/// field (the fallback, SPEC.md §5.4).
fn via_serde(def: &UserType) -> bool {
    !def.public
}

/// The `support::json_fields` call for a struct (`variant` is `None`) or a variant whose fields
/// are bound to `f0`, `f1`..., with the names serde reads when `support::serde_mode()` is on.
fn json_call(variant: Option<&Variant>, fields: &Fields) -> String {
    let call = |serde: bool| {
        let name = variant.map_or_else(
            || "None".to_owned(),
            |v| {
                format!(
                    "Some({:?})",
                    name_as(&v.name, v.serde_name.as_deref(), serde)
                )
            },
        );
        let names: Vec<String> = match fields {
            Fields::Named { fields } => fields
                .iter()
                .map(|f| name_as(&f.name, f.serde_name.as_deref(), serde))
                .collect(),
            _ => (0..fields.types().len()).map(|i| i.to_string()).collect(),
        };
        let items: Vec<String> = fields
            .types()
            .iter()
            .zip(names)
            .enumerate()
            .map(|(i, (ty, n))| {
                // Mirrors hold maps of the crate's types as vectors of pairs.
                let map =
                    matches!(ty, Ty::HashMap { .. } | Ty::BTreeMap { .. }) && Types::has_user(ty);
                if map {
                    format!("({n:?}, &support::AsMap(f{i}) as &dyn Json)")
                } else {
                    format!("({n:?}, f{i} as &dyn Json)")
                }
            })
            .collect();
        format!(
            "support::json_fields(out, {name}, {}, &[{}])",
            style(fields),
            items.join(", ")
        )
    };
    let (plain, serde) = (call(false), call(true));
    if plain == serde {
        plain
    } else {
        format!("if support::serde_mode() {{ {serde} }} else {{ {plain} }}")
    }
}

/// A field or variant name as `Debug` shows it, or as serde reads it.
fn name_as(name: &str, serde_name: Option<&str>, serde: bool) -> String {
    match serde_name {
        Some(renamed) if serde => renamed.to_owned(),
        _ => display(name),
    }
}

/// `f0`, `f1`... for each field.
fn binders(fields: &Fields) -> Vec<String> {
    (0..fields.types().len()).map(|i| format!("f{i}")).collect()
}

/// `&[("a", f0 as &dyn Observe), ...]`'s items, for the trait `trait_name`.
fn field_list(fields: &Fields, trait_name: &str) -> String {
    let names: Vec<String> = match fields {
        Fields::Named { fields } => fields.iter().map(|f| display(&f.name)).collect(),
        _ => (0..fields.types().len()).map(|i| i.to_string()).collect(),
    };
    names
        .iter()
        .enumerate()
        .map(|(i, n)| format!("({n:?}, f{i} as &dyn {trait_name})"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn style(fields: &Fields) -> &'static str {
    match fields {
        Fields::Unit => "Style::Unit",
        Fields::Tuple { .. } => "Style::Tuple",
        Fields::Named { .. } => "Style::Named",
    }
}

/// A name as `Debug` and serde show it: without `r#`.
fn display(name: &str) -> String {
    name.strip_prefix("r#").unwrap_or(name).to_owned()
}

/// A strategy for a tuple of `strategies`, and the pattern that binds its value to `f0`,
/// `f1`... Tuples longer than proptest supports are nested.
pub(crate) fn tuple_strategy(strategies: Vec<String>) -> (String, String) {
    let names: Vec<String> = (0..strategies.len()).map(|i| format!("f{i}")).collect();
    nest(strategies, names)
}

fn nest(strategies: Vec<String>, names: Vec<String>) -> (String, String) {
    if strategies.len() <= MAX_TUPLE {
        return (tuple(strategies), tuple(names));
    }
    let mut groups_s = Vec::new();
    let mut groups_n = Vec::new();
    let chunk = strategies.len().div_ceil(MAX_TUPLE);
    for (s, n) in strategies.chunks(chunk).zip(names.chunks(chunk)) {
        let (s, n) = nest(s.to_vec(), n.to_vec());
        groups_s.push(s);
        groups_n.push(n);
    }
    nest(groups_s, groups_n)
}
