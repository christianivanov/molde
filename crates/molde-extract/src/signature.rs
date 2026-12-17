//! A target's signature as the harness needs it (SPEC.md §5.4): the types of its arguments and
//! of its result, with aliases expanded, standard types told apart from the crate's own types,
//! and the crate's types named by their public paths.
//!
//! Written into `extract.json` for every eligible target, so that `molde diff` does not parse the
//! crate again, with the definitions of the crate's types these signatures use ([`UserType`]).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use syn::{FnArg, Pat, PathArguments, ReturnType, Type, TypePath, Visibility};

use crate::attrs::{
    SerdeDerive, apply_rename_rule, is_non_exhaustive, serde_derive, serde_rename,
    serde_rename_all, serde_rename_all_fields,
};
use crate::eligibility::{MAX_ALIAS_DEPTH, expand_alias, tokens_to_string, type_arguments};
use crate::index::{Index, TypeDefKind};
use crate::select::Target;
use crate::source::CrateSource;

/// The arguments and the result of a target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FnSignature {
    pub inputs: Vec<Param>,
    pub output: Ty,
}

/// One argument.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Param {
    /// Its pattern, usually its name.
    pub name: String,
    pub ty: Ty,
}

/// A type of an eligible signature (SPEC.md §5.1.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Ty {
    /// `bool`, `char`, an integer or a float, by name.
    Prim {
        name: String,
    },
    Unit,
    String,
    /// `str`: only behind a reference.
    Str,
    /// `[T]`: only behind a reference.
    Slice {
        of: Box<Ty>,
    },
    /// A shared reference.
    Ref {
        to: Box<Ty>,
    },
    Vec {
        of: Box<Ty>,
    },
    Option {
        of: Box<Ty>,
    },
    Result {
        ok: Box<Ty>,
        err: Box<Ty>,
    },
    Tuple {
        items: Vec<Ty>,
    },
    Array {
        of: Box<Ty>,
        len: usize,
    },
    HashMap {
        key: Box<Ty>,
        value: Box<Ty>,
    },
    BTreeMap {
        key: Box<Ty>,
        value: Box<Ty>,
    },
    HashSet {
        of: Box<Ty>,
    },
    BTreeSet {
        of: Box<Ty>,
    },
    /// A struct or enum of the crate, by its public path (`crate::error::ParseError`).
    User {
        path: String,
    },
}

/// A struct or enum of the crate that an eligible signature uses, directly or inside another
/// type of the crate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserType {
    /// Its public path, as [`Ty::User`] names it.
    pub path: String,
    /// Its name where it is declared.
    pub name: String,
    /// Whether code outside the crate can build every value of it and read all of it: every
    /// field public, and no `#[non_exhaustive]`.
    pub public: bool,
    /// Whether it derives `Serialize` and `Deserialize`, always or with a feature.
    pub serde: bool,
    /// The Cargo feature that serde's derives need (`cfg_attr(feature = "serde", ...)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serde_feature: Option<String>,
    /// Its fields, when they can be modeled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape: Option<Shape>,
    /// Why its fields cannot be modeled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape_error: Option<String>,
}

