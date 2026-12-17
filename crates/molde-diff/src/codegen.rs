//! Writes the harness crate (SPEC.md §5.4): a binary that depends on the original and on every
//! rebuild through Cargo dependency renames, with one entry point per target function.
//!
//! The harness directory holds everything it builds from, so that it can be copied into a
//! sandbox as it is:
//!
//! ```text
//! harness/
//! ├── Cargo.toml       # orig = { path = "crates/orig", package = "molde-orig" }, r00 = ...
//! ├── src/main.rs      # generated
//! ├── src/support.rs   # harness/support.rs, verbatim
//! └── crates/orig, crates/r00, ...
//! ```

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use molde_extract::{Dictionary, FnSignature, RenameMap, Ty, UserType};

use crate::types::{MAX_DEPTH, Types, unsupported_types};
use crate::{DiffError, io};

/// The support code every harness gets.
pub const SUPPORT: &str = include_str!("../harness/support.rs");
/// The support code of harnesses that build some of the crate's types through serde.
pub const SERDE_SUPPORT: &str = include_str!("../harness/serde_support.rs");
/// The proptest release the harness uses (ADR-002).
pub const PROPTEST_VERSION: &str = "1.12.0";
/// The dependency name of the original crate in the harness.
pub const ORIG: &str = "orig";
/// The dependency name of the mutant crate (the calibration's), which has the original's names.
pub const MUTANT: &str = "mutant";
/// The harness package and binary name.
pub const HARNESS_NAME: &str = "molde-harness";

/// A function the harness exercises.
#[derive(Debug, Clone, PartialEq)]
pub struct HarnessTarget {
    /// Its path with the original names, such as `crate::stats::median`.
    pub path: String,
    /// How the original crate's users name it (`crate::...`).
    pub orig_path: String,
    /// How a rebuild's users name it: different when the run is obfuscated.
    pub rebuild_path: String,
    pub signature: FnSignature,
    /// How its results are compared (`[diff.normalize]`).
    pub normalize: Normalize,
    /// Its mutants in the mutant crate, for the calibration: each is an entry `mNNN`.
    pub mutants: Vec<u32>,
}

/// The harness's name for mutant `id`: `m007`.
pub fn mutant_id(id: u32) -> String {
    format!("m{id:03}")
}

/// How to compare a function's results (SPEC.md §5.4.3): `[diff.normalize."<path>"]`. The
/// default compares canonical text, and panics by the fact alone.
#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Normalize {
    /// Floats agree when at most this many ULPs apart, in their own width.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub float_ulps: Option<u32>,
    /// Floats agree when at most this far apart.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub float_epsilon: Option<f64>,
    /// Lists (vectors, slices, arrays) agree when they hold the same items in any order.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unordered: bool,
    /// Two `Err`s agree when they are the same enum variant, whatever it holds.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub err_variant_only: bool,
    /// Two panics agree only with the same message.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub compare_panic_messages: bool,
}

impl Normalize {
    /// Whether this is the default comparison.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The harness's `support::Norm` for it, as Rust code.
    fn code(&self) -> String {
        let option =
            |v: Option<String>| v.map_or_else(|| "None".to_owned(), |v| format!("Some({v})"));
        format!(
            "support::Norm {{ float_ulps: {}, float_epsilon: {}, unordered: {}, \
             err_variant_only: {}, compare_panic_messages: {} }}",
            option(self.float_ulps.map(|u| u.to_string())),
            option(self.float_epsilon.map(|e| format!("{e:?}_f64"))),
            self.unordered,
            self.err_variant_only,
            self.compare_panic_messages
        )
    }
}

/// Bounds on generated values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sizes {
    pub max_collection_len: usize,
    pub max_string_len: usize,
}

/// Everything a harness is made from.
#[derive(Debug, Clone)]
pub struct HarnessSpec<'a> {
    /// The original crate.
    pub original: &'a Path,
    /// Each rebuild's id (`r00`) and directory.
    pub rebuilds: Vec<(String, &'a Path)>,
    pub targets: Vec<HarnessTarget>,
    /// The crate's types (`extract.json`'s `types`).
    pub types: &'a [UserType],
    /// How the rebuilds name things, when the run is obfuscated.
    pub renames: Option<&'a RenameMap>,
    pub sizes: Sizes,
    /// The mutant crate, whose mutants the targets list (calibration only).
    pub mutant: Option<&'a Path>,
    /// The original's literals, which some generated strings and integers are made of.
    pub dictionary: &'a Dictionary,
}

/// Why a target's types are beyond the harness for now. `None` when it can be exercised.
/// `types` are the crate's types, from `extract.json`; `obfuscated`, whether the rebuilds have
/// other names than the original.
pub fn unsupported(
    signature: &FnSignature,
    types: &[UserType],
    obfuscated: bool,
) -> Option<String> {
    let all = signature
        .inputs
        .iter()
        .map(|p| &p.ty)
        .chain([&signature.output]);
    if let Some(reason) = unsupported_types(all, types, obfuscated) {
        return Some(reason);
    }
    let nested_ref = |t: &Ty| match t {
        Ty::Ref { to } => to.any(&|inner| matches!(inner, Ty::Ref { .. })),
        other => other.any(&|inner| matches!(inner, Ty::Ref { .. })),
    };
    if signature.inputs.iter().any(|p| nested_ref(&p.ty)) {
        return Some("an argument has a reference inside another type".into());
    }
    None
}

/// Writes the harness for `spec` into `out`, which must not exist or be empty.
pub fn generate(spec: &HarnessSpec<'_>, out: &Path) -> Result<(), DiffError> {
    if out.exists() && fs::read_dir(out).map_err(|e| io(out, e))?.next().is_some() {
        return Err(DiffError::NotEmpty(out.to_owned()));
    }
    let crates = out.join("crates");
    let mut deps = Vec::new();
    for (id, dir) in std::iter::once((ORIG, spec.original))
        .chain(spec.rebuilds.iter().map(|(id, dir)| (id.as_str(), *dir)))
        .chain(spec.mutant.map(|dir| (MUTANT, dir)))
    {
        copy_crate(dir, &crates.join(id))?;
        deps.push((id.to_owned(), adopt(&crates.join(id), id)?));
    }
    let serde = used_types(&spec.targets, spec.types, spec.renames).serde_features();
    write(&out.join("Cargo.toml"), &manifest(&deps, serde.as_ref()))?;
    write(&out.join("src/support.rs"), SUPPORT)?;
    if serde.is_some() {
        write(&out.join("src/serde_support.rs"), SERDE_SUPPORT)?;
    }
    let mut ids: Vec<&str> = spec.rebuilds.iter().map(|(id, _)| id.as_str()).collect();
    if spec.mutant.is_some() {
        ids.push(MUTANT);
    }
    write(
        &out.join("src/main.rs"),
        &main_rs(
            &spec.targets,
            &ids,
            spec.sizes,
            spec.types,
            spec.renames,
            spec.dictionary,
        ),
    )
}

/// The harness's manifest. With `serde`, some of the crate's types are built through serde: the
/// harness depends on serde and serde_json, and turns these features of the crate on.
fn manifest(deps: &[(String, String)], serde: Option<&BTreeSet<String>>) -> String {
    let mut text = format!(
        "[package]
name = \"{HARNESS_NAME}\"
version = \"0.0.0\"
edition = \"2021\"
publish = false

# Built on its own, wherever it is.
[workspace]

[dependencies]
proptest = {{ version = \"={PROPTEST_VERSION}\", default-features = false, features = [\"std\"] }}
"
    );
    let mut features = String::new();
    if let Some(serde) = serde {
        text.push_str("serde = \"1\"\nserde_json = \"1\"\n");
        if !serde.is_empty() {
            let list: Vec<String> = serde.iter().map(|f| toml_string(f)).collect();
            features = format!(", features = [{}]", list.join(", "));
        }
    }
    for (name, package) in deps {
        let _ = writeln!(
            text,
            "{name} = {{ path = \"crates/{name}\", package = {}{features} }}",
            toml_string(package)
        );
    }
    // The visible tests ran in the dev profile, with overflow checks and debug assertions: the
    // harness keeps both, and optimizes a little.
    text.push_str("\n[profile.dev]\nopt-level = 1\ndebug = false\n");
    text
}

fn toml_string(text: &str) -> String {
    format!("{text:?}")
}

/// The generated `main.rs`. `types` are the crate's types, `renames` how the rebuilds name
/// things, `dictionary` the original's literals.
pub fn main_rs(
    targets: &[HarnessTarget],
    rebuilds: &[&str],
    sizes: Sizes,
    types: &[UserType],
    renames: Option<&RenameMap>,
    dictionary: &Dictionary,
) -> String {
    let types = used_types(targets, types, renames);
    let mut out = String::from(
        "// Generated by molde. Do not edit: `molde diff` writes it again.\n\
         #![allow(unused)]\n\n\
         mod support;\n",
    );
    if types.serde_features().is_some() {
        out.push_str("mod serde_support;\n");
    }
    out.push_str(
        "\nuse proptest::prelude::*;\n\
         use support::{Obs, Run};\n\n",
    );
    let strings: Vec<String> = dictionary
        .strings
        .iter()
        .map(|s| format!("{s:?}"))
        .collect();
    let ints: Vec<String> = dictionary.ints.iter().map(i128::to_string).collect();
    let _ = writeln!(
        out,
        "/// The original's literals.\n\
         static STRINGS: &[&str] = &[{}];\n\
         static INTS: &[i128] = &[{}];\n",
        strings.join(", "),
        ints.join(", ")
    );
    let entries: Vec<String> = (0..targets.len()).map(|i| format!("t{i}")).collect();
    let _ = writeln!(
        out,
        "fn main() {{\n    support::set_dictionary(STRINGS, INTS);\n    support::main(&[{}]);\n}}\n",
        entries.join(", ")
    );
    for (i, target) in targets.iter().enumerate() {
        out.push_str(&entry(i, target, rebuilds, sizes, &types));
    }
    out.push_str(&types.items(rebuilds, sizes));
    out
}

/// The crate's types that the signatures of `targets` reach.
fn used_types<'a>(
    targets: &'a [HarnessTarget],
    types: &'a [UserType],
    renames: Option<&'a RenameMap>,
) -> Types<'a> {
    let used = targets.iter().flat_map(|t| {
        t.signature
            .inputs
            .iter()
            .map(|p| &p.ty)
            .chain([&t.signature.output])
    });
    Types::new(used, types, renames)
}