/// The fields of a struct, or the variants of an enum.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Shape {
    Struct { fields: Fields },
    Enum { variants: Vec<Variant> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Variant {
    pub name: String,
    /// The name serde reads, when it is not `name` (`rename`, `rename_all`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serde_name: Option<String>,
    pub fields: Fields,
}

/// The fields of a struct or of a variant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "style", rename_all = "snake_case")]
pub enum Fields {
    Unit,
    Tuple { types: Vec<Ty> },
    Named { fields: Vec<Field> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Field {
    pub name: String,
    /// The name serde reads, when it is not `name` (`rename`, `rename_all`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serde_name: Option<String>,
    pub ty: Ty,
}

impl Fields {
    /// The types of the fields, in order.
    pub fn types(&self) -> Vec<&Ty> {
        match self {
            Fields::Unit => Vec::new(),
            Fields::Tuple { types } => types.iter().collect(),
            Fields::Named { fields } => fields.iter().map(|f| &f.ty).collect(),
        }
    }
}

impl Shape {
    /// The types of every field, of every variant.
    pub fn field_types(&self) -> Vec<&Ty> {
        match self {
            Shape::Struct { fields } => fields.types(),
            Shape::Enum { variants } => variants.iter().flat_map(|v| v.fields.types()).collect(),
        }
    }
}

impl Ty {
    /// Calls `f` on this type and on every type inside it.
    pub fn walk(&self, f: &mut impl FnMut(&Ty)) {
        f(self);
        match self {
            Ty::Prim { .. } | Ty::Unit | Ty::String | Ty::Str | Ty::User { .. } => {}
            Ty::Slice { of }
            | Ty::Ref { to: of }
            | Ty::Vec { of }
            | Ty::Option { of }
            | Ty::Array { of, .. }
            | Ty::HashSet { of }
            | Ty::BTreeSet { of } => of.walk(f),
            Ty::Result { ok: a, err: b }
            | Ty::HashMap { key: a, value: b }
            | Ty::BTreeMap { key: a, value: b } => {
                a.walk(f);
                b.walk(f);
            }
            Ty::Tuple { items } => items.iter().for_each(|t| t.walk(f)),
        }
    }

    /// The paths of the crate's types this type names, directly.
    pub fn user_paths(&self) -> BTreeSet<String> {
        let mut paths = BTreeSet::new();
        self.walk(&mut |t| {
            if let Ty::User { path } = t {
                paths.insert(path.clone());
            }
        });
        paths
    }

    /// Whether this type or a type inside it satisfies `f`.
    pub fn any(&self, f: &impl Fn(&Ty) -> bool) -> bool {
        if f(self) {
            return true;
        }
        match self {
            Ty::Prim { .. } | Ty::Unit | Ty::String | Ty::Str | Ty::User { .. } => false,
            Ty::Slice { of }
            | Ty::Ref { to: of }
            | Ty::Vec { of }
            | Ty::Option { of }
            | Ty::Array { of, .. }
            | Ty::HashSet { of }
            | Ty::BTreeSet { of } => of.any(f),
            Ty::Result { ok: a, err: b }
            | Ty::HashMap { key: a, value: b }
            | Ty::BTreeMap { key: a, value: b } => a.any(f) || b.any(f),
            Ty::Tuple { items } => items.iter().any(|t| t.any(f)),
        }
    }
}

/// The signature of an eligible function. `self_ty` is what `Self` means in it. An error says
/// why the type cannot be modeled even though it is eligible (an ambiguous name, an array length
/// that is not a literal).
pub(crate) fn signature(
    index: &Index<'_>,
    sig: &syn::Signature,
    self_ty: Option<&Type>,
) -> Result<FnSignature, String> {
    let model = Model { index, self_ty };
    let mut inputs = Vec::new();
    for input in &sig.inputs {
        let FnArg::Typed(arg) = input else {
            return Err("it takes `self`".into());
        };
        let name = match &*arg.pat {
            Pat::Ident(ident) => ident.ident.to_string(),
            other => tokens_to_string(other),
        };
        inputs.push(Param {
            name,
            ty: model.ty(&arg.ty, 0)?,
        });
    }
    let output = match &sig.output {
        ReturnType::Default => Ty::Unit,
        ReturnType::Type(_, ty) => model.ty(ty, 0)?,
    };
    Ok(FnSignature { inputs, output })
}

/// The definitions of the crate's types that the signatures of `targets` use, directly or through
/// the fields of other types, sorted by path.
pub fn user_types(source: &CrateSource, targets: &[Target]) -> Vec<UserType> {
    let index = Index::new(source);
    let by_path: BTreeMap<&str, usize> = (0..index.type_count())
        .filter_map(|i| index.type_public_path(i).map(|p| (p, i)))
        .collect();
    let mut todo: Vec<String> = targets
        .iter()
        .filter_map(|t| t.signature.as_ref()?.as_ref().ok())
        .flat_map(|sig| sig.inputs.iter().map(|p| &p.ty).chain([&sig.output]))
        .flat_map(Ty::user_paths)
        .collect();
    let mut done: BTreeMap<String, UserType> = BTreeMap::new();
    while let Some(path) = todo.pop() {
        if done.contains_key(&path) {
            continue;
        }
        // Signatures name types by public path, so the lookup only fails on a model bug.
        let Some(&i) = by_path.get(path.as_str()) else {
            continue;
        };
        let def = index.type_def(i);
        let ident = syn::Ident::new(&def.name, proc_macro2::Span::call_site());
        let self_ty: Type = syn::parse_quote!(#ident);
        let model = Model {
            index: &index,
            self_ty: Some(&self_ty),
        };
        let variants_rule = serde_rename_all(def.attrs());
        let (shape, public) = match def.kind {
            TypeDefKind::Struct(s) => (
                model
                    .fields(&s.fields, serde_rename_all(def.attrs()).as_deref())
                    .map(|fields| Shape::Struct { fields }),
                s.fields
                    .iter()
                    .all(|f| matches!(f.vis, Visibility::Public(_))),
            ),
            TypeDefKind::Enum(e) => (
                e.variants
                    .iter()
                    .map(|v| {
                        let name = v.ident.to_string();
                        let fields_rule = serde_rename_all(&v.attrs)
                            .or_else(|| serde_rename_all_fields(def.attrs()));
                        Ok(Variant {
                            serde_name: serde_name(&name, &v.attrs, variants_rule.as_deref(), true),
                            name,
                            fields: model.fields(&v.fields, fields_rule.as_deref())?,
                        })
                    })
                    .collect::<Result<_, String>>()
                    .map(|variants| Shape::Enum { variants }),
                e.variants.iter().all(|v| !is_non_exhaustive(&v.attrs)),
            ),
        };
        if let Ok(shape) = &shape {
            for ty in shape.field_types() {
                todo.extend(ty.user_paths());
            }
        }
        let (shape, shape_error) = match shape {
            Ok(shape) => (Some(shape), None),
            Err(error) => (None, Some(error)),
        };
        let serde = serde_derive(def.attrs());
        done.insert(
            path.clone(),
            UserType {
                path,
                name: def.name.clone(),
                public: public && !is_non_exhaustive(def.attrs()),
                serde: serde != SerdeDerive::No,
                serde_feature: match serde {
                    SerdeDerive::Feature(feature) => Some(feature),
                    _ => None,
                },
                shape,
                shape_error,
            },
        );
    }
    done.into_values().collect()
}

/// The name serde reads for the field or variant `name`, when it differs from `name` without
/// `r#`: its own `rename`, or the `rename_all` rule of its container.
fn serde_name(
    name: &str,
    attrs: &[syn::Attribute],
    rule: Option<&str>,
    is_variant: bool,
) -> Option<String> {
    let plain = name.strip_prefix("r#").unwrap_or(name);
    serde_rename(attrs)
        .or_else(|| apply_rename_rule(rule?, name, is_variant))
        .filter(|n| n != plain)
}

struct Model<'m, 'a> {
    index: &'m Index<'a>,
    self_ty: Option<&'m Type>,
}

impl Model<'_, '_> {
    /// The fields, with the names serde reads under the `rename_all` rule `rule`.
    fn fields(&self, fields: &syn::Fields, rule: Option<&str>) -> Result<Fields, String> {
        Ok(match fields {
            syn::Fields::Unit => Fields::Unit,
            syn::Fields::Unnamed(unnamed) => Fields::Tuple {
                types: unnamed
                    .unnamed
                    .iter()
                    .map(|f| self.ty(&f.ty, 0))
                    .collect::<Result<_, _>>()?,
            },
            syn::Fields::Named(named) => Fields::Named {
                fields: named
                    .named
                    .iter()
                    .map(|f| {
                        let name = f
                            .ident
                            .as_ref()
                            .map(ToString::to_string)
                            .unwrap_or_default();
                        Ok(Field {
                            serde_name: serde_name(&name, &f.attrs, rule, false),
                            name,
                            ty: self.ty(&f.ty, 0)?,
                        })
                    })
                    .collect::<Result<_, String>>()?,
            },
        })
    }

    fn ty(&self, ty: &Type, depth: u32) -> Result<Ty, String> {
        let unsupported = || Err(format!("cannot model `{}`", tokens_to_string(ty)));
        Ok(match ty {
            Type::Paren(p) => self.ty(&p.elem, depth)?,
            Type::Group(g) => self.ty(&g.elem, depth)?,
            Type::Reference(r) if r.mutability.is_none() => Ty::Ref {
                to: Box::new(self.ty(&r.elem, depth)?),
            },
            Type::Slice(s) => Ty::Slice {
                of: Box::new(self.ty(&s.elem, depth)?),
            },
            Type::Array(a) => {
                let len = match &a.len {
                    syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Int(n),
                        ..
                    }) => n.base10_parse::<usize>().map_err(|e| e.to_string())?,
                    _ => {
                        return Err(format!(
                            "the length of `{}` is not a literal",
                            tokens_to_string(ty)
                        ));
                    }
                };
                Ty::Array {
                    of: Box::new(self.ty(&a.elem, depth)?),
                    len,
                }
            }
            Type::Tuple(t) if t.elems.is_empty() => Ty::Unit,
            Type::Tuple(t) => Ty::Tuple {
                items: t
                    .elems
                    .iter()
                    .map(|e| self.ty(e, depth))
                    .collect::<Result<_, _>>()?,
            },
            Type::Path(p) => self.path(ty, p, depth)?,
            _ => return unsupported(),
        })
    }

    fn path(&self, ty: &Type, p: &TypePath, depth: u32) -> Result<Ty, String> {
        let shown = || tokens_to_string(ty);
        let segments = &p.path.segments;
        let Some(last) = segments.last() else {
            return Err(format!("cannot model `{}`", shown()));
        };
        let name = last.ident.to_string();
        let single = segments.len() == 1 && p.path.leading_colon.is_none();
        let std_qualified = p.path.leading_colon.is_some()
            || (segments.len() > 1
                && segments.first().is_some_and(|s| {
                    matches!(s.ident.to_string().as_str(), "std" | "core" | "alloc")
                }));
        if single && name == "Self" {
            return match self.self_ty {
                Some(self_ty) => Model {
                    index: self.index,
                    self_ty: None,
                }
                .ty(self_ty, depth),
                None => Err("`Self` outside an impl".into()),
            };
        }
        if !std_qualified {
            match self.index.aliases_named(&name) {
                [] => {}
                [alias] => {
                    if depth >= MAX_ALIAS_DEPTH {
                        return Err(format!("`{}` expands too deeply", shown()));
                    }
                    let expanded = expand_alias(alias, &last.arguments)
                        .ok_or_else(|| format!("cannot expand `{}`", shown()))?;
                    return self.ty(&expanded, depth + 1);
                }
                _ => return Err(format!("several type aliases are named `{name}`")),
            }
            match self.index.types_named(&name) {
                [] => {}
                [only] => {
                    let path = self
                        .index
                        .type_public_path(*only)
                        .ok_or_else(|| format!("`{name}` has no public path"))?;
                    return Ok(Ty::User {
                        path: path.to_owned(),
                    });
                }
                _ => return Err(format!("several types are named `{name}`")),
            }
        }
        let args = match &last.arguments {
            PathArguments::None => Vec::new(),
            arguments => type_arguments(arguments)
                .ok_or_else(|| format!("cannot model `{}`", shown()))?
                .into_iter()
                .map(|a| self.ty(a, depth))
                .collect::<Result<Vec<_>, _>>()?,
        };
        let mut args = args.into_iter().map(Box::new);
        let mut next = || {
            args.next()
                .ok_or_else(|| format!("`{}` lacks type arguments", shown()))
        };
        Ok(match name.as_str() {
            "str" => Ty::Str,
            "bool" | "char" | "f32" | "f64" | "i8" | "i16" | "i32" | "i64" | "i128" | "isize"
            | "u8" | "u16" | "u32" | "u64" | "u128" | "usize" => Ty::Prim { name },
            "String" => Ty::String,
            "Vec" => Ty::Vec { of: next()? },
            "Option" => Ty::Option { of: next()? },
            "Result" => Ty::Result {
                ok: next()?,
                err: next()?,
            },
            "HashMap" => Ty::HashMap {
                key: next()?,
                value: next()?,
            },
            "BTreeMap" => Ty::BTreeMap {
                key: next()?,
                value: next()?,
            },
            "HashSet" => Ty::HashSet { of: next()? },
            "BTreeSet" => Ty::BTreeSet { of: next()? },
            _ => return Err(format!("cannot model `{}`", shown())),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::CrateSource;

    fn model(lib: &str, function: &str) -> Result<FnSignature, String> {
        let source = CrateSource::from_files([("src/lib.rs", lib)]).unwrap();
        let index = Index::new(&source);
        let f: syn::ItemFn = syn::parse_str(function).unwrap();
        signature(&index, &f.sig, None)
    }

    fn json(sig: &FnSignature) -> String {
        serde_json::to_string(sig).unwrap()
    }

    #[test]
    fn std_types_are_modeled() {
        let sig = model(
            "",
            "fn f(s: &str, v: &[f64], m: std::collections::HashMap<String, Vec<u8>>, t: (bool, [char; 3])) -> Option<Result<u64, String>> {}",
        )
        .unwrap();
        let names: Vec<&str> = sig.inputs.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["s", "v", "m", "t"]);
        assert_eq!(
            sig.inputs[0].ty,
            Ty::Ref {
                to: Box::new(Ty::Str)
            }
        );
        assert_eq!(
            sig.inputs[3].ty,
            Ty::Tuple {
                items: vec![
                    Ty::Prim {
                        name: "bool".into()
                    },
                    Ty::Array {
                        of: Box::new(Ty::Prim {
                            name: "char".into()
                        }),
                        len: 3
                    }
                ]
            }
        );
        assert_eq!(
            json(&model("", "fn f() {}").unwrap()),
            r#"{"inputs":[],"output":{"kind":"unit"}}"#
        );
        let output = &model("", "fn f() -> Option<Result<u64, String>> {}")
            .unwrap()
            .output;
        assert_eq!(
            serde_json::to_string(output).unwrap(),
            r#"{"kind":"option","of":{"kind":"result","ok":{"kind":"prim","name":"u64"},"err":{"kind":"string"}}}"#
        );
    }

    #[test]
    fn user_types_record_how_serde_names_them() {
        let lib = r#"
            #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
            #[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
            pub struct Config { max_len: u8, #[serde(rename = "mode")] kind: Kind, r#type: u8 }
            #[derive(Serialize, Deserialize)]
            #[serde(rename_all = "snake_case", rename_all_fields = "UPPERCASE")]
            pub enum Kind { FastPath, SlowPath { step_size: u8 }, #[serde(rename = "x")] Other }
            pub fn f(c: Config) {}
        "#;
        let source = CrateSource::from_files([("src/lib.rs", lib)]).unwrap();
        let targets = crate::select::select(&source, &crate::glob::FnFilter::all());
        let types = user_types(&source, &targets);
        let paths: Vec<&str> = types.iter().map(|t| t.path.as_str()).collect();
        assert_eq!(paths, ["crate::Config", "crate::Kind"]);
        let (config, kind) = (&types[0], &types[1]);
        assert!(config.serde && !config.public);
        assert_eq!(config.serde_feature.as_deref(), Some("serde"));
        assert_eq!(kind.serde_feature, None);
        let Some(Shape::Struct {
            fields: Fields::Named { fields },
        }) = &config.shape
        else {
            panic!("{config:?}")
        };
        let names: Vec<Option<&str>> = fields.iter().map(|f| f.serde_name.as_deref()).collect();
        assert_eq!(names, [Some("maxLen"), Some("mode"), None]);
        let Some(Shape::Enum { variants }) = &kind.shape else {
            panic!("{kind:?}")
        };
        let names: Vec<Option<&str>> = variants.iter().map(|v| v.serde_name.as_deref()).collect();
        assert_eq!(names, [Some("fast_path"), Some("slow_path"), Some("x")]);
        let Fields::Named { fields } = &variants[1].fields else {
            panic!("{kind:?}")
        };
        assert_eq!(fields[0].serde_name.as_deref(), Some("STEP_SIZE"));
    }

    #[test]
    fn aliases_and_user_types_are_resolved() {
        let lib = "pub mod error { pub enum ParseError { Empty } }
                   pub use error::ParseError;
                   pub type Res<T> = Result<T, ParseError>;
                   pub type Bytes = Vec<u8>;";
        let sig = model(lib, "fn f(b: Bytes) -> Res<u64> {}").unwrap();
        assert_eq!(
            sig.inputs[0].ty,
            Ty::Vec {
                of: Box::new(Ty::Prim { name: "u8".into() })
            }
        );
        assert_eq!(
            sig.output,
            Ty::Result {
                ok: Box::new(Ty::Prim { name: "u64".into() }),
                err: Box::new(Ty::User {
                    path: "crate::ParseError".into()
                })
            }
        );
        assert!(sig.output.any(&|t| matches!(t, Ty::User { .. })));
        assert!(!sig.inputs[0].ty.any(&|t| matches!(t, Ty::User { .. })));
    }

    #[test]
    fn what_cannot_be_modeled_says_why() {
        let error = model("pub const N: usize = 4;", "fn f(a: [u8; N]) {}").unwrap_err();
        assert!(error.contains("not a literal"), "{error}");
        let error = model(
            "pub mod a { pub struct Id(pub u8); } pub mod b { pub struct Id(pub u8); }",
            "fn f(id: Id) {}",
        )
        .unwrap_err();
        assert!(error.contains("several types"), "{error}");
    }
}