fn entry(
    i: usize,
    target: &HarnessTarget,
    rebuilds: &[&str],
    sizes: Sizes,
    types: &Types<'_>,
) -> String {
    let inputs = &target.signature.inputs;
    let input_ty = tuple(inputs.iter().map(|p| types.mirror(&p.ty)).collect());
    let strategy = if inputs.is_empty() {
        "Just(())".to_owned()
    } else {
        tuple(
            inputs
                .iter()
                .map(|p| types.strategy(&p.ty, sizes))
                .collect(),
        )
    };
    let names = tuple((0..inputs.len()).map(|k| format!("a{k}")).collect());
    let args: Vec<String> = inputs
        .iter()
        .enumerate()
        .map(|(k, p)| match p.ty {
            Ty::Ref { .. } => format!("&a{k}"),
            _ => format!("a{k}"),
        })
        .collect();
    let args = args.join(", ");
    let call = |dep: &str, path: &str, mutant: Option<u32>| {
        // Each side builds its own values of the crate's types from the mirrors.
        let mut build = String::new();
        for (k, p) in inputs.iter().enumerate() {
            let arg = format!("a{k}");
            let converted = types.conv(&p.ty, &arg, dep, 0);
            if converted != arg {
                let _ = write!(build, "\n                let {arg} = {converted};");
            }
        }
        let switch = mutant.map_or_else(String::new, |id| {
            format!("\n            {MUTANT}::__molde_mutants::set({id});")
        });
        format!(
            "|x: &In| {{{switch}\n            let x = x.clone();\n            run.call(move || {{\n                \
             let {names} = x;{build}\n                support::Observe::observe(&{}({args}))\n            }})\n        }}",
            rust_path(dep, path)
        )
    };
    let mut text = format!(
        "// {}\nfn t{i}(rebuild: &str, run: &Run) -> Option<String> {{\n    \
         type In = {input_ty};\n    let depth: u32 = {MAX_DEPTH};\n    let strategy = {strategy};\n    let call_orig = {};\n    \
         let call_rebuild: Box<dyn Fn(&In) -> Obs + '_> = match rebuild {{\n",
        target.path,
        call(ORIG, &target.orig_path, None),
    );
    for id in rebuilds {
        // The mutant crate has the original's names; with no mutant on, it is the original.
        let path = if *id == MUTANT {
            &target.orig_path
        } else {
            &target.rebuild_path
        };
        let _ = writeln!(
            text,
            "        \"{id}\" => Box::new({}),",
            call(id, path, None)
        );
    }
    for &mutant in &target.mutants {
        let _ = writeln!(
            text,
            "        \"{}\" => Box::new({}),",
            mutant_id(mutant),
            call(MUTANT, &target.orig_path, Some(mutant))
        );
    }
    let _ = write!(
        text,
        "        _ => return None,\n    }};\n    \
         Some(run.pair(strategy, call_orig, call_rebuild, {}))\n}}\n\n",
        target.normalize.code()
    );
    text
}

/// `crate::a::f` as the dependency `dep` names it: `dep::a::f`.
pub(crate) fn rust_path(dep: &str, path: &str) -> String {
    let rest = path.strip_prefix("crate::").unwrap_or(path);
    format!("{dep}::{rest}")
}

/// A tuple type or expression: `()`, `(a,)`, `(a, b)`.
pub(crate) fn tuple(items: Vec<String>) -> String {
    match items.len() {
        0 => "()".into(),
        1 => format!("({},)", items[0]),
        _ => format!("({})", items.join(", ")),
    }
}

/// The owned type the harness generates for an argument of type `ty`, made of standard types.
pub fn owned(ty: &Ty) -> String {
    Types::none().mirror(ty)
}

/// A proptest strategy for the owned form of `ty`, made of standard types (ADR-002).
pub fn strategy(ty: &Ty, sizes: Sizes) -> String {
    Types::none().strategy(ty, sizes)
}

/// Makes a copied crate a member of the harness: a package name of its own (Cargo refuses two
/// packages with the same name and version in one dependency graph, even from different paths),
/// the library name it had, and no `[workspace]` of its own. Returns the new package name.
fn adopt(dir: &Path, id: &str) -> Result<String, DiffError> {
    let path = dir.join("Cargo.toml");
    let text = fs::read_to_string(&path).map_err(|e| io(&path, e))?;
    let bad = |message: &str| DiffError::Manifest {
        path: path.clone(),
        message: message.to_owned(),
    };
    let mut manifest: toml::Table = text
        .parse()
        .map_err(|e: toml::de::Error| bad(&e.to_string()))?;
    let package = manifest
        .get_mut("package")
        .and_then(toml::Value::as_table_mut)
        .ok_or_else(|| bad("no [package]"))?;
    let name = package
        .get("name")
        .and_then(toml::Value::as_str)
        .ok_or_else(|| bad("no package name"))?
        .to_owned();
    let new_name = format!("molde-{id}");
    package.insert("name".into(), toml::Value::String(new_name.clone()));
    let lib = manifest
        .entry("lib")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()));
    if let toml::Value::Table(lib) = lib {
        lib.entry("name")
            .or_insert_with(|| toml::Value::String(name.replace('-', "_")));
    }
    manifest.remove("workspace");
    let text = toml::to_string(&manifest).map_err(|e| bad(&e.to_string()))?;
    fs::write(&path, text).map_err(|e| io(&path, e))?;
    let _ = fs::remove_file(dir.join("Cargo.lock"));
    Ok(new_name)
}

/// Copies a crate's files, without its build output.
pub fn copy_crate(from: &Path, to: &Path) -> Result<(), DiffError> {
    fs::create_dir_all(to).map_err(|e| io(to, e))?;
    for entry in fs::read_dir(from).map_err(|e| io(from, e))? {
        let entry = entry.map_err(|e| io(from, e))?;
        let name = entry.file_name();
        if name == "target" || name == ".git" {
            continue;
        }
        let kind = entry.file_type().map_err(|e| io(&entry.path(), e))?;
        let dest = to.join(&name);
        if kind.is_dir() {
            copy_crate(&entry.path(), &dest)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), &dest).map_err(|e| io(&entry.path(), e))?;
        }
    }
    Ok(())
}

fn write(path: &Path, text: &str) -> Result<(), DiffError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| io(parent, e))?;
    }
    fs::write(path, text).map_err(|e| io(path, e))
}

#[cfg(test)]
mod tests {
    use molde_extract::{Param, RenameMap, UserType};

    use super::*;

    const SIZES: Sizes = Sizes {
        max_collection_len: 8,
        max_string_len: 16,
    };

    fn ty(json: &str) -> Ty {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn types_become_owned_values_and_strategies() {
        let slice = ty(r#"{"kind":"ref","to":{"kind":"slice","of":{"kind":"prim","name":"f64"}}}"#);
        assert_eq!(owned(&slice), "Vec<f64>");
        assert_eq!(
            strategy(&slice, SIZES),
            "proptest::collection::vec(support::float_f64(), 0..=8)"
        );
        let text = ty(r#"{"kind":"ref","to":{"kind":"str"}}"#);
        assert_eq!(owned(&text), "String");
        assert_eq!(strategy(&text, SIZES), "support::string(16)");
        let map = ty(
            r#"{"kind":"hash_map","key":{"kind":"string"},"value":{"kind":"array","of":{"kind":"prim","name":"u8"},"len":2}}"#,
        );
        assert_eq!(owned(&map), "std::collections::HashMap<String, [u8; 2]>");
        assert_eq!(
            strategy(&map, SIZES),
            "proptest::collection::hash_map(support::string(16), proptest::array::uniform::<_, 2>(support::int_u8()), 0..=8)"
        );
        let one = ty(r#"{"kind":"tuple","items":[{"kind":"unit"}]}"#);
        assert_eq!(owned(&one), "((),)");
    }

    #[test]
    fn entry_points_call_both_sides_with_the_same_input() {
        let target = HarnessTarget {
            path: "crate::text::slugify".into(),
            orig_path: "crate::slugify".into(),
            rebuild_path: "crate::f1".into(),
            signature: FnSignature {
                inputs: vec![
                    Param {
                        name: "s".into(),
                        ty: ty(r#"{"kind":"ref","to":{"kind":"str"}}"#),
                    },
                    Param {
                        name: "n".into(),
                        ty: ty(r#"{"kind":"prim","name":"usize"}"#),
                    },
                ],
                output: Ty::String,
            },
            normalize: Normalize {
                float_epsilon: Some(1e-9),
                unordered: true,
                ..Normalize::default()
            },
            mutants: vec![3, 12],
        };
        let main = main_rs(
            &[target],
            &["r00", "r01", MUTANT],
            SIZES,
            &[],
            None,
            &Dictionary {
                strings: vec!["a\"b".into()],
                ints: vec![-3, 7],
            },
        );
        assert!(
            main.contains(
                "\"m012\" => Box::new(|x: &In| {\n            mutant::__molde_mutants::set(12);"
            ),
            "{main}"
        );
        assert!(
            main.contains("support::Observe::observe(&mutant::slugify(&a0, a1))"),
            "{main}"
        );
        assert!(
            main.contains(
                "run.pair(strategy, call_orig, call_rebuild, support::Norm { float_ulps: None, \
                 float_epsilon: Some(1e-9_f64), unordered: true, err_variant_only: false, \
                 compare_panic_messages: false })"
            ),
            "{main}"
        );
        assert!(main.contains("support::main(&[t0]);"), "{main}");
        assert!(
            main.contains("static STRINGS: &[&str] = &[\"a\\\"b\"];"),
            "{main}"
        );
        assert!(main.contains("static INTS: &[i128] = &[-3, 7];"), "{main}");
        assert!(main.contains("type In = (String, usize);"), "{main}");
        assert!(
            main.contains("let strategy = (support::string(16), support::int_usize());"),
            "{main}"
        );
        assert!(
            main.contains("support::Observe::observe(&orig::slugify(&a0, a1))"),
            "{main}"
        );
        assert!(main.contains("\"r01\" => Box::new("), "{main}");
        assert!(
            main.contains("support::Observe::observe(&r01::f1(&a0, a1))"),
            "{main}"
        );
    }

    fn user_type(json: &str) -> UserType {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn crate_types_need_a_public_definition() {
        let user = FnSignature {
            inputs: Vec::new(),
            output: ty(r#"{"kind":"option","of":{"kind":"user","path":"crate::E"}}"#),
        };
        let reason = unsupported(&user, &[], false).unwrap();
        assert!(reason.contains("no definition of `crate::E`"), "{reason}");
        let public = user_type(
            r#"{"path":"crate::E","name":"E","public":true,"serde":false,
                "shape":{"kind":"enum","variants":[{"name":"A","fields":{"style":"unit"}}]}}"#,
        );
        assert_eq!(
            unsupported(&user, std::slice::from_ref(&public), false),
            None
        );
        let private = UserType {
            public: false,
            ..public.clone()
        };
        let reason = unsupported(&user, std::slice::from_ref(&private), false).unwrap();
        assert!(reason.contains("private fields"), "{reason}");
        let serde = UserType {
            serde: true,
            ..private
        };
        assert_eq!(
            unsupported(&user, std::slice::from_ref(&serde), false),
            None
        );
        let reason = unsupported(&user, &[serde], true).unwrap();
        assert!(reason.contains("obfuscated"), "{reason}");
        let unmodeled = UserType {
            shape: None,
            shape_error: Some("cannot model `fn()`".into()),
            ..public
        };
        let reason = unsupported(&user, &[unmodeled], false).unwrap();
        assert!(reason.contains("cannot model `fn()`"), "{reason}");
        let nested = FnSignature {
            inputs: vec![Param {
                name: "v".into(),
                ty: ty(r#"{"kind":"vec","of":{"kind":"ref","to":{"kind":"str"}}}"#),
            }],
            output: Ty::Unit,
        };
        assert!(
            unsupported(&nested, &[], false)
                .unwrap()
                .contains("reference")
        );
        let plain = FnSignature {
            inputs: vec![Param {
                name: "s".into(),
                ty: ty(r#"{"kind":"ref","to":{"kind":"str"}}"#),
            }],
            output: ty(r#"{"kind":"option","of":{"kind":"ref","to":{"kind":"str"}}}"#),
        };
        assert_eq!(unsupported(&plain, &[], false), None);
    }

    #[test]
    fn crate_types_get_mirrors_conversions_and_observers() {
        let types = [
            user_type(
                r#"{"path":"crate::geo::Point","name":"Point","public":true,"serde":false,
                    "shape":{"kind":"struct","fields":{"style":"tuple","types":[
                        {"kind":"prim","name":"i32"},{"kind":"prim","name":"i32"}]}}}"#,
            ),
            user_type(
                r#"{"path":"crate::geo::Shape","name":"Shape","public":true,"serde":false,
                    "shape":{"kind":"enum","variants":[
                        {"name":"Dot","fields":{"style":"unit"}},
                        {"name":"Poly","fields":{"style":"named","fields":[
                            {"name":"points","ty":{"kind":"vec","of":{"kind":"user","path":"crate::geo::Point"}}}]}}]}}"#,
            ),
        ];
        let target = HarnessTarget {
            path: "crate::geo::area".into(),
            orig_path: "crate::geo::area".into(),
            rebuild_path: "crate::m1::f1".into(),
            signature: FnSignature {
                inputs: vec![Param {
                    name: "s".into(),
                    ty: ty(r#"{"kind":"ref","to":{"kind":"user","path":"crate::geo::Shape"}}"#),
                }],
                output: ty(r#"{"kind":"vec","of":{"kind":"user","path":"crate::geo::Point"}}"#),
            },
            normalize: Normalize::default(),
            mutants: Vec::new(),
        };
        let renames = RenameMap {
            crate_name: "geo".into(),
            new_crate_name: "target_crate".into(),
            idents: [
                ("geo", "m1"),
                ("Shape", "Type1"),
                ("Point", "Type2"),
                ("Poly", "Variant1"),
                ("points", "field_1"),
            ]
            .into_iter()
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
            .collect(),
            files: Default::default(),
        };
        let main = main_rs(
            &[target],
            &["r00"],
            SIZES,
            &types,
            Some(&renames),
            &Dictionary::default(),
        );
        // Mirrors in the order of extract.json, their strategies bounded in depth.
        assert!(main.contains("type In = (U1,);"), "{main}");
        assert!(main.contains("struct U0(i32, i32);"), "{main}");
        assert!(main.contains("enum U1 { V0(), V1(Vec<U0>) }"), "{main}");
        assert!(
            main.contains("if depth == 0 { Just(Vec::new()).boxed() }"),
            "{main}"
        );
        // Each side builds its own value, with its own names.
        assert!(main.contains("let a0 = orig_u1(a0);"), "{main}");
        assert!(main.contains("let a0 = r00_u1(a0);"), "{main}");
        assert!(
            main.contains("U1::V1(f0) => orig::geo::Shape::Poly { points: f0.into_iter().map(|v0| orig_u0(v0)).collect::<Vec<_>>() },"),
            "{main}"
        );
        assert!(
            main.contains("U1::V1(f0) => r00::m1::Type1::Variant1 { field_1: f0.into_iter().map(|v0| r00_u0(v0)).collect::<Vec<_>>() },"),
            "{main}"
        );
        // Observed with the original names on both sides.
        assert!(main.contains("impl Observe for r00::m1::Type2 {"), "{main}");
        assert!(
            main.contains("r00::m1::Type1::Variant1 { field_1: f0 } => support::observe_fields(\"Poly\", true, Style::Named, &[(\"points\", f0 as &dyn Observe)]),"),
            "{main}"
        );
    }
}
